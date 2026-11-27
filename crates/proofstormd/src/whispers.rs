//! Whisper custody in the controller. Before a start, each `{{name}}` resolves
//! from the cell's vault and its bytes follow the start request to the
//! supervisor. After a finish, saved bytes come back from the supervisor into
//! the vault. Actions and receipts only ever carry shapes.
use super::{Api, Error, Pod, ProofstormCell};
use proofstorm_core::{
    ControllerLimits,
    native::NativeCommand,
    whisper::{self, MAX_ARGUMENT_BYTES, Placement, WhisperInput, WhisperShape},
};
use proofstorm_kube::{ComponentExecLiveAction, NativeExecutionRef};
use proofstorm_transfer::{WhisperError, WhisperLimits, Whispers};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

/// Linux caps all arguments plus the environment; leave room for the environment.
const MAX_ARGV_BYTES: usize = 1024 * 1024;

/// Why a command was not started: a stable code and what to do about it.
pub(super) struct Refusal {
    pub code: &'static str,
    pub message: String,
}

fn refuse(code: &'static str, message: impl Into<String>) -> Refusal {
    Refusal {
        code,
        message: message.into(),
    }
}

/// The cell's whisper store, capped by `storm config`'s `controller.whisper_*`.
pub(super) fn open(cell: &ProofstormCell, limits: &ControllerLimits) -> Result<Whispers, Error> {
    Whispers::open(
        &super::private_store::path(cell)?,
        &cell.spec.workspace_id,
        &cell.spec.instance_key,
        WhisperLimits {
            count: limits.whisper_count,
            bytes: limits.whisper_bytes,
        },
    )
    .map_err(|_| Error::LiveExec("whisper storage unavailable".into()))
}

fn placeholders<'a>(names: impl IntoIterator<Item = &'a String>) -> String {
    names
        .into_iter()
        .map(|name| format!("{{{{{name}}}}}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Whispers a start sends: metadata for the command, then the bytes in order.
pub(super) struct Inputs {
    pub list: Vec<WhisperInput>,
    pub bytes: Vec<u8>,
    names: BTreeSet<String>,
}

/// Resolve every `{{name}}` and check the command can take them, before anything
/// starts. Shared names another agent owns are refused here too, so a command
/// with side effects never runs only to lose its result.
pub(super) fn prepare(
    principal: &str,
    cell: &ProofstormCell,
    command: &NativeCommand,
    limits: &ControllerLimits,
) -> Result<Option<Inputs>, Refusal> {
    let names = command.whisper_names();
    let shared: Vec<_> = command
        .whisper
        .iter()
        .filter(|(_, save)| save.share)
        .map(|(name, _)| name)
        .collect();
    if names.is_empty() && shared.is_empty() {
        return Ok(None);
    }
    let unavailable = || {
        refuse(
            "whisper_storage_unavailable",
            "whisper storage is unavailable; the command was not started",
        )
    };
    let store = open(cell, limits).map_err(|_| unavailable())?;
    for name in shared {
        if store.taken(principal, name).map_err(|_| unavailable())? {
            return Err(refuse(
                "whisper_name_taken",
                format!(
                    "another agent already shares a whisper named {name:?}; choose another name. The command was not started."
                ),
            ));
        }
    }
    if names.is_empty() {
        return Ok(None);
    }
    let values = match store.resolve(principal, &names) {
        Ok(values) => values,
        Err(WhisperError::NotFound(missing)) => {
            let near = store.closest(principal, &missing[0]).unwrap_or_default();
            let hint = if near.is_empty() {
                "You have no whispers on this cell yet; save one with whisper first.".to_owned()
            } else {
                format!("Yours and shared ones include {}.", placeholders(&near))
            };
            return Err(refuse(
                "whisper_not_found",
                format!(
                    "no whisper named {}. {hint} The command was not started.",
                    placeholders(&missing)
                ),
            ));
        }
        Err(_) => return Err(unavailable()),
    };
    check_fit(command, &values)?;
    let mut list = Vec::new();
    let mut bytes = Vec::new();
    for (name, value) in &values {
        list.push(WhisperInput {
            name: name.clone(),
            bytes: u32::try_from(value.len()).map_err(|_| unavailable())?,
            sha256: format!("{:x}", Sha256::digest(value)),
        });
        bytes.extend_from_slice(value);
    }
    Ok(Some(Inputs { list, bytes, names }))
}

/// Linux argument limits, and text-only placements, checked with the real values.
fn check_fit(command: &NativeCommand, values: &BTreeMap<String, Vec<u8>>) -> Result<(), Refusal> {
    let fitted = |text: &str, placement| {
        whisper::fill(text, values, placement).map_err(|code| {
            let used = placeholders(&whisper::placeholders(text));
            refuse(
                "whisper_not_text",
                format!(
                    "{code}: {used} holds bytes that are not text or contain NUL, so it cannot go in an argument or script; pass it through stdin. The command was not started."
                ),
            )
        })
    };
    let arguments = if command.argv.is_empty() {
        vec![fitted(&command.script, Placement::Script)?]
    } else {
        command
            .argv
            .iter()
            .map(|arg| fitted(arg, Placement::Argument))
            .collect::<Result<_, _>>()?
    };
    if let Some(longest) = arguments.iter().map(Vec::len).max()
        && longest > MAX_ARGUMENT_BYTES
    {
        return Err(refuse(
            "whisper_argument_too_large",
            format!(
                "with whispers put in, one argument would be {longest} bytes; Linux allows 128 KiB per argument. Pass the whisper through stdin. The command was not started."
            ),
        ));
    }
    if arguments.iter().map(Vec::len).sum::<usize>() > MAX_ARGV_BYTES {
        return Err(refuse(
            "whisper_argument_too_large",
            "with whispers put in, the arguments would exceed 1 MiB; pass large whispers through stdin. The command was not started.",
        ));
    }
    Ok(())
}

/// Count one use of each whisper, once the start is committed.
pub(super) fn used(
    principal: &str,
    cell: &ProofstormCell,
    inputs: &Inputs,
    limits: &ControllerLimits,
) {
    if let Ok(mut store) = open(cell, limits) {
        let _ = store.used(principal, &inputs.names);
    }
}

/// Store what a finished command saved. Returns the receipt's new `whispers`
/// section, with a taken name or a full cell reported under `missed`. Transport
/// or storage failures are errors: the caller retries without rerunning.
pub(super) async fn collect(
    pods: &Api<Pod>,
    reference: &NativeExecutionRef,
    cell: &ProofstormCell,
    action: &super::ProofstormCellAction,
    request: &ComponentExecLiveAction,
    receipt: &Value,
    limits: &ControllerLimits,
) -> Result<Value, Error> {
    let section = &receipt["whispers"];
    let saved: BTreeMap<String, WhisperShape> =
        serde_json::from_value(section["saved"].clone()).unwrap_or_default();
    let mut missed = section["missed"].as_object().cloned().unwrap_or_default();
    let mut kept = BTreeMap::new();
    if !saved.is_empty() {
        let total = saved.values().map(|shape| shape.bytes as usize).sum();
        let bytes = super::native_exec::exec_bounded(
            pods,
            &reference.pod,
            &reference.container,
            super::native_exec::helper_args(reference, "whispers"),
            None,
            total,
        )
        .await?;
        let integrity = || Error::LiveExec("whisper transport integrity".into());
        if bytes.len() != total {
            return Err(integrity());
        }
        let mut store = open(cell, limits)?;
        let mut from = 0;
        for (name, shape) in saved {
            let value = &bytes[from..from + shape.bytes as usize];
            from += shape.bytes as usize;
            let save = request.whisper.get(&name).ok_or_else(integrity)?;
            if format!("{:x}", Sha256::digest(value)) != shape.sha256 {
                return Err(integrity());
            }
            match store.save(
                &action.spec.principal_id,
                &name,
                save.share,
                whisper::kind(value),
                &action.spec.operation_id,
                value,
            ) {
                Ok(_) => {
                    kept.insert(name, WhisperShape::of(value, save.share));
                }
                Err(WhisperError::Taken(_)) => {
                    missed.insert(name, json!({"code":"whisper_name_taken"}));
                }
                Err(WhisperError::Capacity(limit)) => {
                    let setting = if limit == "whisper count" {
                        "controller.whisper_count"
                    } else {
                        "controller.whisper_bytes"
                    };
                    missed.insert(
                        name,
                        json!({"code":"whisper_limit_reached","limit":limit,"setting":setting}),
                    );
                }
                Err(_) => return Err(Error::LiveExec("whisper storage unavailable".into())),
            }
        }
    }
    Ok(json!({"saved": kept, "missed": missed, "stored": true}))
}

/// Largest raw value a peek returns; larger ones go through a command's stdin.
const MAX_PEEK_BYTES: usize = 64 * 1024;

/// Answer a list, peek or delete from the vault. No component runs.
pub(super) async fn reconcile(
    action: &super::ProofstormCellAction,
    context: &super::Context,
) -> Result<super::Action, Error> {
    let super::CellAction::Whisper(request) = &action.spec.action else {
        return Err(Error::ControllerInvariant("whisper action expected"));
    };
    if action.spec.capability != proofstorm_core::Capability::ComponentExecLive {
        return super::patch_invalid_action(
            action,
            context,
            "whispers need native execution capability",
        )
        .await;
    }
    let Ok(cell) = super::private_store::live_cell(action, context).await else {
        return super::patch_action_failure(
            action,
            context,
            "cell_unavailable",
            "the cell is closing or gone; its whispers went with it",
        )
        .await;
    };
    match answer(&cell, &action.spec.principal_id, request, &context.limits) {
        Ok(answered) => {
            super::patch_action_status(
                action,
                context,
                super::ProofstormCellActionStatus {
                    phase: super::ActionPhase::Succeeded,
                    observed_generation: action.metadata.generation,
                    completed_at_unix: Some(super::now_unix()),
                    artifact: Some(super::status_object(answered)),
                    ..super::ProofstormCellActionStatus::default()
                },
            )
            .await?;
            Ok(super::Action::await_change())
        }
        Err(refusal) => {
            super::patch_action_failure(action, context, refusal.code, &refusal.message).await
        }
    }
}

fn answer(
    cell: &ProofstormCell,
    principal: &str,
    request: &proofstorm_kube::WhisperAction,
    limits: &ControllerLimits,
) -> Result<Value, Refusal> {
    use proofstorm_kube::WhisperMethod;
    let unavailable = || {
        refuse(
            "whisper_storage_unavailable",
            "whisper storage is unavailable",
        )
    };
    let mut store = open(cell, limits).map_err(|_| unavailable())?;
    let named = || {
        request
            .whisper_name
            .as_deref()
            .filter(|name| whisper::valid_name(name))
            .ok_or_else(|| refuse("invalid_action", "name a whisper"))
    };
    let not_found = |store: &Whispers, name: &str| {
        let near = store.closest(principal, name).unwrap_or_default();
        let hint = if near.is_empty() {
            "You have no whispers on this cell yet.".to_owned()
        } else {
            format!("Yours and shared ones include {}.", placeholders(&near))
        };
        refuse(
            "whisper_not_found",
            format!(
                "no whisper named {}. {hint}",
                placeholders([&name.to_owned()])
            ),
        )
    };
    match request.method {
        WhisperMethod::List => {
            const PAGE: u32 = 200;
            let list = store
                .list(principal, request.after.as_deref().unwrap_or(""), PAGE)
                .map_err(|_| unavailable())?;
            let next = (list.len() == PAGE as usize)
                .then(|| list.last().map(|record| record.name.clone()))
                .flatten();
            Ok(json!({"whispers": list, "next_after": next}))
        }
        WhisperMethod::Peek => {
            let name = named()?;
            let (record, value) = match store.read(principal, name, request.raw) {
                Ok(found) => found,
                Err(WhisperError::NotFound(_)) => return Err(not_found(&store, name)),
                Err(_) => return Err(unavailable()),
            };
            let mut facts = whisper::describe(&value);
            if record.kind == "cashu_token" {
                facts["token"] = token_facts(&value);
            }
            let mut content = json!({"whisper": record, "facts": facts});
            if request.raw {
                let text = std::str::from_utf8(&value).map_err(|_| {
                    refuse(
                        "whisper_not_text",
                        "this whisper is binary; pass it to a command through stdin",
                    )
                })?;
                if value.len() > MAX_PEEK_BYTES {
                    return Err(refuse(
                        "whisper_too_large_to_peek",
                        "a raw peek returns at most 64 KiB; pass this whisper to a command through stdin",
                    ));
                }
                content["value"] = json!(text);
                content["reminder"] = json!(format!(
                    "use {} in commands; never retype this value",
                    placeholders([&name.to_owned()])
                ));
            }
            Ok(content)
        }
        WhisperMethod::Delete => {
            let name = named()?;
            match store.delete(principal, name) {
                Ok(()) => Ok(json!({"deleted": name})),
                Err(WhisperError::NotFound(_)) => Err(not_found(&store, name)),
                Err(WhisperError::NotOwner(_)) => Err(refuse(
                    "whisper_not_owner",
                    format!("only the agent that saved {name:?} can delete it"),
                )),
                Err(_) => Err(unavailable()),
            }
        }
    }
}

/// Decoded token facts with no secrets: mint, unit, amount, proofs, locks.
fn token_facts(value: &[u8]) -> Value {
    use std::str::FromStr;
    let Ok(token) = std::str::from_utf8(value)
        .ok()
        .and_then(|text| cashu::nuts::Token::from_str(text).ok())
        .ok_or(())
    else {
        return json!({"decoded": false});
    };
    let (proofs, keysets): (usize, BTreeSet<String>) = match &token {
        cashu::nuts::Token::TokenV4(token) => (
            token.token.iter().map(|t| t.proofs.len()).sum(),
            token
                .token
                .iter()
                .map(|t| t.keyset_id.to_string())
                .collect(),
        ),
        cashu::nuts::Token::TokenV3(token) => (
            token.token.iter().map(|t| t.proofs.len()).sum(),
            token
                .token
                .iter()
                .flat_map(|t| t.proofs.iter().map(|p| p.keyset_id.to_string()))
                .collect(),
        ),
    };
    json!({
        "decoded": true,
        "version": if matches!(token, cashu::nuts::Token::TokenV4(_)) { 4 } else { 3 },
        "mint": token.mint_url().ok().map(|url| url.to_string()),
        "unit": token.unit().map(|unit| unit.to_string()),
        "amount": token.value().ok().map(u64::from),
        "proofs": proofs,
        "keyset_ids": keysets,
        "locked": token.spending_conditions().is_ok_and(|conditions| !conditions.is_empty()),
        "memo": token.memo(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vault_defaults_are_the_controller_defaults() {
        let vault = WhisperLimits::default();
        let controller = ControllerLimits::default();
        assert_eq!(vault.count, controller.whisper_count);
        assert_eq!(vault.bytes, controller.whisper_bytes);
    }

    fn command(argv: &[&str], script: &str) -> NativeCommand {
        NativeCommand {
            argv: argv.iter().map(|arg| (*arg).to_owned()).collect(),
            script: script.into(),
            timeout_seconds: 10,
            ..NativeCommand::default()
        }
    }

    #[test]
    fn commands_are_checked_against_linux_argument_limits_before_starting() {
        let values = BTreeMap::from([
            ("tok".to_owned(), b"cashuBtoken".to_vec()),
            ("big".to_owned(), vec![b'x'; MAX_ARGUMENT_BYTES + 1]),
            ("bin".to_owned(), vec![0, 255]),
        ]);
        assert!(check_fit(&command(&["cdk-cli", "receive", "{{tok}}"], ""), &values).is_ok());
        assert!(check_fit(&command(&[], "cocod receive cashu {{tok}}"), &values).is_ok());
        let refused = check_fit(&command(&["sh", "-c", "true", "{{big}}"], ""), &values)
            .err()
            .unwrap();
        assert_eq!(refused.code, "whisper_argument_too_large");
        assert!(refused.message.contains("stdin"));
        let refused = check_fit(&command(&["echo", "{{bin}}"], ""), &values)
            .err()
            .unwrap();
        assert_eq!(refused.code, "whisper_not_text");
        assert!(refused.message.contains("{{bin}}"));
    }

    #[test]
    fn token_facts_decode_without_secrets() {
        assert_eq!(token_facts(b"cashuBnotatoken"), json!({"decoded": false}));
    }
}
