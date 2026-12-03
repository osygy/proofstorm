#!/usr/bin/env bash
# Fixture runs for scripts/rerun-unacquired.sh. A fake gh serves runs, jobs and
# annotations from files, and records reruns instead of making them.
set -Eeuo pipefail
trap 'printf "Rerun fixture failed at line %s\n" "$LINENO" >&2' ERR
root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)
scratch=$(mktemp -d)
scratch=$(cd "$scratch" && pwd -P)
trap 'rm -rf -- "$scratch"' EXIT
mkdir "$scratch/bin"
export RERUN_TEST_FIXTURES="$scratch/fixtures" RERUN_TEST_TRACE="$scratch/trace"
cat > "$scratch/bin/gh" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
[[ $GH_PROMPT_DISABLED == 1 ]] || exit 97
case "$1" in
  api)
    shift
    if [[ $1 == --paginate ]]; then
      shift
    elif [[ $1 == */jobs* ]]; then
      exit 97
    fi
    [[ $# == 1 ]] || exit 97
    cat "$RERUN_TEST_FIXTURES/$(printf '%s' "$1" | tr -c 'A-Za-z0-9' _)" ;;
  run)
    [[ $# == 6 && $2 == rerun && $4 == --failed && $5 == -R && $6 == owner/repo ]] || exit 97
    printf 'rerun %s\n' "$3" >> "$RERUN_TEST_TRACE" ;;
  *) exit 97 ;;
esac
STUB
chmod +x "$scratch/bin/gh"
export PATH="$scratch/bin:$PATH"
recent=$(date -u +%Y-%m-%dT%H:%M:%SZ)

fresh() {
  rm -rf -- "$RERUN_TEST_FIXTURES"
  mkdir "$RERUN_TEST_FIXTURES"
}

serve() {
  printf '%s\n' "$2" > "$RERUN_TEST_FIXTURES/$(printf '%s' "$1" | tr -c 'A-Za-z0-9' _)"
}

# serve_run ID [JQ]: a failed main push run on its first attempt, the newest on
# its branch, edited by JQ.
serve_run() {
  local run
  run=$(jq -nc --argjson id "$1" --arg created "$recent" '{id: $id, path: ".github/workflows/check.yml", status: "completed", conclusion: "failure", run_attempt: 1, event: "push", head_branch: "main", head_repository: {full_name: "owner/repo"}, created_at: $created}' | jq -c "${2-.}")
  serve "repos/owner/repo/actions/runs/$1" "$run"
  serve "$(jq -r '"repos/owner/repo/actions/workflows/check.yml/runs?event=\(.event)&branch=\(.head_branch)&per_page=1"' <<< "$run")" "{\"workflow_runs\":[{\"id\":$1}]}"
}

# serve_jobs ID ATTEMPT NAME=STATE...: the attempt's jobs over two pages. STATE
# is passed, failed, skipped, unacquired (cancelled before any runner took it,
# with GitHub's annotation), unannotated (the same without the annotation, as
# when a run is cancelled by hand) or stopped (cancelled after it started).
serve_jobs() {
  local id=$1 attempt=$2 jobs='[]' job_id=900 spec
  shift 2
  for spec in "$@"; do
    job_id=$((job_id + 1))
    jobs=$(jq -c --argjson id "$job_id" --arg name "${spec%=*}" --arg state "${spec##*=}" '. + [{id: $id, name: $name} + ({
      passed: {conclusion: "success", steps: [{}], runner_name: "GitHub Actions 1"},
      failed: {conclusion: "failure", steps: [{}], runner_name: "GitHub Actions 2"},
      skipped: {conclusion: "skipped", steps: [], runner_name: null},
      unacquired: {conclusion: "cancelled", steps: [], runner_name: ""},
      unannotated: {conclusion: "cancelled", steps: [], runner_name: ""},
      stopped: {conclusion: "cancelled", steps: [{}], runner_name: "GitHub Actions 3"}
    }[$state] // error("unknown state \($state)"))]' <<< "$jobs")
    case ${spec##*=} in
      unacquired) serve "repos/owner/repo/check-runs/$job_id/annotations?per_page=100" '[{"annotation_level":"failure","message":"The job was not acquired by Runner of type hosted even after multiple attempts"},{"annotation_level":"notice","message":"Due to capacity constraints, jobs targeting macOS arm64 runners may experience longer queue times."}]' ;;
      unannotated) serve "repos/owner/repo/check-runs/$job_id/annotations?per_page=100" '[{"annotation_level":"failure","message":"The run was canceled by a maintainer."}]' ;;
    esac
  done
  serve "repos/owner/repo/actions/runs/$id/attempts/$attempt/jobs?per_page=100" "$(jq -c '{total_count: length, jobs: .[:1]}, {total_count: length, jobs: .[1:]}' <<< "$jobs")"
}

status=0
rerun_script() {
  : > "$RERUN_TEST_TRACE"
  status=0
  bash "$root/scripts/rerun-unacquired.sh" "$@" > "$scratch/output" 2>&1 || status=$?
}

fail() {
  cat "$scratch/output" >&2
  printf '%s\n' "$1" >&2
  exit 1
}

# expect STATUS RERUNS LINE...: the last run's exit status, the run IDs it
# reran, and lines its output must hold.
expect() {
  local reruns line
  reruns=$(sed -n 's/^rerun //p' "$RERUN_TEST_TRACE" | paste -sd ' ' -)
  [[ $status == "$1" ]] || fail "Wanted exit status $1, got $status"
  [[ $reruns == "$2" ]] || fail "Wanted reruns '$2', got '$reruns'"
  shift 2
  for line in "$@"; do
    grep -Fxq -- "$line" "$scratch/output" || fail "Missing line: $line"
  done
}

# A Mac job that never got a runner fails Merge qualification: rerun them.
fresh
serve_run 101
serve_jobs 101 1 'Rust lints and tests=passed' 'Mac installer isolation=unacquired' 'Mac bundle and installer=skipped' 'Merge qualification=failed'
rerun_script owner/repo 101
expect 0 101 'run 101 attempt 1: reran failed jobs, no runner for: Mac installer isolation'
rerun_script --dry-run owner/repo 101
expect 0 '' 'run 101 attempt 1: would rerun failed jobs, no runner for: Mac installer isolation'

# A later attempt whose Merge qualification passed but whose bundle jobs went
# without runners.
fresh
serve_run 102 '.run_attempt = 4 | .conclusion = "cancelled"'
serve_jobs 102 4 'Merge qualification=passed' 'Mac bundle and installer=unacquired' 'Linux bundle and installer=unacquired'
rerun_script owner/repo 102
expect 0 102 'run 102 attempt 4: reran failed jobs, no runner for: Mac bundle and installer, Linux bundle and installer'

# A job that ran and failed is never rerun, even beside one that got no runner.
fresh
serve_run 103
serve_jobs 103 1 'Rust lints and tests=failed' 'Mac installer isolation=unacquired' 'Merge qualification=failed'
rerun_script owner/repo 103
expect 0 '' 'run 103 attempt 1: leave, ran and did not pass: Rust lints and tests'

# A job cancelled after it started, as by a timeout, did get a runner.
fresh
serve_run 104
serve_jobs 104 1 'Mac installer isolation=stopped' 'Merge qualification=failed'
rerun_script owner/repo 104
expect 0 '' 'run 104 attempt 1: leave, ran and did not pass: Mac installer isolation'

# A run cancelled by hand leaves queued jobs unstarted but without the runner
# annotation.
fresh
serve_run 105 '.conclusion = "cancelled"'
serve_jobs 105 1 'Rust lints and tests=passed' 'Mac installer isolation=unannotated'
rerun_script owner/repo 105
expect 0 '' 'run 105 attempt 1: leave, Mac installer isolation was cancelled before it started but not for want of a runner'

# Every job passed or was skipped, yet the run failed: nothing to rerun.
fresh
serve_run 106
serve_jobs 106 1 'Rust lints and tests=passed' 'Mac bundle and installer=skipped'
rerun_script owner/repo 106
expect 0 '' 'run 106 attempt 1: leave, every job got a runner'

# The rest are decided from the run alone; no jobs are served for them.
fresh
serve_run 107 '.event = "pull_request" | .head_branch = "feature/x"'
serve 'repos/owner/repo/actions/workflows/check.yml/runs?event=pull_request&branch=feature%2Fx&per_page=1' '{"workflow_runs":[{"id":108}]}'
serve_run 109 '.run_attempt = 6'
serve_run 110 '.conclusion = "success"'
serve_run 111 '.status = "in_progress" | .conclusion = null'
serve_run 112 '.head_repository.full_name = "someone/repo"'
serve_run 113 '.path = ".github/workflows/behavioral.yml"'
for id in 107 109 110 111 112 113; do
  rerun_script owner/repo "$id"
  case $id in
    107) expect 0 '' 'run 107 attempt 1: leave, superseded by run 108' ;;
    109) expect 0 '' 'run 109 attempt 6: leave, already ran 6 attempts' ;;
    110) expect 0 '' 'run 110 attempt 1: leave, success, nothing to rerun' ;;
    111) expect 0 '' 'run 111 attempt 1: leave, still in_progress' ;;
    112) expect 0 '' 'run 112 attempt 1: leave, from a fork' ;;
    113) expect 0 '' 'run 113 attempt 1: leave, not a Checks run' ;;
  esac
done

# The sweep decides only the failed runs from the last day, and GitHub failing
# for one run does not stop the others.
fresh
serve_run 101
serve_jobs 101 1 'Mac installer isolation=unacquired' 'Merge qualification=failed'
serve_run 103 '.event = "pull_request" | .head_branch = "fix"'
serve_jobs 103 1 'Rust lints and tests=failed'
serve 'repos/owner/repo/actions/workflows/check.yml/runs?status=completed&per_page=100' "$(jq -nc --arg recent "$recent" '{workflow_runs: [
  {id: 120, conclusion: "failure", created_at: $recent},
  {id: 101, conclusion: "failure", created_at: $recent},
  {id: 110, conclusion: "success", created_at: $recent},
  {id: 103, conclusion: "cancelled", created_at: $recent},
  {id: 130, conclusion: "failure", created_at: "2020-01-01T00:00:00Z"}]}')"
rerun_script owner/repo
expect 1 101 'run 120: could not finish, see the error above' \
  'run 101 attempt 1: reran failed jobs, no runner for: Mac installer isolation' \
  'run 103 attempt 1: leave, ran and did not pass: Rust lints and tests'
if grep -Eq '^run 1[13]0' "$scratch/output"; then fail 'The sweep decided a passed or old run'; fi

fresh
serve 'repos/owner/repo/actions/workflows/check.yml/runs?status=completed&per_page=100' '{"workflow_runs":[{"id":110,"conclusion":"success","created_at":"2020-01-01T00:00:00Z"}]}'
rerun_script owner/repo
expect 0 '' 'No failed Checks runs in the last day'

for args in '' 'owner/repo 12x' 'owner/repo;x' 'owner/repo 1 2'; do
  # shellcheck disable=SC2086 # Each case is a word list.
  rerun_script $args
  expect 2 '' "Usage: $root/scripts/rerun-unacquired.sh [--dry-run] OWNER/REPO [RUN_ID]"
done
printf 'Rerun fixture checks passed\n'
