//! Versioned build recipes. A build retains this complete declaration at admission.
use crate::{CatalogFeature, digest_json};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub const CANDIDATE_BUILD_MAX_CPU_MILLICORES: u32 = 4000;
pub const CANDIDATE_BUILD_MAX_DEADLINE_SECONDS: u32 = 3600;
pub const CDK_MINT_IMPLEMENTATIONS: [&str; 1] = ["cdk"];
/// One Dockerfile line inserted before Nutshell's `poetry install`. It must
/// contain no single quote or backslash, since `sed` inserts it verbatim.
const NUTSHELL_BREEZ_STEP: &str = r#"RUN locked=$(poetry show breez-sdk-spark 2>/dev/null | sed -n "s/^ *version *: *//p" | tr -d " "); if [ -n "$locked" ] && ! pip download --quiet --no-deps --only-binary=:all: --dest /tmp/breez "breez-sdk-spark==$locked"; then echo "breez-sdk-spark $locked is no longer published; installing 0.18.0"; poetry remove breez-sdk-spark --lock && pip install --no-cache-dir breez-sdk-spark==0.18.0; fi"#;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CandidateBuildProfile {
    pub id: String,
    pub version: u32,
    pub repository: String,
    pub baseline: String,
    pub dockerfile: String,
    pub platforms: BTreeSet<String>,
    pub features: BTreeSet<CatalogFeature>,
    /// Runtime presets served by this artifact. Empty in historical profiles,
    /// which remain restricted to the implementation requested at admission.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub catalog_implementations: BTreeSet<String>,
    pub notes: Vec<String>,
    /// Trusted, versioned preparation recipe copied into the immutable build record.
    pub prepare: String,
    pub cpu_limit_millicores: u32,
    pub memory_limit_mib: u32,
    pub deadline_seconds: u32,
}

impl CandidateBuildProfile {
    #[must_use]
    pub fn digest(&self) -> String {
        digest_json(self)
    }
}

/// Everything that differs between source-buildable implementations. Adding an
/// implementation is one more arm in [`source`].
struct Source {
    id: &'static str,
    version: u32,
    repository: &'static str,
    baseline: &'static str,
    dockerfile: &'static str,
    features: &'static [CatalogFeature],
    catalog_implementations: &'static [&'static str],
    prepare: String,
    notes: &'static [&'static str],
    cpu_limit_millicores: u32,
    deadline_seconds: u32,
}

/// The recipe file a profile writes into the frozen workspace.
const RECIPE: &str = "Proofstorm.candidate.Dockerfile";
// A cold ARM64 release build of the baseline CDK CLI exceeded the original
// two-core, 30-minute budget. Keep that budget in saved v1 records; new Rust
// profiles receive more CPU and a longer deadline without raising memory.
const SMALL_CPU: u32 = 2000;
const SMALL_DEADLINE: u32 = 1800;

fn write_recipe(recipe: &str) -> String {
    format!(
        "cat > /workspace/{RECIPE} <<'PROOFSTORM_RECIPE_EOF'\n{recipe}\nPROOFSTORM_RECIPE_EOF\n"
    )
}

// Nutshell imports the Spark backend unconditionally, so some Breez SDK must
// install. PyPI deleted every 0.17.x release that 0.21.0-era locks pin.
fn nutshell_prepare() -> String {
    format!(
        "sed -i '/RUN poetry install --without dev --no-root/i {NUTSHELL_BREEZ_STEP}' /workspace/Dockerfile\ncat >> /workspace/Dockerfile <<'PROOFSTORM_MANAGEMENT_EOF'\n{}\nPROOFSTORM_MANAGEMENT_EOF\n",
        include_str!("candidate_profiles/nutshell-management-v1.Dockerfile")
    )
}

const NUTSHELL_NOTE: &str = "Keeps the source's locked breez-sdk-spark while PyPI still publishes it. Otherwise removes it from the Poetry lock and installs 0.18.0, the oldest published release, and says so in the build log; Proofstorm does not use the Spark backend. Installs source console commands and checks cashu/mint-cli help.";

fn source(implementation: &str) -> Option<Source> {
    use CatalogFeature::{MintManagementRpc, NativeCliEntrypoints};
    Some(match implementation {
        "cdk" => Source {
            id: "cdk-mint-source",
            version: 11,
            repository: "cashubtc/cdk",
            baseline: crate::CDK_VERSION,
            dockerfile: RECIPE,
            features: &[MintManagementRpc],
            catalog_implementations: &CDK_MINT_IMPLEMENTATIONS,
            prepare: write_recipe(include_str!("candidate_profiles/cdk-mint-v2.Dockerfile")),
            notes: &[
                "Builds cdk-mintd and cdk-mint-cli in one Cargo command from the frozen workspace and lockfiles, as static musl binaries with the workspace's release-static profile like CDK's release binaries (LTO off and 16 codegen units to fit the 4 GiB build limit), on the Alpine runtime of its published image. Enables LDK, PostgreSQL and Prometheus alongside the default backends; cell links and configuration select linked and embedded backends. Compiles with the Rust version pinned in CDK's rust-toolchain.toml, installed without its extra targets in Proofstorm's pinned Rust image instead of CDK's Nix toolchain, with two Cargo jobs within the 4 GiB build limit. Checks both commands and wget before publishing.",
            ],
            cpu_limit_millicores: CANDIDATE_BUILD_MAX_CPU_MILLICORES,
            deadline_seconds: CANDIDATE_BUILD_MAX_DEADLINE_SECONDS,
        },
        "cdk-cli-wallet" => Source {
            id: "cdk-cli-wallet-source",
            version: 4,
            repository: "cashubtc/cdk",
            baseline: crate::CDK_VERSION,
            dockerfile: RECIPE,
            features: &[NativeCliEntrypoints],
            catalog_implementations: &[],
            prepare: write_recipe(include_str!("candidate_profiles/cdk-wallet-v2.Dockerfile")),
            notes: &[
                "Compiles the native wallet from the frozen source with its lockfile; checks command version and help. Compiles with the Rust version pinned in the source's rust-toolchain.toml, without its extra targets, and two Cargo jobs within the 4 GiB build limit. Build success does not establish runtime compatibility.",
            ],
            cpu_limit_millicores: CANDIDATE_BUILD_MAX_CPU_MILLICORES,
            deadline_seconds: CANDIDATE_BUILD_MAX_DEADLINE_SECONDS,
        },
        "cocod-wallet" => Source {
            id: "cocod-wallet-source",
            version: 1,
            repository: "cashubtc/coco",
            baseline: "0.0.17-dev.44e5101c",
            dockerfile: RECIPE,
            features: &[NativeCliEntrypoints],
            catalog_implementations: &[],
            prepare: write_recipe(include_str!("candidate_profiles/coco-wallet-v1.Dockerfile")),
            notes: &[
                "Compiles the native wallet from the frozen source with its lockfile; checks command version and help. Build success does not establish runtime compatibility.",
            ],
            cpu_limit_millicores: SMALL_CPU,
            deadline_seconds: SMALL_DEADLINE,
        },
        "nutshell" | "nutshell-wallet" => Source {
            id: if implementation == "nutshell" {
                "nutshell-source"
            } else {
                "nutshell-wallet-source"
            },
            version: 3,
            repository: "cashubtc/nutshell",
            baseline: "0.21.0",
            dockerfile: "Dockerfile",
            features: if implementation == "nutshell" {
                &[MintManagementRpc, NativeCliEntrypoints]
            } else {
                &[NativeCliEntrypoints]
            },
            catalog_implementations: &[],
            prepare: nutshell_prepare(),
            notes: &[NUTSHELL_NOTE],
            cpu_limit_millicores: SMALL_CPU,
            deadline_seconds: SMALL_DEADLINE,
        },
        _ => return node_source(implementation),
    })
}

/// Bitcoin and Lightning nodes.
fn node_source(implementation: &str) -> Option<Source> {
    Some(match implementation {
        "bitcoin-core" => Source {
            id: "bitcoin-core-source",
            version: 1,
            repository: "bitcoin/bitcoin",
            baseline: crate::BITCOIN_VERSION,
            dockerfile: RECIPE,
            features: &[],
            catalog_implementations: &[],
            prepare: write_recipe(include_str!(
                "candidate_profiles/bitcoin-core-v1.Dockerfile"
            )),
            notes: &[
                "Builds bitcoind and bitcoin-cli from the frozen source with upstream's CMake build (Release; wallet and ZMQ on; GUI, tests, bench, fuzz, IPC and the other tools off) and two compile jobs within the 4 GiB build limit. Runs on Debian trixie, linked against its shared libraries instead of upstream's static depends build, so the binary is not the released one. Release-branch sources report only their release version, so the image records the built commit in /usr/local/share/bitcoin-core-revision. Checks both commands before publishing. Build success does not establish runtime compatibility.",
            ],
            cpu_limit_millicores: CANDIDATE_BUILD_MAX_CPU_MILLICORES,
            deadline_seconds: CANDIDATE_BUILD_MAX_DEADLINE_SECONDS,
        },
        "lnd" => Source {
            id: "lnd-source",
            version: 2,
            repository: "lightningnetwork/lnd",
            baseline: crate::LND_VERSION,
            dockerfile: RECIPE,
            features: &[],
            catalog_implementations: &[],
            prepare: write_recipe(include_str!("candidate_profiles/lnd-v2.Dockerfile")),
            notes: &[
                "Builds lnd and lncli from the frozen source with upstream's make release-install: static binaries with upstream's release build tags and the Go version the Makefile names (GO_VERSION), or a newer one when go.mod requires it, downloaded unless the builder has it, and four compile jobs. The frozen commit is passed in as the version's commit. Runs on Alpine with the packages upstream's release image carries. Not byte-identical to the released binary. Checks both commands before publishing. Build success does not establish runtime compatibility.",
            ],
            cpu_limit_millicores: CANDIDATE_BUILD_MAX_CPU_MILLICORES,
            deadline_seconds: CANDIDATE_BUILD_MAX_DEADLINE_SECONDS,
        },
        _ => return None,
    })
}

/// The first commit on an official repository's mainline
/// (`git rev-list --first-parent HEAD | tail -1`). A candidate commit from any
/// other repository must descend from it. Each was confirmed with GitHub's
/// compare call on 2026-12-15.
#[must_use]
pub fn candidate_repository_root(repository: &str) -> Option<&'static str> {
    match repository {
        "bitcoin/bitcoin" => Some("4405b78d6059e536c36974088a8ed4d9f0f29898"),
        "cashubtc/cdk" => Some("25c3620ecc92cca12e89d5f8d61f44af37fbaee3"),
        "cashubtc/coco" => Some("8e5dc195f75e7c479507ad6a0a327458151761b0"),
        "cashubtc/nutshell" => Some("213968eca7a4db51f7458a8bf609e6f897d3a066"),
        "lightningnetwork/lnd" => Some("85e1c7b91cb97bc161817ebeeab41b7bca87c4d5"),
        _ => None,
    }
}

#[must_use]
pub fn candidate_build_profile(implementation: &str) -> Option<CandidateBuildProfile> {
    let source = source(implementation)?;
    Some(CandidateBuildProfile {
        id: source.id.into(),
        version: source.version,
        repository: source.repository.into(),
        baseline: source.baseline.into(),
        dockerfile: source.dockerfile.into(),
        platforms: BTreeSet::from(["linux/amd64".into(), "linux/arm64".into()]),
        features: source.features.iter().copied().collect(),
        catalog_implementations: source
            .catalog_implementations
            .iter()
            .map(|id| (*id).to_owned())
            .collect(),
        notes: source.notes.iter().map(|note| (*note).to_owned()).collect(),
        prepare: source.prepare,
        cpu_limit_millicores: source.cpu_limit_millicores,
        memory_limit_mib: 4096,
        deadline_seconds: source.deadline_seconds,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_profile_repository_has_a_root_commit() {
        for entry in &crate::default_catalog().entries {
            if let Some(profile) = candidate_build_profile(&entry.id) {
                let root = candidate_repository_root(&profile.repository);
                assert!(
                    root.is_some_and(
                        |sha| sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit())
                    ),
                    "{} has no root commit for {}",
                    entry.id,
                    profile.repository
                );
            }
        }
    }

    #[test]
    fn lnd_builds_run_one_job_per_allowed_cpu() {
        let profile = candidate_build_profile("lnd").unwrap();
        let jobs = profile.cpu_limit_millicores / 1000;
        assert!(profile.prepare.contains(&format!("GOFLAGS=-p={jobs} ")));
    }

    #[test]
    fn nutshell_breez_step_is_sed_safe_and_replaces_only_unpublished_locks() {
        assert!(!NUTSHELL_BREEZ_STEP.contains(['\'', '\\']));
        for implementation in ["nutshell", "nutshell-wallet"] {
            let prepare = candidate_build_profile(implementation).unwrap().prepare;
            assert!(prepare.contains(&format!(
                "/RUN poetry install --without dev --no-root/i {NUTSHELL_BREEZ_STEP}'"
            )));
        }
        // The lock is rewritten only when its pinned release cannot be downloaded.
        let (check, substitute) = NUTSHELL_BREEZ_STEP.split_once("; then ").unwrap();
        assert!(check.contains("! pip download") && check.contains("breez-sdk-spark==$locked"));
        assert!(substitute.contains("poetry remove breez-sdk-spark --lock"));
        assert!(substitute.contains("breez-sdk-spark==0.18.0"));
    }
}
