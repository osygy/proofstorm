//! Native config overrides: settings Proofstorm does not model.
//!
//! A Nutshell mint takes extra environment variables (`native_env`). A CDK
//! mint takes extra `config.toml` keys (`native_toml`), not environment
//! variables, because cdk-mintd lets the environment override its config file.
//! A Bitcoin Core node takes extra `bitcoind` arguments (`native_args`).
//! Only keys Proofstorm neither sets nor manages are accepted (for Bitcoin
//! Core, also none it relies on and none that run shell commands), the cell
//! must opt in (`mint.native_config_override` for mints,
//! `bitcoin.native_config_override` for Bitcoin Core), and the lock lists the
//! overrides as unverified. An empty list or table sets nothing and is
//! treated as absent. A Nutshell name must also be a setting its pinned
//! release reads; candidate builds are not checked.
use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::Value;

use crate::{
    Capability, CellSpec, ComponentSpec, ConfigFieldContract, ConfigSettingClass, ConfigValueKind,
    ValidationIssue,
};

const MAX_TOML_BYTES: usize = 8192;
const MAX_ARGS: usize = 64;
const MAX_ARG_BYTES: usize = 256;

/// Nutshell settings Proofstorm sets or manages, with the config field each
/// comes from ("" for a constant). Nutshell reads names ignoring case. A
/// trailing `_` reserves every name with that prefix. Prefix entries come
/// last, so an exact name wins.
const NUTSHELL_ENV: &[(&str, &str)] = &[
    ("CASHU_DIR", "data_directory"),
    ("LIGHTNING_FEE_PERCENT", "lightning_fee_percent"),
    ("LIGHTNING_RESERVE_FEE_MIN", "lightning_reserve_fee_min_sat"),
    ("MELT_QUOTE_TTL", "melt_quote_ttl_seconds"),
    ("MINT_AUTH_DATABASE", "authentication_database"),
    ("MINT_AUTH_DATABASE_PASSWORD", "authentication_database"),
    ("MINT_AUTH_MAX_BLIND_TOKENS", "auth_max_blind_tokens"),
    ("MINT_AUTH_OICD_CLIENT_ID", "oidc_client_id"),
    ("MINT_AUTH_OICD_DISCOVERY_URL", "oidc_discovery_url"),
    (
        "MINT_AUTH_RATE_LIMIT_PER_MINUTE",
        "auth_rate_limit_per_minute",
    ),
    ("MINT_BOLT11_DISABLE_MELT", "disable_melt"),
    ("MINT_BOLT11_DISABLE_MINT", "disable_mint"),
    ("MINT_CLNREST_ENABLE_MPP", "clnrest_enable_mpp"),
    ("MINT_DATABASE", "database"),
    ("MINT_DATABASE_LOCK_TIMEOUT", "database_lock_timeout_ms"),
    ("MINT_DATABASE_PASSWORD", "database"),
    ("MINT_DERIVATION_PATH", "derivation_path"),
    ("MINT_DERIVATION_PATH_LIST", "derivation_path"),
    ("MINT_FORWARDED_ALLOW_IPS", "forwarded_allow_ips"),
    (
        "MINT_GLOBAL_RATE_LIMIT_PER_MINUTE",
        "global_rate_limit_per_minute",
    ),
    ("MINT_INFO_CONTACT", "contact_email"),
    ("MINT_INFO_DESCRIPTION", "description"),
    ("MINT_INFO_DESCRIPTION_LONG", "description_long"),
    ("MINT_INFO_ICON_URL", "icon_url"),
    ("MINT_INFO_MOTD", "motd"),
    ("MINT_INFO_NAME", "name"),
    ("MINT_INFO_TOS_URL", "tos_url"),
    ("MINT_INFO_URLS", "public_url"),
    ("MINT_INPUT_FEE_PPK", "input_fee_ppk"),
    ("MINT_LIGHTNING_BACKEND", "backend_kind"),
    ("MINT_LISTEN_HOST", "listen_address"),
    ("MINT_LISTEN_PORT", "listen_address"),
    ("MINT_LND_ENABLE_MPP", "lnd_enable_mpp"),
    ("MINT_MAX_BALANCE", "max_balance_sat"),
    ("MINT_MAX_MELT_BOLT11_SAT", "max_melt_sat"),
    ("MINT_MAX_MINT_BOLT11_SAT", "max_mint_sat"),
    ("MINT_MAX_REQUEST_LENGTH", "max_request_length"),
    ("MINT_MAX_SECRET_LENGTH", "max_secret_length"),
    ("MINT_MAX_WITNESS_LENGTH", "max_witness_length"),
    ("MINT_PAYMENT_BACKENDS", "backend_kind"),
    ("MINT_PRIVATE_KEY", "mint_private_key"),
    (
        "MINT_QUOTE_BACKEND_CHECK_RATE_LIMIT",
        "quote_backend_check_rate_limit_seconds",
    ),
    ("MINT_QUOTE_TTL", "mint_quote_ttl_seconds"),
    ("MINT_RATE_LIMIT", "rate_limit"),
    ("MINT_RATE_LIMIT_PROXY_TRUST", "rate_limit_proxy_trust"),
    ("MINT_REDIS_CACHE_TTL", "redis_cache_ttl_seconds"),
    (
        "MINT_REGULAR_TASKS_INTERVAL_SECONDS",
        "regular_tasks_interval_seconds",
    ),
    ("MINT_SEED_DECRYPTION_KEY", "mint_private_key"),
    (
        "MINT_TRANSACTION_RATE_LIMIT_PER_MINUTE",
        "transaction_rate_limit_per_minute",
    ),
    (
        "MINT_WATCHDOG_BALANCE_CHECK_INTERVAL_SECONDS",
        "watchdog_balance_check_interval_seconds",
    ),
    ("MINT_WATCHDOG_ENABLED", "watchdog_enabled"),
    (
        "MINT_WEBSOCKET_READ_TIMEOUT",
        "websocket_read_timeout_seconds",
    ),
    ("HTTP_PROXY", "tor"),
    ("SOCKS_HOST", "tor"),
    ("SOCKS_PORT", "tor"),
    ("SOCKS_PROXY", "tor"),
    ("TOR", "tor"),
    ("MINT_AUTH_OICD_", "authentication"),
    ("MINT_BACKEND_", "backend_kind"),
    ("MINT_CLNREST_", "lightning_backend_credentials"),
    ("MINT_LND_", "lightning_backend_credentials"),
    ("MINT_REDIS_CACHE_", "redis_cache"),
    ("MINT_REQUIRE_", "authentication"),
    ("MINT_RPC_SERVER_", "management_rpc"),
    ("PROOFSTORM_", ""),
];

/// CDK `config.toml` keys and whole tables Proofstorm writes or manages, with
/// the config field each comes from ("" for a constant). A reserved table
/// blocks every key inside it; new keys beside a reserved key are allowed.
const CDK_TOML: &[(&str, &str)] = &[
    ("info.url", "public_url"),
    ("info.listen_host", "listen_address"),
    ("info.listen_port", "listen_address"),
    ("info.mnemonic", "mint_mnemonic"),
    ("info.signatory_url", "mint_mnemonic"),
    ("info.signatory_certs", "mint_mnemonic"),
    ("info.enable_info_page", "enable_info_page"),
    ("info.input_fee_ppk", "input_fee_ppk"),
    ("info.use_keyset_v2", "keyset_version"),
    ("info.quote_ttl.mint_ttl", "mint_quote_ttl_seconds"),
    ("info.quote_ttl.melt_ttl", "melt_quote_ttl_seconds"),
    ("info.http_cache.backend", ""),
    ("info.http_cache.ttl", "http_cache_ttl_seconds"),
    ("info.http_cache.tti", "http_cache_tti_seconds"),
    ("mint_info.name", "name"),
    ("mint_info.description", "description"),
    ("mint_info.description_long", "description_long"),
    ("mint_info.motd", "motd"),
    ("mint_info.icon_url", "icon_url"),
    ("mint_info.contact_email", "contact_email"),
    (
        "mint_info.contact_nostr_public_key",
        "contact_nostr_public_key",
    ),
    ("mint_info.tos_url", "tos_url"),
    ("limits.max_inputs", "max_inputs"),
    ("limits.max_outputs", "max_outputs"),
    ("mint_management_rpc", "management_rpc"),
    ("payment_backend", "payment_backends"),
    ("fake_wallet", "payment_backends"),
    ("grpc_processor", "lightning_backend_endpoint"),
    ("lnd", "lightning_backend_endpoint"),
    ("cln", "lightning_backend_endpoint"),
    ("ldk_node", "embedded_lightning"),
    ("onchain", "embedded_onchain"),
    ("bdk", "embedded_onchain"),
    ("database", "database_engine"),
    ("auth_database", "authentication_database"),
    ("auth", "authentication"),
    ("signatory", "mint_mnemonic"),
];

/// Bitcoin Core options Proofstorm sets or relies on, by name as `bitcoind`
/// reads it (see [`bitcoin_option`]), with the config field each comes from:
/// "" for a constant, [`RELIES_ON`] for a `bitcoind` default the node's
/// service, storage or logs depend on, [`RUNS_COMMAND`] for an option that
/// runs a shell command. The chain flags are reserved because the node runs
/// regtest. A trailing `*` reserves every name with that prefix, a leading
/// `*` every name with that suffix. Pattern entries come last, so an exact
/// name wins.
const BITCOIN_ARGS: &[(&str, &str)] = &[
    ("bind", RELIES_ON),
    ("blocksdir", RELIES_ON),
    ("chain", ""),
    ("conf", RELIES_ON),
    ("daemon", RELIES_ON),
    ("daemonwait", RELIES_ON),
    ("datadir", ""),
    ("debug", ""),
    ("disablewallet", RELIES_ON),
    ("fallbackfee", "fallback_fee"),
    ("listen", RELIES_ON),
    ("port", RELIES_ON),
    ("printtoconsole", RELIES_ON),
    ("regtest", ""),
    ("rpcmaxconnections", "rpc_max_connections"),
    ("server", ""),
    ("signet", ""),
    ("testnet", ""),
    ("testnet4", ""),
    ("txindex", "txindex"),
    ("walletdir", RELIES_ON),
    ("rpc*", ""),
    ("zmq*", ""),
    ("*notify", RUNS_COMMAND),
];

/// Marks a reserved option Proofstorm leaves at `bitcoind`'s default.
const RELIES_ON: &str = "<default>";
/// Marks a reserved option that runs a shell command in the container.
const RUNS_COMMAND: &str = "<command>";

/// How an implementation's overrides are written.
#[derive(PartialEq, Eq)]
enum Form {
    /// Environment names, matched ignoring case.
    Env,
    /// Dotted TOML paths.
    Toml,
    /// Command-line arguments, matched by option name.
    Args,
}

/// How one implementation takes overrides.
struct Overrides {
    field: &'static str,
    form: Form,
    reserved: &'static [(&'static str, &'static str)],
    capability: Capability,
    description: &'static str,
}

const NUTSHELL: Overrides = Overrides {
    field: "native_env",
    form: Form::Env,
    reserved: NUTSHELL_ENV,
    capability: Capability::MintNativeConfigOverride,
    description: "Extra Nutshell environment variables for settings Proofstorm does not model, passed unchanged and marked unverified. Requires mint.native_config_override in policy.allow; names Proofstorm sets are refused.",
};

const CDK: Overrides = Overrides {
    field: "native_toml",
    form: Form::Toml,
    reserved: CDK_TOML,
    capability: Capability::MintNativeConfigOverride,
    description: "Extra cdk-mintd config.toml keys and tables for settings Proofstorm does not model, merged into the rendered file and marked unverified. Requires mint.native_config_override in policy.allow; keys and tables Proofstorm sets are refused.",
};

const BITCOIN: Overrides = Overrides {
    field: "native_args",
    form: Form::Args,
    reserved: BITCOIN_ARGS,
    capability: Capability::BitcoinNativeConfigOverride,
    description: "Extra bitcoind arguments for settings Proofstorm does not model, such as -testactivationheight=name@height, appended unchanged and marked unverified. Requires bitcoin.native_config_override in policy.allow. Refused: options Proofstorm sets or relies on (bind, blocksdir, chain, conf, daemon, daemonwait, datadir, debug, disablewallet, fallbackfee, listen, port, printtoconsole, regtest, server, signet, testnet, testnet4, txindex, walletdir, rpc*, zmq*) and the *notify options, which run shell commands.",
};

fn overrides(implementation: &str) -> Option<&'static Overrides> {
    match implementation {
        "nutshell" => Some(&NUTSHELL),
        "cdk" => Some(&CDK),
        "bitcoin-core" => Some(&BITCOIN),
        _ => None,
    }
}

/// The option a `bitcoind` argument sets, read as `bitcoind` reads it: one or
/// two leading dashes, the name up to `=`, without a `section.` prefix (such
/// as `regtest.`) or a negating `no`. `None` for anything else, including
/// names `bitcoind` would not accept (they are lowercase letters and digits).
#[must_use]
pub fn bitcoin_option(argument: &str) -> Option<&str> {
    let rest = argument
        .strip_prefix("--")
        .or_else(|| argument.strip_prefix('-'))?;
    let key = rest.split_once('=').map_or(rest, |(key, _)| key);
    let key = key.split_once('.').map_or(key, |(_, name)| name);
    let name = key.strip_prefix("no").unwrap_or(key);
    let valid = !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit());
    valid.then_some(name)
}

/// The policy that allows one implementation's overrides.
#[must_use]
pub fn capability(implementation: &str) -> Option<Capability> {
    overrides(implementation).map(|overrides| overrides.capability)
}

/// The override field for one implementation.
#[must_use]
pub fn field(implementation: &str) -> Option<&'static str> {
    overrides(implementation).map(|overrides| overrides.field)
}

/// Whether `value` is an empty override list or table, which sets nothing
/// and is treated as absent.
fn is_empty(value: &Value) -> bool {
    value.as_array().is_some_and(Vec::is_empty)
        || value.as_object().is_some_and(serde_json::Map::is_empty)
}

/// Whether config field `name` is the implementation's override field and
/// sets nothing; it is then treated as absent.
pub(crate) fn is_unset(implementation: &str, name: &str, value: &Value) -> bool {
    field(implementation) == Some(name) && is_empty(value)
}

/// The authorable, optional config field declared by the backend contract.
pub(crate) fn config_field(implementation: &str) -> Option<(String, ConfigFieldContract)> {
    let overrides = overrides(implementation)?;
    Some((
        overrides.field.into(),
        ConfigFieldContract {
            required: false,
            ..crate::backend::managed_field(
                overrides.description,
                if overrides.form == Form::Args {
                    ConfigValueKind::StringSet
                } else {
                    ConfigValueKind::Object
                },
                ConfigSettingClass::AgentAuthorable,
            )
        },
    ))
}

/// The config field Proofstorm sets `key` from ("" for a constant), or
/// `None` when an override may use it. CDK keys are dotted paths; Bitcoin
/// Core keys are option names from [`bitcoin_option`].
#[must_use]
pub fn reserved(implementation: &str, key: &str) -> Option<&'static str> {
    let overrides = overrides(implementation)?;
    let upper = key.to_ascii_uppercase();
    let matches = |(name, _): &&(&str, &str)| match overrides.form {
        Form::Env => upper == *name || (name.ends_with('_') && upper.starts_with(name)),
        Form::Toml => {
            let inside = |outer: &str, inner: &str| {
                inner
                    .strip_prefix(outer)
                    .is_some_and(|rest| rest.starts_with('.'))
            };
            key == *name || inside(name, key) || inside(key, name)
        }
        Form::Args => {
            if let Some(prefix) = name.strip_suffix('*') {
                key.starts_with(prefix)
            } else if let Some(suffix) = name.strip_prefix('*') {
                key.ends_with(suffix)
            } else {
                key == *name
            }
        }
    };
    overrides
        .reserved
        .iter()
        .find(matches)
        .map(|(_, field)| *field)
}

/// Setting names a pinned Nutshell release reads: the upper-cased fields of
/// its `cashu.core.settings.Settings` (no env prefix or aliases), listed from
/// that release's upstream image. A candidate build has no list.
fn nutshell_settings(version: &str) -> Option<&'static str> {
    match version {
        "0.20.3" => Some(include_str!("native_settings/nutshell-0.20.3.txt")),
        "0.21.0" => Some(include_str!("native_settings/nutshell-0.21.0.txt")),
        "0.22.1" => Some(include_str!("native_settings/nutshell-0.22.1.txt")),
        _ => None,
    }
}

/// Refuse `native_env` names the selected Nutshell release has no setting
/// for: Nutshell ignores them, so a typo would silently change nothing.
/// Candidate builds have no pinned list, so their names stay unchecked: a
/// candidate's new setting must pass.
pub(crate) fn validate_release_names(
    component: &ComponentSpec,
    entry: &crate::CatalogEntry,
) -> Result<(), String> {
    if component.implementation != "nutshell" || entry.source.is_some() {
        return Ok(());
    }
    let version = &entry.version;
    let Some(known) = nutshell_settings(version) else {
        return Ok(());
    };
    let unknown = override_keys(component)
        .into_iter()
        .filter(|name| {
            !known
                .lines()
                .any(|setting| setting.eq_ignore_ascii_case(name))
        })
        .collect::<Vec<_>>();
    if unknown.is_empty() {
        return Ok(());
    }
    Err(format!(
        "native_config_override_unknown: component {:?} native_env names settings Nutshell {version} does not read: {}",
        component.id,
        unknown.join(", ")
    ))
}

/// The override keys a component sets: env names, dotted TOML leaf paths, or
/// `-option` names. Values stay out: they may hold secrets.
#[must_use]
pub fn override_keys(component: &ComponentSpec) -> Vec<String> {
    let Some(overrides) = overrides(&component.implementation) else {
        return vec![];
    };
    let Some(value) = component.config.get(overrides.field) else {
        return vec![];
    };
    let mut keys = Vec::new();
    if overrides.form == Form::Args {
        keys.extend(
            value
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter_map(bitcoin_option)
                .map(|option| format!("-{option}")),
        );
    } else {
        leaf_paths(value, &mut Vec::new(), &mut keys);
    }
    // Map order depends on serde_json features; the lock must not.
    keys.sort();
    keys.dedup();
    keys
}

/// The arguments a component passes straight to its program, values
/// included, for implementations that take arguments; empty otherwise.
/// Callers that show them mask secret values.
#[must_use]
pub fn override_arguments(component: &ComponentSpec) -> Vec<String> {
    overrides(&component.implementation)
        .filter(|overrides| overrides.form == Form::Args)
        .and_then(|overrides| component.config.get(overrides.field))
        .and_then(Value::as_array)
        .map(|args| {
            args.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn leaf_paths<'a>(value: &'a Value, path: &mut Vec<&'a str>, paths: &mut Vec<String>) {
    match value {
        Value::Object(map) if !map.is_empty() || path.is_empty() => {
            for (key, value) in map {
                path.push(key);
                leaf_paths(value, path, paths);
                path.pop();
            }
        }
        _ => paths.push(path.join(".")),
    }
}

/// Plan-time checks: opt-in, shape, and keys Proofstorm sets.
pub(crate) fn validate(cell: &CellSpec, issues: &mut Vec<ValidationIssue>) {
    for (index, component) in cell.components.iter().enumerate() {
        let Some(overrides) = overrides(&component.implementation) else {
            continue;
        };
        let Some(value) = component
            .config
            .get(overrides.field)
            .filter(|v| !is_empty(v))
        else {
            continue;
        };
        let path = format!("/components/{index}/config/{}", overrides.field);
        if !cell.policy.allow.contains(&overrides.capability) {
            let capability = serde_json::to_value(overrides.capability)
                .expect("capabilities serialize as strings");
            crate::validation::issue(
                issues,
                "native_config_override_not_allowed",
                &path,
                format!(
                    "passes settings Proofstorm does not verify; add {capability} to policy.allow to enable it"
                ),
            );
        }
        if let Err(message) = shape(overrides, value) {
            crate::validation::issue(issues, "native_config_override_invalid", path, message);
            continue;
        }
        if overrides.form == Form::Args {
            for (position, argument) in value.as_array().into_iter().flatten().enumerate() {
                let option = argument.as_str().and_then(bitcoin_option).unwrap_or("");
                if let Some(source) = reserved(&component.implementation, option) {
                    crate::validation::issue(
                        issues,
                        "native_config_override_managed",
                        format!("{path}/{position}"),
                        managed_message(source),
                    );
                }
            }
            continue;
        }
        for key in override_keys(component) {
            // CDK refuses to start with both; /config/keyset_version writes use_keyset_v2.
            if component.implementation == "cdk"
                && key == "info.keyset_version"
                && component
                    .config
                    .get("keyset_version")
                    .and_then(Value::as_str)
                    .is_some_and(|version| !version.is_empty())
            {
                crate::validation::issue(
                    issues,
                    "native_config_override_conflict",
                    format!("{path}/info/keyset_version"),
                    "CDK refuses keyset_version beside use_keyset_v2, which /config/keyset_version writes; leave /config/keyset_version empty",
                );
                continue;
            }
            let Some(source) = reserved(&component.implementation, &key) else {
                continue;
            };
            let pointer = key
                .split('.')
                .map(|segment| segment.replace('~', "~0").replace('/', "~1"))
                .collect::<Vec<_>>()
                .join("/");
            crate::validation::issue(
                issues,
                "native_config_override_managed",
                format!("{path}/{pointer}"),
                managed_message(source),
            );
        }
    }
}

fn managed_message(source: &str) -> String {
    match source {
        "" => "Proofstorm sets this".into(),
        RELIES_ON => "Proofstorm relies on bitcoind's default for this".into(),
        RUNS_COMMAND => "runs a shell command, which native_args does not allow".into(),
        field => format!("Proofstorm sets this from /config/{field}"),
    }
}

fn shape(overrides: &Overrides, value: &Value) -> Result<(), String> {
    match overrides.form {
        Form::Env => {
            let env = BTreeMap::<String, String>::deserialize(value)
                .map_err(|_| "expected an object of string values".to_owned())?;
            return crate::workspace::validate_env(&env).map_err(Into::into);
        }
        Form::Args => return args_shape(value),
        Form::Toml => {}
    }
    let Some(table) = value.as_object() else {
        return Err("expected an object of TOML keys".into());
    };
    if table.values().any(contains_null) {
        return Err("TOML has no null; omit the key instead".into());
    }
    if value.to_string().len() > MAX_TOML_BYTES {
        return Err(format!("exceeds {MAX_TOML_BYTES} bytes as JSON"));
    }
    Ok(())
}

fn args_shape(value: &Value) -> Result<(), String> {
    let arguments = Vec::<String>::deserialize(value)
        .map_err(|_| "expected an array of argument strings".to_owned())?;
    if arguments.len() > MAX_ARGS {
        return Err(format!("at most {MAX_ARGS} arguments"));
    }
    for (position, argument) in arguments.iter().enumerate() {
        if argument.len() > MAX_ARG_BYTES || argument.chars().any(char::is_control) {
            return Err(format!(
                "argument {position} must be at most {MAX_ARG_BYTES} bytes without control characters"
            ));
        }
        if bitcoin_option(argument).is_none() {
            return Err(format!(
                "argument {position} must be -name or -name=value, with a name of lowercase letters and digits"
            ));
        }
    }
    Ok(())
}

fn contains_null(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Array(items) => items.iter().any(contains_null),
        Value::Object(map) => map.values().any(contains_null),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::reserved;
    use crate::validate_cell;

    fn cell(nutshell: &Value, cdk: &Value, allow: &Value) -> crate::CellSpec {
        let mint = |id: &str, implementation: &str, version: &str, config: &Value| json!({"id": id, "kind": "mint", "implementation": implementation, "config_version": version, "control": "target", "config": config});
        serde_json::from_value(json!({
            "api_version": crate::API_VERSION,
            "name": "native-overrides",
            "components": [
                mint("nutshell", "nutshell", "nutshell-mint/0.21/v1", nutshell),
                mint("cdk", "cdk", "cdk-mintd/0.18/v1", cdk)
            ],
            "links": [],
            "policy": {"allow": allow, "limits": {"max_components": 64, "max_links": 256, "max_config_bytes": 65536}}
        }))
        .unwrap()
    }

    fn issues(cell: &crate::CellSpec) -> Vec<(String, String, String)> {
        validate_cell(cell)
            .issues
            .into_iter()
            .filter(|issue| issue.code.starts_with("native_config_override"))
            .map(|issue| (issue.code, issue.path, issue.message))
            .collect()
    }

    const ALLOW: &str = "mint.native_config_override";
    const ALLOW_BITCOIN: &str = "bitcoin.native_config_override";

    fn bitcoin(native_args: &Value, allow: &Value) -> crate::CellSpec {
        serde_json::from_value(json!({
            "api_version": crate::API_VERSION,
            "name": "native-args",
            "components": [{"id": "chain", "kind": "bitcoin", "implementation": "bitcoin-core", "config_version": "bitcoin-core/31/v1", "control": "target", "config": {"native_args": native_args}}],
            "links": [],
            "policy": {"allow": allow, "limits": {"max_components": 64, "max_links": 256, "max_config_bytes": 65536}}
        }))
        .unwrap()
    }

    #[test]
    fn bitcoin_arguments_need_their_own_policy_entry() {
        let args = json!([
            "-testactivationheight=p2mr@1",
            "-testactivationheight=hashcover@1"
        ]);
        let refused = issues(&bitcoin(&args, &json!([ALLOW])));
        assert_eq!(
            refused,
            [(
                "native_config_override_not_allowed".to_owned(),
                "/components/0/config/native_args".to_owned(),
                "passes settings Proofstorm does not verify; add \"bitcoin.native_config_override\" to policy.allow to enable it".to_owned()
            )]
        );
        assert!(issues(&bitcoin(&args, &json!([ALLOW_BITCOIN]))).is_empty());
        // The mint opt-in still names its own capability.
        let env = json!({"native_env": {"DEBUG": "TRUE"}});
        let mint = issues(&cell(&env, &json!({}), &json!([ALLOW_BITCOIN])));
        assert!(
            mint[0].2.contains("\"mint.native_config_override\""),
            "{mint:?}"
        );
    }

    #[test]
    fn bitcoin_options_proofstorm_sets_are_refused_in_every_spelling() {
        let refused = issues(&bitcoin(
            &json!([
                "-testactivationheight=p2mr@1",
                "--txindex=0",
                "-notxindex",
                "-regtest.rpcport=1",
                "-rpcthreads=8",
                "-zmqpubhashblock=tcp://0.0.0.0:1",
                "-signet",
                "-chain=main",
                "-fallbackfee=0.1",
                "-rpcmaxconnections=4",
                "-acceptnonstdtxn=1"
            ]),
            &json!([ALLOW_BITCOIN]),
        ));
        assert_eq!(
            refused
                .iter()
                .map(|(_, path, message)| (path.as_str(), message.as_str()))
                .collect::<Vec<_>>(),
            [
                (
                    "/components/0/config/native_args/1",
                    "Proofstorm sets this from /config/txindex"
                ),
                (
                    "/components/0/config/native_args/2",
                    "Proofstorm sets this from /config/txindex"
                ),
                ("/components/0/config/native_args/3", "Proofstorm sets this"),
                ("/components/0/config/native_args/4", "Proofstorm sets this"),
                ("/components/0/config/native_args/5", "Proofstorm sets this"),
                ("/components/0/config/native_args/6", "Proofstorm sets this"),
                ("/components/0/config/native_args/7", "Proofstorm sets this"),
                (
                    "/components/0/config/native_args/8",
                    "Proofstorm sets this from /config/fallback_fee"
                ),
                (
                    "/components/0/config/native_args/9",
                    "Proofstorm sets this from /config/rpc_max_connections"
                ),
            ]
        );
    }

    /// The node's service, storage and logs depend on bitcoind defaults that
    /// Proofstorm does not pass; options that run shell commands are closed.
    #[test]
    fn bitcoin_options_the_node_relies_on_or_that_run_commands_are_refused() {
        const DEFAULT: &str = "Proofstorm relies on bitcoind's default for this";
        const COMMAND: &str = "runs a shell command, which native_args does not allow";
        for (argument, message) in [
            ("-port=18445", DEFAULT),
            ("-bind=127.0.0.1", DEFAULT),
            ("-nolisten", DEFAULT),
            ("-listen=0", DEFAULT),
            ("-daemon", DEFAULT),
            ("-daemonwait=1", DEFAULT),
            ("-disablewallet", DEFAULT),
            ("-printtoconsole=0", DEFAULT),
            ("-conf=/tmp/bitcoin.conf", DEFAULT),
            ("-blocksdir=/tmp", DEFAULT),
            ("-walletdir=/tmp", DEFAULT),
            ("-blocknotify=touch /tmp/block", COMMAND),
            ("-regtest.walletnotify=touch /tmp/tx", COMMAND),
            ("-alertnotify=x", COMMAND),
            ("-startupnotify=x", COMMAND),
            ("-shutdownnotify=x", COMMAND),
        ] {
            let refused = issues(&bitcoin(&json!([argument]), &json!([ALLOW_BITCOIN])));
            assert_eq!(
                refused,
                [(
                    "native_config_override_managed".to_owned(),
                    "/components/0/config/native_args/0".to_owned(),
                    message.to_owned()
                )],
                "{argument}"
            );
        }
        // Neighbouring names stay open.
        let open = json!([
            "-whitebind=127.0.0.1:18500",
            "-listenonion=0",
            "-debuglogfile=x.log"
        ]);
        assert!(issues(&bitcoin(&open, &json!([ALLOW_BITCOIN]))).is_empty());
    }

    #[test]
    fn the_bitcoin_field_description_lists_every_refused_option() {
        let description = super::BITCOIN.description;
        let (_, rest) = description.split_once("relies on (").unwrap();
        let (list, rest) = rest.split_once(')').unwrap();
        let mut listed = list.split(", ").collect::<std::collections::BTreeSet<_>>();
        assert!(rest.contains("the *notify options"), "{description}");
        listed.insert("*notify");
        for name in &listed {
            assert!(
                super::BITCOIN_ARGS
                    .iter()
                    .any(|(reserved, _)| reserved == name),
                "{name} is listed but not reserved"
            );
        }
        for (name, _) in super::BITCOIN_ARGS {
            let covered = listed.contains(name)
                || listed.iter().any(|pattern| {
                    pattern
                        .strip_suffix('*')
                        .is_some_and(|prefix| name.starts_with(prefix))
                });
            assert!(covered, "{name} is reserved but not listed");
        }
    }

    /// `native_args: []` sets nothing, like `native_toml: {}`: no opt-in, no
    /// shape error, nothing listed as unverified.
    #[test]
    fn empty_overrides_are_treated_as_absent() {
        let chain = bitcoin(&json!([]), &json!([]));
        assert!(issues(&chain).is_empty());
        assert!(crate::validate_component_config(&chain.components[0]).is_ok());
        assert!(super::override_keys(&chain.components[0]).is_empty());
        let mints = cell(
            &json!({"native_env": {}}),
            &json!({"native_toml": {}}),
            &json!([]),
        );
        assert!(issues(&mints).is_empty());
        for mint in &mints.components {
            assert!(
                crate::validate_component_config(mint).is_ok(),
                "{}",
                mint.id
            );
            assert!(super::override_keys(mint).is_empty(), "{}", mint.id);
        }
        // A non-empty list still needs the opt-in.
        assert_eq!(
            issues(&bitcoin(&json!(["-acceptnonstdtxn=1"]), &json!([]))).len(),
            1
        );
    }

    #[test]
    fn bitcoin_arguments_must_be_options_bitcoind_reads() {
        let long = format!("-uacomment={}", "x".repeat(256));
        for (args, message) in [
            (
                json!(["testactivationheight=p2mr@1"]),
                "argument 0 must be -name or -name=value",
            ),
            (
                json!(["-ok=1", "-TXINDEX=1"]),
                "argument 1 must be -name or -name=value",
            ),
            (json!(["-"]), "argument 0 must be -name"),
            (json!(["---txindex"]), "argument 0 must be -name"),
            (
                json!(["-uacomment=a\nb"]),
                "argument 0 must be at most 256 bytes",
            ),
            (json!([long]), "argument 0 must be at most 256 bytes"),
            (
                json!({"-txindex": "1"}),
                "expected an array of argument strings",
            ),
            (
                json!(
                    (0..65)
                        .map(|n| format!("-uacomment={n}"))
                        .collect::<Vec<_>>()
                ),
                "at most 64 arguments",
            ),
        ] {
            let refused = issues(&bitcoin(&args, &json!([ALLOW_BITCOIN])));
            assert_eq!(refused.len(), 1, "{args}: {refused:?}");
            assert_eq!(refused[0].0, "native_config_override_invalid", "{args}");
            assert!(
                refused[0].2.starts_with(message),
                "{args}: {}",
                refused[0].2
            );
        }
    }

    #[test]
    fn the_lock_lists_bitcoin_option_names_without_values() {
        let cell = bitcoin(
            &json!([
                "-vbparams=x:1:2",
                "-testactivationheight=p2mr@1",
                "--testactivationheight=hashcover@1",
                "-nopersistmempool"
            ]),
            &json!([ALLOW_BITCOIN]),
        );
        assert_eq!(
            super::override_keys(&cell.components[0]),
            ["-persistmempool", "-testactivationheight", "-vbparams"]
        );
    }

    #[test]
    fn overrides_require_the_cell_policy_opt_in_on_their_own_field() {
        let env = json!({"native_env": {"MINT_MNEMONIC": "abandon"}});
        let toml = json!({"native_toml": {"info": {"new_flag": true}}});
        assert!(issues(&cell(&json!({}), &json!({}), &json!([]))).is_empty());
        let refused = issues(&cell(&env, &toml, &json!(["mint.quote_payment_override"])));
        assert_eq!(
            refused
                .iter()
                .map(|(code, path, _)| (code.as_str(), path.as_str()))
                .collect::<Vec<_>>(),
            [
                (
                    "native_config_override_not_allowed",
                    "/components/0/config/native_env"
                ),
                (
                    "native_config_override_not_allowed",
                    "/components/1/config/native_toml"
                ),
            ]
        );
        assert!(issues(&cell(&env, &toml, &json!([ALLOW]))).is_empty());
    }

    #[test]
    fn a_native_keyset_version_needs_the_modelled_one_empty() {
        let pinned = json!({"native_toml": {"info": {"keyset_version": "02"}}});
        assert!(issues(&cell(&json!({}), &pinned, &json!([ALLOW]))).is_empty());
        let mut both = pinned.clone();
        both["keyset_version"] = json!("01");
        let refused = issues(&cell(&json!({}), &both, &json!([ALLOW])));
        assert_eq!(
            refused
                .iter()
                .map(|(code, path, _)| (code.as_str(), path.as_str()))
                .collect::<Vec<_>>(),
            [(
                "native_config_override_conflict",
                "/components/1/config/native_toml/info/keyset_version"
            )]
        );
        let mut legacy = json!({"native_toml": {"info": {"use_keyset_v2": true}}});
        let refused = issues(&cell(&json!({}), &legacy, &json!([ALLOW])));
        assert_eq!(
            refused[0].2,
            "Proofstorm sets this from /config/keyset_version"
        );
        legacy["keyset_version"] = json!("");
        assert_eq!(issues(&cell(&json!({}), &legacy, &json!([ALLOW]))).len(), 1);
    }

    #[test]
    fn keys_proofstorm_sets_are_refused_with_their_source_field() {
        let refused = issues(&cell(
            &json!({"native_env": {
                "mint_database": "/tmp", "MINT_PRIVATE_KEY": "x", "MINT_LND_REST_ADMIN_MACAROON": "x",
                "MINT_REDIS_CACHE_TTL": "1", "MINT_MNEMONIC": "abandon"
            }}),
            &json!({"native_toml": {
                "info": {"input_fee_ppk": 1, "new_flag": true, "http_cache": {"backend": "redis"}},
                "database": {"postgres": {"url": "x"}},
                "limits": "flat",
                "prometheus": {"enabled": true}
            }}),
            &json!([ALLOW]),
        ));
        assert_eq!(
            refused
                .iter()
                .map(|(_, path, message)| (path.as_str(), message.as_str()))
                .collect::<Vec<_>>(),
            [
                (
                    "/components/0/config/native_env/MINT_LND_REST_ADMIN_MACAROON",
                    "Proofstorm sets this from /config/lightning_backend_credentials"
                ),
                (
                    "/components/0/config/native_env/MINT_PRIVATE_KEY",
                    "Proofstorm sets this from /config/mint_private_key"
                ),
                (
                    "/components/0/config/native_env/MINT_REDIS_CACHE_TTL",
                    "Proofstorm sets this from /config/redis_cache_ttl_seconds"
                ),
                (
                    "/components/0/config/native_env/mint_database",
                    "Proofstorm sets this from /config/database"
                ),
                (
                    "/components/1/config/native_toml/database/postgres/url",
                    "Proofstorm sets this from /config/database_engine"
                ),
                (
                    "/components/1/config/native_toml/info/http_cache/backend",
                    "Proofstorm sets this"
                ),
                (
                    "/components/1/config/native_toml/info/input_fee_ppk",
                    "Proofstorm sets this from /config/input_fee_ppk"
                ),
                (
                    "/components/1/config/native_toml/limits",
                    "Proofstorm sets this from /config/max_inputs"
                ),
            ]
        );
    }

    #[test]
    fn reserved_cdk_paths_cover_tables_and_prefixes_but_not_neighbours() {
        assert_eq!(reserved("cdk", "info.url"), Some("public_url"));
        assert_eq!(reserved("cdk", "info"), Some("public_url"));
        assert_eq!(reserved("cdk", "info.url.scheme"), Some("public_url"));
        assert_eq!(
            reserved("cdk", "lnd.address"),
            Some("lightning_backend_endpoint")
        );
        assert_eq!(reserved("cdk", "info.urls"), None);
        assert_eq!(reserved("cdk", "info.new_flag"), None);
        assert_eq!(reserved("cdk", "lndx.address"), None);
        assert_eq!(reserved("nutshell", "Tor"), Some("tor"));
        assert_eq!(
            reserved("nutshell", "MINT_BACKEND_BOLT12_SAT"),
            Some("backend_kind")
        );
        assert_eq!(reserved("nutshell", "MINT_MNEMONIC"), None);
        assert_eq!(reserved("workspace", "PATH"), None);
    }

    #[test]
    fn override_shapes_are_bounded() {
        let codes = |nutshell: Value, cdk: Value| {
            issues(&cell(&nutshell, &cdk, &json!([ALLOW])))
                .into_iter()
                .map(|(code, path, _)| format!("{code} {path}"))
                .collect::<Vec<_>>()
        };
        let invalid_env = |env: Value| codes(json!({"native_env": env}), json!({}));
        for env in [
            json!({"PROOFSTORM_X": "1"}),
            json!({"1BAD": "1"}),
            json!({"MINT_X": 1}),
            json!({"MINT_X": "x".repeat(4097)}),
            Value::Object(
                (0..65)
                    .map(|i| (format!("MINT_X{i}"), json!("1")))
                    .collect(),
            ),
        ] {
            assert_eq!(
                invalid_env(env.clone()),
                ["native_config_override_invalid /components/0/config/native_env"],
                "{env}"
            );
        }
        for toml in [
            json!({"info": {"new_flag": null}}),
            json!({"new": [1, null]}),
            json!({"new": "x".repeat(8193)}),
        ] {
            assert_eq!(
                codes(json!({}), json!({"native_toml": toml})),
                ["native_config_override_invalid /components/1/config/native_toml"]
            );
        }
        assert_eq!(
            codes(json!({}), json!({"native_toml": ["x"]})),
            ["native_config_override_invalid /components/1/config/native_toml"]
        );
        // Each bound says which one was crossed.
        let message = |env: Value| {
            issues(&cell(
                &json!({"native_env": env}),
                &json!({}),
                &json!([ALLOW]),
            ))
            .remove(0)
            .2
        };
        assert_eq!(
            message(json!({"1BAD": "1"})),
            "environment names must match [A-Za-z_][A-Za-z0-9_]* within 128 bytes"
        );
        assert_eq!(
            message(json!({"PROOFSTORM_X": "1"})),
            "PROOFSTORM_ environment variables are reserved"
        );
    }

    #[test]
    fn nutshell_names_must_be_settings_the_selected_release_reads() {
        let catalog = crate::default_catalog();
        let mint = |version: &str, env: Value| {
            let entry = catalog
                .entries
                .iter()
                .find(|entry| entry.id == "nutshell" && entry.version == version)
                .expect("pinned release");
            let mut component = cell(&json!({"native_env": env}), &json!({}), &json!([ALLOW]))
                .components
                .remove(0);
            component.version = Some(version.into());
            component.config_version.clone_from(&entry.config_version);
            crate::validate_catalog_component(&component, catalog).map(|_| ())
        };
        // Nutshell reads names ignoring case.
        let known = json!({"log_level": "DEBUG", "MINT_WATCHDOG_IGNORE_MISMATCH": "true"});
        assert_eq!(mint("0.21.0", known), Ok(()));
        assert_eq!(
            mint(
                "0.21.0",
                json!({"LOG_LEVEL": "DEBUG", "MINT_MNEMONIC": "x", "MINT_WATCHDOG_IGNORE_MISMACH": "true"})
            ),
            Err("native_config_override_unknown: component \"nutshell\" native_env names settings Nutshell 0.21.0 does not read: MINT_MNEMONIC, MINT_WATCHDOG_IGNORE_MISMACH".into())
        );
        // Each release has its own list: 0.21.0 dropped the Blink backend.
        let blink = json!({"MINT_BLINK_KEY": "x"});
        assert_eq!(mint("0.20.3", blink.clone()), Ok(()));
        assert!(mint("0.21.0", blink).is_err());
    }

    #[test]
    fn every_pinned_nutshell_has_setting_names() {
        // A Nutshell bump needs the new release's names, or typos pass again.
        for platform in [
            crate::CatalogPlatform::LinuxAmd64,
            crate::CatalogPlatform::LinuxArm64,
        ] {
            for entry in crate::catalog_for_platform(platform)
                .entries
                .iter()
                .filter(|entry| entry.id == "nutshell")
            {
                assert!(
                    super::nutshell_settings(&entry.version).is_some(),
                    "list the setting names Nutshell {} reads",
                    entry.version
                );
            }
        }
    }
}
