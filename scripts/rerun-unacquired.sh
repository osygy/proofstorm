#!/usr/bin/env bash
# Rerun Checks jobs that GitHub cancelled because no hosted runner took them
# (lately macOS arm64). A run qualifies only when every job that did not pass
# was cancelled before it started and carries GitHub's "not acquired by Runner"
# annotation. Merge qualification may fail too, since it needs those jobs. A job
# that ran and failed is never rerun, and a run stops at max_attempts.
#
#   scripts/rerun-unacquired.sh [--dry-run] OWNER/REPO [RUN_ID]
#
# With RUN_ID it decides that run. Without it, it sweeps the failed Checks runs
# created in the last day. Needs gh (a token with actions: write and checks:
# read) and jq.
set -Eeuo pipefail
trap 'printf "Rerunning jobs without a runner failed at line %s\n" "$LINENO" >&2' ERR

export GH_PROMPT_DISABLED=1
max_attempts=6
workflow=.github/workflows/check.yml
# A job GitHub cancelled before any runner took it has no runner and no steps.
# Skipped jobs never ran either, and Merge qualification's failure follows from
# its needs.
defs='def unstarted: .conclusion == "cancelled" and (.steps // [] | length) == 0 and (.runner_name // "") == "";
def unpassed: .conclusion != "success" and .conclusion != "skipped";'

usage() {
  printf 'Usage: %s [--dry-run] OWNER/REPO [RUN_ID]\n' "$0" >&2
  exit 2
}

dry_run=false
if [[ ${1-} == --dry-run ]]; then
  dry_run=true
  shift
fi
[[ $# == 1 || $# == 2 ]] || usage
repo=$1
run_id=${2-}
[[ $repo =~ ^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$ ]] || usage
[[ -z $run_id || $run_id =~ ^[0-9]+$ ]] || usage

report() {
  printf 'run %s attempt %s: %s\n' "$@"
}

# Prints one line for the run, and reruns its failed jobs when every one of them
# never got a runner. Returns nonzero when GitHub could not be asked.
decide() {
  local id=$1 run verdict attempt endpoint newest jobs failed waiting job_id name annotations joined
  local names=()
  run=$(gh api "repos/$repo/actions/runs/$id") || return 1
  verdict=$(jq -r --arg repo "$repo" --arg workflow "$workflow" --argjson max "$max_attempts" '
    if .path != $workflow then "not a Checks run"
    elif .status != "completed" then "still \(.status)"
    elif .conclusion != "failure" and .conclusion != "cancelled" then "\(.conclusion), nothing to rerun"
    elif .head_repository.full_name != $repo then "from a fork"
    elif .run_attempt >= $max then "already ran \($max) attempts"
    else "" end' <<< "$run") || return 1
  attempt=$(jq -r .run_attempt <<< "$run") || return 1
  if [[ -n $verdict ]]; then
    report "$id" "$attempt" "leave, $verdict"
    return
  fi

  # Rerunning a superseded pull request run would cancel the newer one.
  endpoint=$(jq -r --arg repo "$repo" '"repos/\($repo)/actions/workflows/check.yml/runs?event=\(.event | @uri)&branch=\(.head_branch | @uri)&per_page=1"' <<< "$run") || return 1
  newest=$(gh api "$endpoint" | jq -r '.workflow_runs[0].id') || return 1
  if [[ $newest != "$id" ]]; then
    report "$id" "$attempt" "leave, superseded by run $newest"
    return
  fi

  jobs=$(gh api --paginate "repos/$repo/actions/runs/$id/attempts/$attempt/jobs?per_page=100" | jq -s '[.[].jobs[]]') || return 1
  failed=$(jq -r "$defs"' [.[] | select(unpassed and (unstarted | not) and .name != "Merge qualification") | .name] | join(", ")' <<< "$jobs") || return 1
  if [[ -n $failed ]]; then
    report "$id" "$attempt" "leave, ran and did not pass: $failed"
    return
  fi
  waiting=$(jq -r "$defs"' .[] | select(unstarted) | "\(.id)\t\(.name)"' <<< "$jobs") || return 1
  if [[ -z $waiting ]]; then
    report "$id" "$attempt" "leave, every job got a runner"
    return
  fi
  while IFS=$'\t' read -r job_id name <&3; do
    # A run cancelled by hand looks the same apart from this annotation.
    annotations=$(gh api "repos/$repo/check-runs/$job_id/annotations?per_page=100") || return 1
    if ! jq -e 'any(.[]; .message // "" | test("not acquired by Runner"; "i"))' <<< "$annotations" > /dev/null; then
      report "$id" "$attempt" "leave, $name was cancelled before it started but not for want of a runner"
      return
    fi
    names+=("$name")
  done 3<<< "$waiting"
  joined=$(printf '%s, ' "${names[@]}")
  joined=${joined%, }

  if $dry_run; then
    report "$id" "$attempt" "would rerun failed jobs, no runner for: $joined"
    return
  fi
  gh run rerun "$id" --failed -R "$repo" || return 1
  report "$id" "$attempt" "reran failed jobs, no runner for: $joined"
}

if [[ -n $run_id ]]; then
  ids=$run_id
else
  ids=$(gh api "repos/$repo/actions/workflows/check.yml/runs?status=completed&per_page=100" |
    jq -r '.workflow_runs[] | select((.conclusion == "failure" or .conclusion == "cancelled") and (.created_at | fromdateiso8601) > now - 86400) | .id')
  [[ -n $ids ]] || printf 'No failed Checks runs in the last day\n'
fi
status=0
while IFS= read -r id <&3; do
  [[ -n $id ]] || continue
  if ! decide "$id"; then
    printf 'run %s: could not finish, see the error above\n' "$id" >&2
    status=1
  fi
done 3<<< "$ids"
exit "$status"
