//! Whisper custody in the controller. Before a start, each `{{name}}` resolves
//! from the cell's vault and its bytes follow the start request to the
//! supervisor. After a finish, saved bytes come back from the supervisor into
//! the vault. Actions and receipts only ever carry shapes.
use super::{Api, Error, Pod, ProofstormCell};
use proofstorm_core::{
    ControllerLimits,
    native::NativeCommand,
    whisper::{self, MAX_ARGUMENT_BYTES, Placement, WhisperInput, WhisperSave, WhisperShape},
};
use proofstorm_kube::{ComponentExecLiveAction, NativeExecutionRef};
use proofstorm_transfer::{
    Audience, WhisperError, WhisperFilter, WhisperLimits, WhisperRecord, Whispers,
};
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

/// Who besides its owner may use a whisper saved as `save` asks.
fn audience(save: &WhisperSave) -> Audience {
    if save.share {
        Audience::Cell
    } else if save.share_with.is_empty() {
        Audience::Owner
    } else {
        Audience::Agents(save.share_with.iter().cloned().collect())
    }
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
        .filter(|(_, save)| save.shared())
        .map(|(name, _)| name)
        .collect();
    if names.is_empty() && command.whisper.is_empty() {
        return Ok(None);
    }
    let unavailable = || {
        refuse(
            "whisper_storage_unavailable",
            "whisper storage is unavailable; the command was not started",
        )
    };
    let store = open(cell, limits).map_err(|_| unavailable())?;
    // Room is checked before running: once a command has run, its saves always
    // land, because refusing then would lose a value it already made.
    let saves: Vec<&str> = command.whisper.keys().map(String::as_str).collect();
    if !saves.is_empty() {
        match store.room(principal, &saves) {
            Ok(()) => {}
            Err(WhisperError::Capacity(limit)) => return Err(full(&store, limit)),
            Err(_) => return Err(unavailable()),
        }
    }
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
                    "no whisper named {}. {hint} For literal braces, write \\{{{{name}}}}. The command was not started.",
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
    let missed = section["missed"].as_object().cloned().unwrap_or_default();
    let mut notes = serde_json::Map::new();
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
                &audience(save),
                whisper::kind(value),
                &action.spec.operation_id,
                value,
            ) {
                Ok(_) => {
                    kept.insert(name, WhisperShape::of(value, save));
                }
                Err(WhisperError::Taken(_)) => {
                    // Another agent shared this name while the command ran. Keep the
                    // value as this agent's own whisper rather than lose it.
                    store
                        .save(
                            &action.spec.principal_id,
                            &name,
                            &Audience::Owner,
                            whisper::kind(value),
                            &action.spec.operation_id,
                            value,
                        )
                        .map_err(|_| Error::LiveExec("whisper storage unavailable".into()))?;
                    kept.insert(name.clone(), WhisperShape::private(value));
                    notes.insert(
                        name,
                        json!("another agent shared this name while the command ran; saved as your private whisper"),
                    );
                }
                Err(_) => return Err(Error::LiveExec("whisper storage unavailable".into())),
            }
        }
    }
    let mut section = json!({"saved": kept, "missed": missed, "stored": true});
    if !notes.is_empty() {
        section["notes"] = json!(notes);
    }
    Ok(section)
}

/// A refusal that says how full the cell is and which setting raises the cap.
fn full(store: &Whispers, limit: &str) -> Refusal {
    let (count, bytes, caps) = store.usage().unwrap_or((0, 0, WhisperLimits::default()));
    let (held, setting) = if limit == "whisper count" {
        (
            format!("{count} of {} whispers", caps.count),
            "controller.whisper_count",
        )
    } else {
        (
            format!("{bytes} of {} whisper bytes", caps.bytes),
            "controller.whisper_bytes",
        )
    };
    refuse(
        "whisper_limit_reached",
        format!(
            "this cell holds {held}; delete some with whisper_delete, or raise {setting} with storm config. The command was not started."
        ),
    )
}

/// Largest raw value a peek returns; larger ones go through a command's stdin.
/// MCP results carry their content twice (structured and as text) inside a
/// 32 KiB response, and the journal stores at most 32 KiB per result. Whisper
/// answers stay under this, measured as JSON (escapes included).
const ANSWER_BYTES: usize = 12 * 1024;
/// Most whispers one list page returns, however small they are.
const LIST_PAGE: u32 = 200;

/// How much one search reads: whispers, and value bytes decoded. A search that
/// stops early names where the next call goes on, even after a page with no
/// matches.
#[derive(Debug, Clone, Copy)]
struct Budget {
    records: usize,
    bytes: usize,
}
const SEARCH: Budget = Budget {
    records: 1000,
    bytes: 16 * 1024 * 1024,
};
/// Longest text a search looks for.
const MAX_QUERY_CHARS: usize = 200;

/// One list page from one more than a page of records: it stops at
/// `LIST_PAGE` records or before its JSON passes `ANSWER_BYTES`, and names
/// where the next page starts when more remain.
fn list_page(found: Vec<WhisperRecord>) -> (Vec<WhisperRecord>, Option<String>) {
    let total = found.len();
    let mut page = Vec::new();
    let mut size = 64;
    for record in found {
        let record_size = json_size(&record) + 1;
        if page.len() == LIST_PAGE as usize
            || (size + record_size > ANSWER_BYTES && !page.is_empty())
        {
            break;
        }
        size += record_size;
        page.push(record);
    }
    let next = (page.len() < total)
        .then(|| page.last().map(|record| record.name.clone()))
        .flatten();
    (page, next)
}

fn json_size(value: &impl serde::Serialize) -> usize {
    serde_json::to_vec(value).map_or(usize::MAX, |encoded| encoded.len())
}

/// What `whisper_peek` decodes from a value: kind, size, hash, amounts,
/// networks, expiry, and a cashu token's mint, unit and locks.
fn decoded(kind: &str, value: &[u8]) -> Value {
    let mut facts = whisper::describe(value);
    if kind == "cashu_token" {
        facts["token"] = token_facts(value);
    }
    facts
}

/// Every scalar under `value`, by dotted path (array items by index).
fn flatten(path: &str, value: &Value, fields: &mut Vec<(String, Value)>) {
    match value {
        Value::Object(map) => {
            for (key, value) in map {
                flatten(&format!("{path}.{key}"), value, fields);
            }
        }
        Value::Array(items) => {
            for (index, value) in items.iter().enumerate() {
                flatten(&format!("{path}.{index}"), value, fields);
            }
        }
        Value::Null => {}
        scalar => fields.push((path.to_owned(), scalar.clone())),
    }
}

/// The fields of a whisper that contain `query`, ignoring case: its name,
/// owner, kind, hash, who it is shared with, and its decoded facts. Never the
/// value, nor the first and last characters a peek shows of it: a search over
/// a value is a way to guess it.
fn matched(record: &WhisperRecord, facts: &Value, query: &str) -> serde_json::Map<String, Value> {
    let mut fields = vec![
        ("name".to_owned(), json!(record.name)),
        ("owner".to_owned(), json!(record.owner)),
        ("kind".to_owned(), json!(record.kind)),
        ("sha256".to_owned(), json!(record.sha256)),
    ];
    flatten("shared_with", &json!(record.shared_with), &mut fields);
    for (key, value) in facts.as_object().into_iter().flatten() {
        if !["kind", "bytes", "sha256", "starts_with", "ends_with"].contains(&key.as_str()) {
            flatten(key, value, &mut fields);
        }
    }
    let query = query.to_lowercase();
    fields
        .into_iter()
        .filter(|(_, value)| {
            value
                .as_str()
                .map_or_else(|| value.to_string(), str::to_owned)
                .to_lowercase()
                .contains(&query)
        })
        .collect()
}

/// One page of the whispers `query` finds, each with the fields it was found
/// in under `matched`. Values are decoded where they are kept and never leave.
fn search(
    store: &Whispers,
    principal: &str,
    filter: &WhisperFilter<'_>,
    after: &str,
    query: &str,
    budget: Budget,
) -> Result<Value, WhisperError> {
    let mut page = Vec::new();
    let mut size = 64;
    let (mut read, mut bytes) = (0, 0);
    let mut last = None;
    let mut more = false;
    store.scan(principal, filter, after, |record, value| {
        if read == budget.records || (read > 0 && bytes + value.len() > budget.bytes) {
            more = true;
            return false;
        }
        let found = matched(&record, &decoded(&record.kind, value), query);
        if !found.is_empty() {
            let mut entry = json!(record);
            entry["matched"] = Value::Object(found);
            let entry_size = json_size(&entry) + 1;
            if page.len() == LIST_PAGE as usize
                || (size + entry_size > ANSWER_BYTES && !page.is_empty())
            {
                more = true;
                return false;
            }
            size += entry_size;
            page.push(entry);
        }
        read += 1;
        bytes += value.len();
        last = Some(record.name);
        true
    })?;
    Ok(json!({"whispers": page, "next_after": if more { last } else { None }}))
}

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
            let filter = WhisperFilter {
                kind: request.kind.as_deref(),
                owner: request.owner.as_deref(),
            };
            let after = request.after.as_deref().unwrap_or("");
            if let Some(query) = request.query.as_deref() {
                if query.trim().is_empty() || query.chars().count() > MAX_QUERY_CHARS {
                    return Err(refuse(
                        "whisper_query_invalid",
                        format!("query is 1 to {MAX_QUERY_CHARS} characters of text to find"),
                    ));
                }
                return search(&store, principal, &filter, after, query, SEARCH)
                    .map_err(|_| unavailable());
            }
            let found = store
                .list(principal, &filter, after, LIST_PAGE + 1)
                .map_err(|_| unavailable())?;
            let (page, next) = list_page(found);
            Ok(json!({"whispers": page, "next_after": next}))
        }
        WhisperMethod::Peek => {
            let name = named()?;
            // Only a raw peek that returns the value records a reveal.
            let (record, value) = match store.read(principal, name, false) {
                Ok(found) => found,
                Err(WhisperError::NotFound(_)) => return Err(not_found(&store, name)),
                Err(_) => return Err(unavailable()),
            };
            let mut content = json!({"whisper": record, "facts": decoded(&record.kind, &value)});
            if request.raw {
                let text = std::str::from_utf8(&value).map_err(|_| {
                    refuse(
                        "whisper_not_text",
                        "this whisper is binary; pass it to a command through stdin",
                    )
                })?;
                if json_size(&text) > ANSWER_BYTES {
                    return Err(refuse(
                        "whisper_too_large_to_peek",
                        "a raw peek returns values up to about 12 KiB; use this whisper in a command as {{name}} instead",
                    ));
                }
                let (record, _) = store
                    .read(principal, name, true)
                    .map_err(|_| unavailable())?;
                content["whisper"] = json!(record);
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
    fn list_pages_fit_the_answer_size_and_say_where_to_continue() {
        let record = |i: usize| WhisperRecord {
            name: format!("page-whisper-{i:04}"),
            owner: "seat-07".into(),
            mine: true,
            shared: false,
            shared_with: Vec::new(),
            kind: "cashu_token".into(),
            bytes: 1800,
            sha256: "a".repeat(64),
            saved_at_unix: 1_795_000_000,
            saved_by_operation: format!("seat-save-{i:08}-long-request-id"),
            uses: 3,
            revealed: false,
        };
        let (page, next) = list_page((0..201).map(record).collect());
        assert!(
            page.len() < 200,
            "a full page of large records is cut by size"
        );
        assert!(json_size(&json!({"whispers": page, "next_after": next})) <= ANSWER_BYTES);
        assert_eq!(next.as_deref(), Some(page.last().unwrap().name.as_str()));
        let (all, none) = list_page((0..3).map(record).collect());
        assert_eq!((all.len(), none), (3, None));
    }

    #[test]
    fn token_facts_decode_without_secrets() {
        assert_eq!(token_facts(b"cashuBnotatoken"), json!({"decoded": false}));
    }

    /// A vault holding alice's cell-wide token and private address, and bob's
    /// note shared with alice.
    fn vault() -> (tempfile::TempDir, Whispers) {
        // NUT-00's test vector: 1 sat from http://localhost:3338, memo "Thank you".
        const TOKEN: &str = "cashuBpGF0gaJhaUgArSaMTR9YJmFwgaNhYQFhc3hAOWE2ZGJiODQ3YmQyMzJiYTc2ZGIwZGYxOTcyMTZiMjlkM2I4Y2MxNDU1M2NkMjc4MjdmYzFjYzk0MmZlZGI0ZWFjWCEDhhhUP_trhpXfStS6vN6So0qWvc2X3O4NfM-Y1HISZ5JhZGlUaGFuayB5b3VhbXVodHRwOi8vbG9jYWxob3N0OjMzMzhhdWNzYXQ=";
        const ADDRESS: &str = "bcrt1qw508d6qejxtdg4y5r3zarvary0c5xw7kygt080";
        let root = tempfile::tempdir().unwrap();
        let mut store = Whispers::open(
            &root.path().join("cell"),
            "workspace",
            "cell",
            WhisperLimits::default(),
        )
        .unwrap();
        let to_alice = Audience::Agents(BTreeSet::from(["alice".to_owned()]));
        for (owner, name, audience, kind, value) in [
            ("alice", "tok", Audience::Cell, "cashu_token", TOKEN),
            ("alice", "addr", Audience::Owner, "bitcoin_address", ADDRESS),
            (
                "bob",
                "note",
                to_alice,
                "text",
                "the recovery words are here",
            ),
        ] {
            store
                .save(owner, name, &audience, kind, "op", value.as_bytes())
                .unwrap();
        }
        (root, store)
    }

    /// Each hit's name and the fields it was found in.
    fn hits(found: &Value) -> Vec<(String, Value)> {
        found["whispers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|hit| {
                (
                    hit["name"].as_str().unwrap().to_owned(),
                    hit["matched"].clone(),
                )
            })
            .collect()
    }

    fn hit(name: &str, matched: Value) -> (String, Value) {
        (name.to_owned(), matched)
    }

    #[test]
    fn searches_find_names_and_decoded_facts_never_values() {
        let (_root, store) = vault();
        let all = WhisperFilter::default();
        let find = |principal: &str, filter: &WhisperFilter<'_>, query: &str| {
            hits(&search(&store, principal, filter, "", query, SEARCH).unwrap())
        };
        // Decoded facts, ignoring case: a token's mint and memo, an address's network.
        assert_eq!(
            find("alice", &all, "LOCALHOST:3338"),
            [hit("tok", json!({"token.mint": "http://localhost:3338"}))]
        );
        assert_eq!(
            find("alice", &all, "thank you"),
            [hit("tok", json!({"token.memo": "Thank you"}))]
        );
        assert_eq!(
            find("alice", &all, "regtest"),
            [hit("addr", json!({"address.network": "regtest"}))]
        );
        // Owners and audiences; only whispers the caller can use.
        assert_eq!(
            find("bob", &all, "alice"),
            [
                hit("note", json!({"shared_with.0": "alice"})),
                hit("tok", json!({"owner": "alice"}))
            ]
        );
        assert!(
            find("bob", &all, "regtest").is_empty(),
            "addr is alice's own"
        );
        let text = WhisperFilter {
            kind: Some("text"),
            owner: None,
        };
        assert_eq!(find("alice", &text, "alice").len(), 1);
        // Never values, nor the characters a peek shows of them.
        for value in ["recovery", "cashuB", "pGF0gaJh", "NzYXQ=", "bcrt1q", "t080"] {
            assert!(find("alice", &all, value).is_empty(), "{value} matched");
        }
    }

    #[test]
    fn searches_read_a_bounded_number_and_say_where_to_go_on() {
        let (_root, store) = vault();
        let all = WhisperFilter::default();
        let one = Budget {
            records: 1,
            bytes: usize::MAX,
        };
        let mut cursors = Vec::new();
        let mut after = String::new();
        loop {
            let found = search(&store, "alice", &all, &after, "nothing", one).unwrap();
            assert!(hits(&found).is_empty());
            let Some(next) = found["next_after"].as_str() else {
                break;
            };
            after = next.to_owned();
            cursors.push(after.clone());
        }
        assert_eq!(cursors, ["addr", "note"], "empty pages go on; tok is last");
        let small = Budget {
            records: 1000,
            bytes: 1,
        };
        let found = search(&store, "alice", &all, "", "a", small).unwrap();
        assert_eq!(
            (hits(&found).len(), found["next_after"].clone()),
            (1, json!("addr")),
            "the first value is always read, the byte budget stops the next"
        );
    }
}
