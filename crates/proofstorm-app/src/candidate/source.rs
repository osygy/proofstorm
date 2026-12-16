use crate::Error;
use proofstorm_core::{CandidateInput, candidate_repository_root, is_github_repository};
use serde_json::Value;

pub(super) async fn resolve(
    source: &CandidateInput,
    repository: &str,
) -> Result<(String, String), Error> {
    let client = reqwest::Client::builder()
        .user_agent(concat!("proofstorm/", env!("CARGO_PKG_VERSION")))
        .timeout(std::time::Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| Error::failure(e.to_string(), None))?;
    resolve_with(source, repository, |repository, path, query| {
        let client = client.clone();
        async move { get(&client, &repository, &path, query).await }
    })
    .await
}

/// `get` reads `/repos/{repository}/{path..}?{query}` from the GitHub API.
async fn resolve_with<F, Fut>(
    source: &CandidateInput,
    repository: &str,
    get: F,
) -> Result<(String, String), Error>
where
    F: Fn(String, Vec<String>, Option<&'static str>) -> Fut,
    Fut: std::future::Future<Output = Result<Value, Error>>,
{
    match source {
        CandidateInput::Commit {
            sha: Some(sha),
            url: None,
            repository: None,
        } => Ok((format!("https://github.com/{repository}.git"), sha.clone())),
        CandidateInput::Commit {
            sha: Some(commit),
            url: None,
            repository: Some(other),
        } => resolve_descendant(repository, other, commit, get).await,
        CandidateInput::PullRequest { url } => {
            let number = url
                .rsplit('/')
                .next()
                .ok_or_else(|| Error::problem("candidate_source_invalid", "Missing PR number"))?;
            let response =
                get(repository.into(), vec!["pulls".into(), number.into()], None).await?;
            if response["base"]["repo"]["full_name"].as_str() != Some(repository)
                || response["base"]["repo"]["private"] != false
                || response["head"]["repo"]["private"] != false
            {
                return Err(Error::problem(
                    "candidate_repository_mismatch",
                    "PR must target the canonical public repository and have a public head repository",
                ));
            }
            let head = response["head"]["repo"]["full_name"]
                .as_str()
                .filter(|name| is_github_repository(name))
                .ok_or_else(|| {
                    Error::problem("candidate_source_invalid", "Invalid public head repository")
                })?;
            Ok((
                format!("https://github.com/{head}.git"),
                sha(&response["head"]["sha"])?,
            ))
        }
        CandidateInput::Tag { tag } => {
            let response = get(
                repository.into(),
                vec!["git".into(), "ref".into(), "tags".into(), tag.clone()],
                None,
            )
            .await?;
            let mut object = response["object"].clone();
            for _ in 0..8 {
                let id = sha(&object["sha"])?;
                match object["type"].as_str() {
                    Some("commit") => {
                        return Ok((format!("https://github.com/{repository}.git"), id));
                    }
                    Some("tag") => {
                        object = get(
                            repository.into(),
                            vec!["git".into(), "tags".into(), id],
                            None,
                        )
                        .await?["object"]
                            .clone();
                    }
                    _ => {
                        return Err(Error::problem(
                            "candidate_tag_invalid",
                            "Tag must resolve to a commit",
                        ));
                    }
                }
            }
            Err(Error::problem(
                "candidate_tag_invalid",
                "Annotated tag nesting exceeds eight objects",
            ))
        }
        CandidateInput::Bundle {
            path: None,
            commit,
            sha256: Some(_),
            prerequisites,
        } => resolve_bundle(repository, commit, prerequisites, get).await,
        CandidateInput::Commit { .. } | CandidateInput::Bundle { .. } => Err(Error::problem(
            "candidate_source_invalid",
            "Source was not normalized",
        )),
    }
}

/// Check only a bundle's public prerequisites; its private tip never reaches GitHub.
async fn resolve_bundle<F, Fut>(
    repository: &str,
    commit: &str,
    prerequisites: &[String],
    get: F,
) -> Result<(String, String), Error>
where
    F: Fn(String, Vec<String>, Option<&'static str>) -> Fut,
    Fut: std::future::Future<Output = Result<Value, Error>>,
{
    for prerequisite in prerequisites {
        confirm_commit(repository, prerequisite, &get)
            .await
            .map_err(|error| {
                if !not_found(&error) {
                    return error;
                }
                Error::problem(
                    "candidate_bundle_base_missing",
                    format!(
                        "Bundle prerequisite {prerequisite} is not a public commit of {repository}; base the bundle on pushed public history"
                    ),
                )
            })?;
    }
    Ok((
        format!("https://github.com/{repository}.git"),
        commit.into(),
    ))
}

/// Accept a commit from any public repository once GitHub confirms the commit
/// object and that it descends from the canonical repository's root commit.
/// A registered fork is not required: a copy pushed as its own repository
/// passes too.
async fn resolve_descendant<F, Fut>(
    repository: &str,
    other: &str,
    commit: &str,
    get: F,
) -> Result<(String, String), Error>
where
    F: Fn(String, Vec<String>, Option<&'static str>) -> Fut,
    Fut: std::future::Future<Output = Result<Value, Error>>,
{
    let root = candidate_repository_root(repository).ok_or_else(|| {
        Error::problem(
            "candidate_source_invalid",
            format!("{repository} has no recorded root commit"),
        )
    })?;
    let response = get(other.into(), Vec::new(), None).await?;
    let name = response["full_name"]
        .as_str()
        .filter(|name| is_github_repository(name) && name.eq_ignore_ascii_case(other));
    let Some(name) = name.filter(|_| response["private"] == false) else {
        return Err(Error::problem(
            "candidate_repository_mismatch",
            "Commit repository must be a public GitHub repository",
        ));
    };
    // Confirm the commit first, so a 404 from compare means unrelated history.
    confirm_commit(other, commit, &get).await.map_err(|error| {
        if not_found(&error) {
            Error::problem(
                "candidate_source_invalid",
                format!("GitHub has no commit {commit} in {name}"),
            )
        } else {
            error
        }
    })?;
    let unrelated = || {
        Error::problem(
            "candidate_repository_mismatch",
            format!("Commit {commit} in {name} does not descend from {repository}"),
        )
    };
    // Page 2 of one-commit pages carries no file diffs; page 1 can exceed 1 MiB.
    let compare = get(
        other.into(),
        vec!["compare".into(), format!("{root}...{commit}")],
        Some("per_page=1&page=2"),
    )
    .await
    .map_err(|error| {
        if not_found(&error) {
            unrelated()
        } else {
            error
        }
    })?;
    let descends = matches!(compare["status"].as_str(), Some("ahead" | "identical"))
        && compare["behind_by"] == 0
        && compare["merge_base_commit"]["sha"]
            .as_str()
            .is_some_and(|sha| sha.eq_ignore_ascii_case(root));
    if !descends {
        return Err(unrelated());
    }
    Ok((format!("https://github.com/{name}.git"), commit.into()))
}

/// Read `commit` from `repository` and require GitHub to return exactly it.
async fn confirm_commit<F, Fut>(repository: &str, commit: &str, get: &F) -> Result<(), Error>
where
    F: Fn(String, Vec<String>, Option<&'static str>) -> Fut,
    Fut: std::future::Future<Output = Result<Value, Error>>,
{
    let object = get(
        repository.into(),
        vec!["git".into(), "commits".into(), commit.into()],
        None,
    )
    .await?;
    if sha(&object["sha"])? != commit {
        return Err(Error::problem(
            "candidate_source_invalid",
            "GitHub returned a different commit",
        ));
    }
    Ok(())
}

fn sha(value: &Value) -> Result<String, Error> {
    value
        .as_str()
        .filter(|s| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| {
            Error::problem(
                "candidate_source_invalid",
                "GitHub did not return a full commit SHA",
            )
        })
}

/// Whether `get` failed with GitHub's 404, matched exactly: a transport
/// error's text names the request URL, which can contain "404".
fn not_found(error: &Error) -> bool {
    error.message == format!("GitHub returned {}", reqwest::StatusCode::NOT_FOUND)
}

async fn get(
    client: &reqwest::Client,
    repository: &str,
    path: &[String],
    query: Option<&str>,
) -> Result<Value, Error> {
    let mut url = reqwest::Url::parse(&format!("https://api.github.com/repos/{repository}/"))
        .map_err(|e| Error::problem("candidate_source_invalid", e.to_string()))?;
    url.path_segments_mut()
        .map_err(|()| Error::problem("candidate_source_invalid", "Invalid repository"))?
        .pop_if_empty()
        .extend(path);
    url.set_query(query);
    // Anonymous reads intentionally cannot resolve private sources through ambient credentials.
    let mut response = client
        .get(url)
        .send()
        .await
        .map_err(|e| Error::problem("candidate_source_resolution_failed", e.to_string()))?;
    if !response.status().is_success() {
        return Err(Error::problem(
            "candidate_source_resolution_failed",
            format!("GitHub returned {}", response.status()),
        ));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| Error::problem("candidate_source_resolution_failed", e.to_string()))?
    {
        if bytes.len() + chunk.len() > 1024 * 1024 {
            return Err(Error::problem(
                "candidate_source_resolution_failed",
                "GitHub response exceeded 1 MiB",
            ));
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes)
        .map_err(|e| Error::problem("candidate_source_resolution_failed", e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Mutex;

    #[tokio::test]
    async fn candidate_pr_resolves_public_fork_head_and_rejects_private_or_foreign_sources() {
        let source = CandidateInput::PullRequest {
            url: "https://github.com/cashubtc/cdk/pull/123".into(),
        };
        let public = json!({"base":{"repo":{"full_name":"cashubtc/cdk","private":false}},"head":{"sha":"B".repeat(40),"repo":{"full_name":"contributor/cdk","private":false}}});
        let resolved = resolve_with(&source, "cashubtc/cdk", |repository, path, _| {
            assert_eq!(repository, "cashubtc/cdk");
            assert_eq!(path, ["pulls", "123"]);
            std::future::ready(Ok(public.clone()))
        })
        .await
        .unwrap();
        assert_eq!(
            resolved,
            (
                "https://github.com/contributor/cdk.git".into(),
                "b".repeat(40)
            )
        );
        for (path, value) in [
            ("/base/repo/full_name", json!("another/repo")),
            ("/head/repo/private", json!(true)),
            ("/head/repo/full_name", json!("../cdk")),
            ("/head/sha", json!("short")),
        ] {
            let mut invalid = public.clone();
            *invalid.pointer_mut(path).unwrap() = value;
            assert!(
                resolve_with(&source, "cashubtc/cdk", |_, _, _| std::future::ready(Ok(
                    invalid.clone()
                )))
                .await
                .is_err()
            );
        }
    }

    const CDK_ROOT: &str = "25c3620ecc92cca12e89d5f8d61f44af37fbaee3";

    fn code(error: &Error) -> &str {
        error
            .details
            .as_ref()
            .and_then(|details| details["code"].as_str())
            .unwrap_or("")
    }

    /// GitHub as seen from another repository: its metadata, the compare
    /// result against the canonical root, and the commit object.
    fn other_repository(
        repository: Value,
        compare: Result<Value, u16>,
        object: Value,
    ) -> impl Fn(String, Vec<String>, Option<&'static str>) -> std::future::Ready<Result<Value, Error>>
    {
        move |_, path, query| {
            let compare_page = path.first().is_some_and(|first| first == "compare");
            assert_eq!(
                query,
                compare_page.then_some("per_page=1&page=2"),
                "{path:?}"
            );
            std::future::ready(match path.first().map(String::as_str) {
                None => Ok(repository.clone()),
                Some("compare") => compare.clone().map_err(github_status),
                _ => Ok(object.clone()),
            })
        }
    }

    /// The error `get` returns for an HTTP status.
    fn github_status(status: u16) -> Error {
        Error::problem(
            "candidate_source_resolution_failed",
            format!(
                "GitHub returned {}",
                reqwest::StatusCode::from_u16(status).unwrap()
            ),
        )
    }

    const OTHER_COMMIT: &str = "cccccccccccccccccccccccccccccccccccccccc";

    fn descendant() -> (Value, Value, Value) {
        // Not a registered fork: a copy pushed as its own repository.
        (
            json!({"full_name":"Contributor/cdk","private":false,"fork":false}),
            json!({"status":"ahead","ahead_by":2572,"behind_by":0,
                "merge_base_commit":{"sha":CDK_ROOT}}),
            json!({"sha":OTHER_COMMIT.to_ascii_uppercase()}),
        )
    }

    /// Resolve `OTHER_COMMIT` from contributor/cdk; returns the paths read.
    async fn resolve_other(
        repository: Value,
        compare: Result<Value, u16>,
        object: Value,
    ) -> (Result<(String, String), Error>, Vec<Vec<String>>) {
        let source = CandidateInput::Commit {
            sha: Some(OTHER_COMMIT.into()),
            url: None,
            repository: Some("contributor/cdk".into()),
        };
        let paths = Mutex::new(Vec::new());
        let github = other_repository(repository, compare, object);
        let result = resolve_with(&source, "cashubtc/cdk", |name, path, query| {
            assert_eq!(name, "contributor/cdk");
            paths.lock().unwrap().push(path.clone());
            github(name, path, query)
        })
        .await;
        (result, paths.into_inner().unwrap())
    }

    #[tokio::test]
    async fn candidate_commits_from_any_public_repository_with_canonical_history_resolve() {
        let (repository, compare, object) = descendant();
        let (resolved, paths) =
            resolve_other(repository.clone(), Ok(compare.clone()), object.clone()).await;
        assert_eq!(
            resolved.unwrap(),
            (
                "https://github.com/Contributor/cdk.git".into(),
                OTHER_COMMIT.into()
            )
        );
        assert_eq!(
            paths,
            [
                vec![],
                vec!["git".to_owned(), "commits".into(), OTHER_COMMIT.into()],
                vec!["compare".to_owned(), format!("{CDK_ROOT}...{OTHER_COMMIT}")],
            ]
        );
        let mut identical = compare.clone();
        identical["status"] = json!("identical");
        assert!(
            resolve_other(repository.clone(), Ok(identical), object)
                .await
                .0
                .is_ok()
        );
        for (path, value) in [
            ("/private", json!(true)),
            ("/full_name", json!("someone/cdk")),
            ("/full_name", json!("contributor/../cdk")),
        ] {
            let mut invalid = repository.clone();
            *invalid.pointer_mut(path).unwrap() = value;
            let (result, paths) = resolve_other(invalid, Ok(compare.clone()), json!({})).await;
            assert!(result.is_err(), "{path}");
            assert_eq!(paths.len(), 1, "a rejected repository must not be compared");
        }
        for object in [json!({"sha":"d".repeat(40)}), json!({})] {
            let (result, _) = resolve_other(repository.clone(), Ok(compare.clone()), object).await;
            assert!(result.is_err());
        }
    }

    #[tokio::test]
    async fn candidate_commits_without_canonical_history_are_refused() {
        let (repository, compare, object) = descendant();
        // GitHub answers 404 when the histories share no commit.
        let (result, paths) = resolve_other(repository.clone(), Err(404), object.clone()).await;
        let error = result.unwrap_err();
        assert_eq!(code(&error), "candidate_repository_mismatch");
        assert!(
            error.message.contains("does not descend from cashubtc/cdk"),
            "{}",
            error.message
        );
        assert_eq!(paths.len(), 3, "{paths:?}");
        for (path, value) in [
            ("/status", json!("diverged")),
            ("/behind_by", json!(1)),
            ("/merge_base_commit/sha", json!("d".repeat(40))),
            ("/merge_base_commit", json!(null)),
        ] {
            let mut unrelated = compare.clone();
            *unrelated.pointer_mut(path).unwrap() = value;
            let (result, _) =
                resolve_other(repository.clone(), Ok(unrelated), object.clone()).await;
            assert_eq!(
                code(&result.unwrap_err()),
                "candidate_repository_mismatch",
                "{path}"
            );
        }
        // Other GitHub failures stay resolution failures, not a verdict on history.
        let (result, _) = resolve_other(repository, Err(500), object).await;
        assert_eq!(
            code(&result.unwrap_err()),
            "candidate_source_resolution_failed"
        );
    }

    /// Only GitHub's own 404 is a verdict. A transport error names the
    /// request URL, whose commit or repository can contain "404".
    #[tokio::test]
    async fn candidate_commits_tell_a_missing_commit_from_a_failed_request() {
        let (repository, _, object) = descendant();
        let source = CandidateInput::Commit {
            sha: Some(OTHER_COMMIT.into()),
            url: None,
            repository: Some("contributor/cdk".into()),
        };
        let timeout = || {
            Error::problem(
                "candidate_source_resolution_failed",
                format!(
                    "error sending request for url (https://api.github.com/repos/contributor/cdk404/compare/{CDK_ROOT}...{OTHER_COMMIT}): operation timed out"
                ),
            )
        };
        let github = |missing: bool| {
            let (repository, object) = (repository.clone(), object.clone());
            move |_: String, path: Vec<String>, _: Option<&'static str>| {
                std::future::ready(match path.first().map(String::as_str) {
                    None => Ok(repository.clone()),
                    Some("git") if missing => Err(github_status(404)),
                    Some("git") => Ok(object.clone()),
                    _ => Err(timeout()),
                })
            }
        };
        let error = resolve_with(&source, "cashubtc/cdk", github(false))
            .await
            .unwrap_err();
        assert_eq!(
            code(&error),
            "candidate_source_resolution_failed",
            "{}",
            error.message
        );
        let error = resolve_with(&source, "cashubtc/cdk", github(true))
            .await
            .unwrap_err();
        assert_eq!(code(&error), "candidate_source_invalid");
        assert_eq!(
            error.message,
            format!("GitHub has no commit {OTHER_COMMIT} in Contributor/cdk")
        );

        // A bundle prerequisite is missing only on GitHub's 404 too.
        let bundle = CandidateInput::Bundle {
            path: None,
            commit: "c".repeat(40),
            sha256: Some("d".repeat(64)),
            prerequisites: vec!["a".repeat(40)],
        };
        let error = resolve_with(&bundle, "cashubtc/cdk", |_, _, _| {
            std::future::ready(Err(timeout()))
        })
        .await
        .unwrap_err();
        assert_eq!(code(&error), "candidate_source_resolution_failed");
    }

    #[tokio::test]
    async fn candidate_ancestry_check_uses_each_profile_canonical_root() {
        let repositories = proofstorm_core::default_catalog()
            .entries
            .iter()
            .filter_map(|entry| proofstorm_core::candidate_build_profile(&entry.id))
            .map(|profile| profile.repository)
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(repositories.len(), 5, "{repositories:?}");
        let commit = "c".repeat(40);
        for canonical in &repositories {
            let root = proofstorm_core::candidate_repository_root(canonical).unwrap();
            let other = format!("contributor/{}", canonical.split_once('/').unwrap().1);
            let source = CandidateInput::Commit {
                sha: Some(commit.clone()),
                url: None,
                repository: Some(other.clone()),
            };
            let github = other_repository(
                json!({"full_name":other,"private":false}),
                Ok(json!({"status":"ahead","behind_by":0,"merge_base_commit":{"sha":root}})),
                json!({"sha":commit}),
            );
            for target in &repositories {
                let result = resolve_with(&source, target, &github).await;
                // History is accepted only for the component whose root it shares.
                assert_eq!(result.is_ok(), target == canonical, "{other} as {target}");
            }
        }
    }

    #[tokio::test]
    async fn candidate_tags_peel_nested_objects_and_fail_closed_on_missing_or_noncommit_objects() {
        let source = CandidateInput::Tag {
            tag: "release/v1".into(),
        };
        let paths = Mutex::new(Vec::new());
        let responses = Mutex::new(std::collections::VecDeque::from([
            json!({"object":{"type":"tag","sha":"a".repeat(40)}}),
            json!({"object":{"type":"tag","sha":"b".repeat(40)}}),
            json!({"object":{"type":"commit","sha":"c".repeat(40)}}),
        ]));
        let result = resolve_with(&source, "cashubtc/cdk", |repository, path, _| {
            assert_eq!(repository, "cashubtc/cdk");
            paths.lock().unwrap().push(path);
            std::future::ready(Ok(responses.lock().unwrap().pop_front().unwrap()))
        })
        .await
        .unwrap();
        assert_eq!(result.1, "c".repeat(40));
        assert_eq!(
            paths.lock().unwrap()[0],
            ["git", "ref", "tags", "release/v1"]
        );
        assert_eq!(paths.lock().unwrap().len(), 3);
        for value in [
            json!({}),
            json!({"object":{"type":"tree","sha":"a".repeat(40)}}),
            json!({"object":{"type":"tag","sha":"a".repeat(40)}}),
        ] {
            assert!(
                resolve_with(&source, "cashubtc/cdk", |_, _, _| std::future::ready(Ok(
                    value.clone()
                )))
                .await
                .is_err()
            );
        }
        assert!(
            resolve_with(&source, "cashubtc/cdk", |_, _, _| std::future::ready(Err(
                Error::problem("candidate_source_resolution_failed", "GitHub returned 404")
            )))
            .await
            .is_err()
        );
    }

    #[tokio::test]
    async fn bundle_sources_check_only_public_prerequisites_on_the_canonical_repository() {
        let (first, second, tip) = ("a".repeat(40), "b".repeat(40), "c".repeat(40));
        let source = CandidateInput::Bundle {
            path: None,
            commit: tip.clone(),
            sha256: Some("d".repeat(64)),
            prerequisites: vec![first.clone(), second.clone()],
        };
        let paths = Mutex::new(Vec::new());
        let resolved = resolve_with(&source, "cashubtc/cdk", |repository, path, _| {
            assert_eq!(repository, "cashubtc/cdk");
            let sha = path[2].clone();
            paths.lock().unwrap().push(path);
            std::future::ready(Ok(json!({ "sha": sha })))
        })
        .await
        .unwrap();
        assert_eq!(
            resolved,
            ("https://github.com/cashubtc/cdk.git".into(), tip.clone())
        );
        let paths = paths.into_inner().unwrap();
        assert_eq!(
            paths,
            [first, second].map(|sha| vec!["git".to_owned(), "commits".into(), sha])
        );
        assert!(
            !paths.concat().contains(&tip),
            "the private tip never reaches GitHub"
        );

        let missing = resolve_with(&source, "cashubtc/cdk", |_, _, _| {
            std::future::ready(Err(Error::problem(
                "candidate_source_resolution_failed",
                "GitHub returned 404 Not Found",
            )))
        })
        .await
        .unwrap_err();
        assert_eq!(
            missing.details.unwrap()["code"],
            "candidate_bundle_base_missing"
        );
        let limited = resolve_with(&source, "cashubtc/cdk", |_, _, _| {
            std::future::ready(Err(Error::problem(
                "candidate_source_resolution_failed",
                "GitHub returned 403 Forbidden",
            )))
        })
        .await
        .unwrap_err();
        assert_eq!(
            limited.details.unwrap()["code"],
            "candidate_source_resolution_failed"
        );
        let unread = CandidateInput::Bundle {
            path: Some("fix.bundle".into()),
            commit: tip,
            sha256: None,
            prerequisites: Vec::new(),
        };
        assert!(
            resolve_with(&unread, "cashubtc/cdk", |_, _, _| async {
                panic!("an unread bundle must not reach GitHub")
            })
            .await
            .is_err()
        );
    }
}
