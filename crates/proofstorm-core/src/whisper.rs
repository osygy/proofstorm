//! Whispers: named private values. An agent saves part of one command's output
//! under a name, then writes `{{name}}` to use it in a later command, on any
//! component. The value never enters a request, receipt, journal or log; only its
//! shape (kind, size, hash) does. Values live in the controller's per-cell vault.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

/// Default cap on whispers per cell; the chart's `controller.whisperCount`.
pub const DEFAULT_CELL_WHISPERS: u64 = 1_000_000;
/// Default cap on whisper bytes per cell; the chart's `controller.whisperBytes`.
/// A quarter of the controller volume all cells share, so one cell can't fill it.
pub const DEFAULT_CELL_WHISPER_BYTES: u64 = 256 * 1024 * 1024;
/// Largest single whisper.
pub const MAX_WHISPER_BYTES: usize = 1024 * 1024;
/// Linux refuses one argument of 128 KiB or more (`MAX_ARG_STRLEN`, NUL included).
pub const MAX_ARGUMENT_BYTES: usize = 128 * 1024 - 1;
/// Saves, and distinct names used, per command.
pub const MAX_PER_COMMAND: usize = 32;
/// Literal `stdin` text before whispers are put in.
pub const MAX_STDIN_TEMPLATE_BYTES: usize = 64 * 1024;
/// Shorter values are not redacted from output: they are not distinctive (an
/// amount, `true`), and replacing every occurrence would garble the output.
pub const MIN_REDACTED_BYTES: usize = 8;
const MAX_NAME_BYTES: usize = 64;

// Where `whisper` takes a value from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WhisperFrom {
    // All of stdout, trimmed.
    Stdout,
    // `field` of the last JSON document in stdout.
    JsonField,
    // The one value in stdout that fits `pattern`.
    Match,
    // The one word in stdout that starts with `prefix`.
    Prefix,
    // Stdout line number `line` (from 1), trimmed.
    Line,
    // The file at `path` that the command wrote, byte for byte.
    File,
}

// Value shapes `match` recognizes.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum WhisperPattern {
    // A `cashuA` or `cashuB` token.
    CashuToken,
    // A BOLT11 invoice (`lnbc`, `lntb`, `lntbs`, `lnsb`, `lnbcrt`).
    Bolt11,
    // A BOLT12 offer, invoice request or invoice (`lno1`, `lnr1`, `lni1`).
    Bolt12,
    // A Bitcoin address: bech32 (`bc1`, `tb1`, `bcrt1`) or base58.
    BitcoinAddress,
    // A compressed secp256k1 public key: 66 hex characters starting 02 or 03.
    Pubkey,
    // 32 bytes as 64 hex characters (a hash, preimage or secret).
    Hex32,
}

impl WhisperPattern {
    const ALL: [Self; 6] = [
        Self::CashuToken,
        Self::Bolt11,
        Self::Bolt12,
        Self::BitcoinAddress,
        Self::Pubkey,
        Self::Hex32,
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::CashuToken => "cashu_token",
            Self::Bolt11 => "bolt11",
            Self::Bolt12 => "bolt12",
            Self::BitcoinAddress => "bitcoin_address",
            Self::Pubkey => "pubkey",
            Self::Hex32 => "hex32",
        }
    }

    #[must_use]
    pub fn fits(self, word: &str) -> bool {
        match self {
            Self::CashuToken => cashu_token(word),
            Self::Bolt11 => bolt11(word),
            Self::Bolt12 => bolt12(word),
            Self::BitcoinAddress => bitcoin_address(word),
            Self::Pubkey => {
                word.len() == 66 && (word.starts_with("02") || word.starts_with("03")) && hex(word)
            }
            Self::Hex32 => word.len() == 64 && hex(word),
        }
    }
}

// Keep part of a finished command's output as a whisper: saved only when the
// command exits 0 and the source yields exactly one non-empty value. `from` names
// the one companion field it takes: `json_field` takes `field` (dots nest),
// `match` takes `pattern`, `prefix` takes `prefix`, `line` takes `line` (from 1),
// `file` takes `path` (absolute). `share` lets every agent on the cell use it;
// `share_with` lets the named agents use it. Neither keeps it to its owner.
// Agent-facing documentation lives on the MCP `whisper` field, once.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WhisperSave {
    pub from: WhisperFrom,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pattern: Option<WhisperPattern>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub share: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = 64))]
    pub share_with: Vec<String>,
}

/// Most agents one whisper can be shared with by name.
pub const MAX_SHARE_WITH: usize = 64;

/// Whether `name` can name an agent in `share_with`: the characters the whisper
/// vault accepts for an owner.
#[must_use]
pub fn agent_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
}

impl WhisperSave {
    /// Whether anyone besides its owner may use it.
    #[must_use]
    pub fn shared(&self) -> bool {
        self.share || !self.share_with.is_empty()
    }

    /// # Errors
    /// Names the missing or extra field for this `from`, or what is wrong with
    /// its audience.
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.share && !self.share_with.is_empty() {
            return Err(
                "whisper takes share (every agent on the cell) or share_with (named agents), not both",
            );
        }
        if self.share_with.len() > MAX_SHARE_WITH {
            return Err("whisper share_with names at most 64 agents");
        }
        if !self.share_with.iter().all(|name| agent_name(name)) {
            return Err(
                "whisper share_with names agents: 1..=128 letters, digits, dots, dashes or underscores",
            );
        }
        let given = [
            ("field", self.field.is_some()),
            ("pattern", self.pattern.is_some()),
            ("prefix", self.prefix.is_some()),
            ("line", self.line.is_some()),
            ("path", self.path.is_some()),
        ];
        let wanted = match self.from {
            WhisperFrom::Stdout => None,
            WhisperFrom::JsonField => Some("field"),
            WhisperFrom::Match => Some("pattern"),
            WhisperFrom::Prefix => Some("prefix"),
            WhisperFrom::Line => Some("line"),
            WhisperFrom::File => Some("path"),
        };
        if given
            .iter()
            .any(|(name, present)| *present != (Some(*name) == wanted))
        {
            return Err(
                "whisper needs exactly the field its from names: json_field takes field, match takes pattern, prefix takes prefix, line takes line, file takes path, stdout takes none",
            );
        }
        if let Some(field) = &self.field
            && (field.is_empty() || field.len() > 256 || field.split('.').any(str::is_empty))
        {
            return Err("whisper field must be a key, with dots for nesting");
        }
        if let Some(prefix) = &self.prefix
            && (prefix.is_empty() || prefix.len() > 64 || prefix.chars().any(|c| !word_char(c)))
        {
            return Err("whisper prefix must be 1..=64 characters with no spaces or quotes");
        }
        if self.line == Some(0) {
            return Err("whisper line counts from 1");
        }
        if let Some(path) = &self.path
            && (!path.starts_with('/') || path.len() > 4096 || path.contains('\0'))
        {
            return Err("whisper path must be absolute");
        }
        Ok(())
    }
}

/// A resolved whisper the controller hands the supervisor with the start request.
/// The bytes follow the request on the same stream, in this order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WhisperInput {
    pub name: String,
    pub bytes: u32,
    pub sha256: String,
}

/// What a receipt says about a saved whisper: never its content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WhisperShape {
    pub kind: String,
    pub bytes: u32,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub share: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub share_with: Vec<String>,
}

impl WhisperShape {
    /// The shape of `bytes` saved as `save` asked: shared with the cell, with
    /// named agents, or with no one.
    #[must_use]
    pub fn of(bytes: &[u8], save: &WhisperSave) -> Self {
        Self {
            share: save.share,
            share_with: save.share_with.clone(),
            ..Self::private(bytes)
        }
    }

    /// The shape of `bytes` kept for its owner alone.
    #[must_use]
    pub fn private(bytes: &[u8]) -> Self {
        Self {
            kind: kind(bytes).into(),
            bytes: u32::try_from(bytes.len()).unwrap_or(u32::MAX),
            sha256: format!("{:x}", Sha256::digest(bytes)),
            share: false,
            share_with: Vec::new(),
        }
    }
}

/// Why a whisper was not saved. `matches` counts distinct candidates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct WhisperMiss {
    pub code: &'static str,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matches: Option<usize>,
    /// What to do instead, when the code alone doesn't say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<&'static str>,
}

impl WhisperMiss {
    #[must_use]
    pub const fn code(code: &'static str) -> Self {
        Self {
            code,
            matches: None,
            hint: None,
        }
    }

    /// Stdout was cut off before the value could be taken from it.
    #[must_use]
    pub const fn output_incomplete() -> Self {
        Self {
            code: "whisper_output_incomplete",
            matches: None,
            hint: Some(
                "stdout passed 1 MiB; write the value to a file and save it with from: file",
            ),
        }
    }
}

#[must_use]
pub fn valid_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_alphanumeric())
        && name.len() <= MAX_NAME_BYTES
        && bytes.all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
}

/// Each `{{name}}` in `text`, as (start, end, Some(name)), and each `\{{`, as
/// (start, end, None). `\{{` always means a literal `{{`, so a command can
/// carry template text such as `\{{customer}}` that names no whisper (PS-63).
/// Text that is not a valid name, such as `{{.Field}}` or `{{ json . }}`, is
/// left alone and needs no escape.
fn spans(text: &str) -> Vec<(usize, usize, Option<&str>)> {
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(open) = text[from..].find("{{").map(|i| from + i) {
        if open > from && text.as_bytes()[open - 1] == b'\\' {
            found.push((open - 1, open + 2, None));
            from = open + 2;
            continue;
        }
        let Some(close) = text[open + 2..].find("}}").map(|i| open + 2 + i) else {
            break;
        };
        let name = &text[open + 2..close];
        if valid_name(name) {
            found.push((open, close + 2, Some(name)));
            from = close + 2;
        } else {
            from = open + 1;
        }
    }
    found
}

/// Names used as `{{name}}` in `text`. An escaped `\{{name}}` is not one.
#[must_use]
pub fn placeholders(text: &str) -> BTreeSet<String> {
    spans(text)
        .into_iter()
        .filter_map(|(_, _, name)| name.map(str::to_owned))
        .collect()
}

/// Whether `text` holds a `\{{` escape, which `fill` turns into `{{`.
#[must_use]
pub fn has_escape(text: &str) -> bool {
    spans(text).iter().any(|(_, _, name)| name.is_none())
}

/// Every name a command uses, across argv, script and stdin. Proofstorm's own
/// workspace requests carry an encoded task or file in their argv, which is data:
/// a template or a task's control calls may contain `{{name}}` text that must
/// reach the workspace byte for byte, so they use no whispers.
#[must_use]
pub fn used_names(argv: &[String], script: &str, stdin: Option<&str>) -> BTreeSet<String> {
    if internal_workspace_request(argv) {
        return BTreeSet::new();
    }
    argv.iter()
        .map(String::as_str)
        .chain([script])
        .chain(stdin)
        .flat_map(placeholders)
        .collect()
}

/// A request Proofstorm sends to a workspace runner, not an agent's command.
#[must_use]
pub fn internal_workspace_request(argv: &[String]) -> bool {
    argv.first().map(String::as_str) == Some(crate::workspace::WORKSPACE_RUNNER)
        && argv.get(1).map(String::as_str) == Some("workspace")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placement {
    /// Inside an argument: put in as-is. No shell, so no quoting.
    Argument,
    /// Inside a shell script: put in as one single-quoted shell word.
    Script,
    /// Inside stdin: put in as-is.
    Stdin,
}

/// Put whispers into `text`.
///
/// # Errors
/// A name with no value, a value that is not text, or contains NUL outside stdin.
pub fn fill(
    text: &str,
    values: &BTreeMap<String, Vec<u8>>,
    placement: Placement,
) -> Result<Vec<u8>, &'static str> {
    let mut out = Vec::with_capacity(text.len());
    let mut from = 0;
    for (start, end, name) in spans(text) {
        out.extend_from_slice(&text.as_bytes()[from..start]);
        let Some(name) = name else {
            out.extend_from_slice(b"{{");
            from = end;
            continue;
        };
        let value = values.get(name).ok_or("whisper_not_found")?;
        match placement {
            Placement::Stdin => out.extend_from_slice(value),
            Placement::Argument | Placement::Script => {
                let value = std::str::from_utf8(value).map_err(|_| "whisper_not_text")?;
                if value.contains('\0') {
                    return Err("whisper_not_text");
                }
                if placement == Placement::Script {
                    out.push(b'\'');
                    out.extend_from_slice(value.replace('\'', "'\\''").as_bytes());
                    out.push(b'\'');
                } else {
                    out.extend_from_slice(value.as_bytes());
                }
            }
        }
        from = end;
    }
    out.extend_from_slice(&text.as_bytes()[from..]);
    Ok(out)
}

/// Replace every whisper value in public output with its `{{name}}`. Longer
/// values go first, so one value inside another cannot leave a fragment.
#[must_use]
pub fn redact(text: &str, values: &[(String, Vec<u8>)]) -> String {
    let mut ordered: Vec<_> = values
        .iter()
        .filter_map(|(name, value)| Some((name, std::str::from_utf8(value).ok()?)))
        .filter(|(_, value)| value.len() >= MIN_REDACTED_BYTES)
        .collect();
    ordered.sort_by_key(|(_, value)| std::cmp::Reverse(value.len()));
    let mut text = text.to_owned();
    for (name, value) in ordered {
        if text.contains(value) {
            text = text.replace(value, &format!("{{{{{name}}}}}"));
        }
    }
    text
}

/// Take a whisper from stdout. `File` is read by the caller.
///
/// # Errors
/// A fixed code, with the candidate count when more than one value fits.
pub fn extract(save: &WhisperSave, stdout: &[u8]) -> Result<Vec<u8>, WhisperMiss> {
    let text = || std::str::from_utf8(stdout).map_err(|_| WhisperMiss::code("whisper_not_text"));
    let value = match save.from {
        WhisperFrom::Stdout => text()?.trim().as_bytes().to_vec(),
        WhisperFrom::Line => {
            let line = save.line.unwrap_or(0) as usize;
            text()?
                .lines()
                .nth(line.saturating_sub(1))
                .ok_or(WhisperMiss::code("whisper_line_missing"))?
                .trim()
                .as_bytes()
                .to_vec()
        }
        WhisperFrom::JsonField => json_field(stdout, save.field.as_deref().unwrap_or(""))?,
        WhisperFrom::Match => {
            let pattern = save.pattern.ok_or(WhisperMiss::code("whisper_invalid"))?;
            one(words(text()?).filter(|word| pattern.fits(word)))?
        }
        WhisperFrom::Prefix => {
            let prefix = save.prefix.as_deref().unwrap_or("");
            one(words(text()?).filter(|word| word.starts_with(prefix) && *word != prefix))?
        }
        WhisperFrom::File => return Err(WhisperMiss::code("whisper_invalid")),
    };
    bounded(value)
}

/// Check a value's size, for `file` and every other source.
///
/// # Errors
/// `whisper_empty` or `whisper_too_large`.
pub fn bounded(value: Vec<u8>) -> Result<Vec<u8>, WhisperMiss> {
    if value.is_empty() {
        return Err(WhisperMiss::code("whisper_empty"));
    }
    if value.len() > MAX_WHISPER_BYTES {
        return Err(WhisperMiss::code("whisper_too_large"));
    }
    Ok(value)
}

fn one<'a>(candidates: impl Iterator<Item = &'a str>) -> Result<Vec<u8>, WhisperMiss> {
    let distinct: BTreeSet<&str> = candidates.collect();
    match distinct.len() {
        1 => Ok(distinct
            .into_iter()
            .next()
            .unwrap_or_default()
            .as_bytes()
            .to_vec()),
        0 => Err(WhisperMiss::code("whisper_not_found")),
        count => Err(WhisperMiss {
            code: "whisper_ambiguous",
            matches: Some(count),
            hint: None,
        }),
    }
}

/// The last document of the first suffix of stdout that is a clean JSON stream,
/// trying each line that opens an object or array. CLIs often log before JSON.
fn last_json(stdout: &[u8]) -> Option<serde_json::Value> {
    let starts = std::iter::once(0).chain(
        stdout
            .iter()
            .enumerate()
            .filter(|(_, b)| **b == b'\n')
            .map(|(i, _)| i + 1),
    );
    starts
        .filter(|start| {
            stdout[*start..]
                .iter()
                .find(|b| !b.is_ascii_whitespace())
                .is_some_and(|b| matches!(b, b'{' | b'['))
        })
        .find_map(|start| {
            let mut last = None;
            for item in serde_json::Deserializer::from_slice(&stdout[start..])
                .into_iter::<serde_json::Value>()
            {
                last = Some(item.ok()?);
            }
            last
        })
}

fn json_field(stdout: &[u8], field: &str) -> Result<Vec<u8>, WhisperMiss> {
    let mut value = &last_json(stdout).ok_or(WhisperMiss::code("whisper_json_invalid"))?;
    for key in field.split('.') {
        value = match value {
            serde_json::Value::Array(items) => key.parse::<usize>().ok().and_then(|i| items.get(i)),
            _ => value.get(key),
        }
        .ok_or(WhisperMiss::code("whisper_field_missing"))?;
    }
    match value {
        serde_json::Value::String(text) => Ok(text.as_bytes().to_vec()),
        serde_json::Value::Number(number) => Ok(number.to_string().into_bytes()),
        _ => Err(WhisperMiss::code("whisper_field_not_text")),
    }
}

/// Characters that can be part of a word: everything but spaces, quotes and
/// brackets, so `"token":"cashuB…"` and `Invoice: lnbc…` both yield the value.
fn word_char(c: char) -> bool {
    !c.is_whitespace() && !"\"'`<>()[]{},;".contains(c)
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !word_char(c))
        .map(|word| word.trim_end_matches(['.', ':', '!', '?']))
        .filter(|word| !word.is_empty())
}

/// The kind a receipt reports for a value.
#[must_use]
pub fn kind(bytes: &[u8]) -> &'static str {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return "binary";
    };
    WhisperPattern::ALL
        .into_iter()
        .find(|pattern| pattern.fits(text))
        .map_or("text", WhisperPattern::name)
}

/// Facts about a value for `whisper_peek`, with no secret part: amounts,
/// networks, expiry. Cashu tokens are decoded by the controller.
#[must_use]
pub fn describe(bytes: &[u8]) -> serde_json::Value {
    let text = std::str::from_utf8(bytes).unwrap_or_default();
    let mut facts = serde_json::json!({
        "kind": kind(bytes),
        "bytes": bytes.len(),
        "sha256": format!("{:x}", Sha256::digest(bytes)),
    });
    if text.chars().count() > 24 {
        let head: String = text.chars().take(6).collect();
        let tail: String = text
            .chars()
            .rev()
            .take(6)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        facts["starts_with"] = head.into();
        facts["ends_with"] = tail.into();
    }
    #[cfg(feature = "invoice-validation")]
    if WhisperPattern::Bolt11.fits(text)
        && let Ok(invoice) = text.parse::<lightning_invoice::Bolt11Invoice>()
    {
        facts["invoice"] = serde_json::json!({
            "network": invoice.currency().to_string(),
            "amount_msat": invoice.amount_milli_satoshis(),
            "payment_hash": invoice.payment_hash().to_string(),
            "description": match invoice.description() {
                lightning_invoice::Bolt11InvoiceDescriptionRef::Direct(text) => text.to_string(),
                lightning_invoice::Bolt11InvoiceDescriptionRef::Hash(_) => "(hashed)".to_owned(),
            },
            "created_at_unix": invoice.duration_since_epoch().as_secs(),
            "expiry_seconds": invoice.expiry_time().as_secs(),
            "signature_valid": invoice.check_signature().is_ok(),
        });
    }
    if WhisperPattern::BitcoinAddress.fits(text) {
        facts["address"] = address_facts(text);
    }
    facts
}

fn address_facts(text: &str) -> serde_json::Value {
    let lower = text.to_ascii_lowercase();
    let (network, kind) = if let Some((hrp, data)) = bech32_parts(text) {
        let network = match hrp.as_str() {
            "bc" => "mainnet",
            "tb" => "testnet or signet",
            _ => "regtest",
        };
        let kind = match data.as_bytes().first() {
            Some(b'q' | b'Q') if lower.len() == hrp.len() + 1 + 39 => "p2wpkh",
            Some(b'q' | b'Q') => "p2wsh",
            Some(b'p' | b'P') => "p2tr",
            _ => "witness",
        };
        (network, kind)
    } else {
        match text.as_bytes()[0] {
            b'1' => ("mainnet", "p2pkh"),
            b'3' => ("mainnet", "p2sh"),
            b'2' => ("testnet or regtest", "p2sh"),
            _ => ("testnet or regtest", "p2pkh"),
        }
    };
    serde_json::json!({"network": network, "type": kind})
}

const BECH32: &str = "qpzry9x8gf2tvdw0s3jn54khce6mua7l";
const BASE58: &str = "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";

fn hex(word: &str) -> bool {
    word.bytes().all(|b| b.is_ascii_hexdigit())
}

fn cashu_token(word: &str) -> bool {
    (word.starts_with("cashuA") || word.starts_with("cashuB"))
        && word.len() > 16
        && word[6..]
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_=+/".contains(&b))
}

/// Human-readable part and data of an all-lowercase or all-uppercase bech32 string.
fn bech32_parts(word: &str) -> Option<(String, &str)> {
    if word.chars().any(|c| c.is_ascii_lowercase()) && word.chars().any(|c| c.is_ascii_uppercase())
    {
        return None;
    }
    let separator = word.rfind('1')?;
    let data = &word[separator + 1..];
    let lower = data.to_ascii_lowercase();
    (!data.is_empty() && lower.chars().all(|c| BECH32.contains(c)))
        .then(|| (word[..separator].to_ascii_lowercase(), data))
}

fn bolt11(word: &str) -> bool {
    let Some((hrp, data)) = bech32_parts(word) else {
        return false;
    };
    let network = ["lnbcrt", "lntbs", "lnbc", "lntb", "lnsb"]
        .into_iter()
        .find(|network| hrp.starts_with(network));
    network.is_some_and(|network| {
        let amount = &hrp[network.len()..];
        let digits = amount.trim_end_matches(['m', 'u', 'n', 'p']);
        digits.bytes().all(|b| b.is_ascii_digit()) && amount.len() <= digits.len() + 1
    }) && data.len() >= 100
}

fn bolt12(word: &str) -> bool {
    bech32_parts(word).is_some_and(|(hrp, data)| {
        ["lno", "lnr", "lni"].contains(&hrp.as_str()) && data.len() >= 20
    })
}

fn bitcoin_address(word: &str) -> bool {
    if let Some((hrp, data)) = bech32_parts(word)
        && ["bc", "tb", "bcrt"].contains(&hrp.as_str())
    {
        return (14..=90).contains(&word.len()) && data.len() >= 8;
    }
    (26..=35).contains(&word.len())
        && word.starts_with(['1', '3', 'm', 'n', '2'])
        && word.chars().all(|c| BASE58.contains(c))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "cashuBo2FteBtodHRwOi8vbWludDozMzM4YXVjc2F0YXSBomFp";
    const INVOICE: &str = "lnbcrt10u1p5xyz0qpp5qqqsyqcyq5rqwzqfqqqsyqcyq5rqwzqfqqqsyqcyq5rqwzqfqypqdqqcqzzsxqyz5vqsp5zyg3zyg3zyg3zyg3zyg3zyg3zyg3zyg3zyg3zyg3zyg3zyg3zygs9qxpqysgq";
    const ADDRESS: &str = "bcrt1qw508d6qejxtdg4y5r3zarvary0c5xw7kygt080";

    fn save(from: WhisperFrom) -> WhisperSave {
        WhisperSave {
            from,
            field: None,
            pattern: None,
            prefix: None,
            line: None,
            path: None,
            share: false,
            share_with: Vec::new(),
        }
    }

    #[test]
    fn an_audience_is_the_cell_or_named_agents_never_both() {
        let mut both = save(WhisperFrom::Stdout);
        both.share = true;
        assert!(both.validate().is_ok() && both.shared());
        both.share_with = vec!["bob".into()];
        assert!(both.validate().is_err(), "share and share_with together");
        both.share = false;
        assert!(both.validate().is_ok() && both.shared());
        both.share_with = vec!["bob carol".into()];
        assert!(both.validate().is_err(), "one name per entry");
        both.share_with = (0..=MAX_SHARE_WITH).map(|i| format!("agent-{i}")).collect();
        assert!(both.validate().is_err(), "too many agents");
        assert!(!save(WhisperFrom::Stdout).shared());
        let named: WhisperSave =
            serde_json::from_value(serde_json::json!({"from": "stdout", "share_with": ["bob"]}))
                .unwrap();
        let shape = WhisperShape::of(b"value", &named);
        assert_eq!(
            (shape.share, shape.share_with),
            (false, vec!["bob".to_owned()])
        );
    }

    #[test]
    fn each_source_takes_exactly_its_own_field() {
        assert!(save(WhisperFrom::Stdout).validate().is_ok());
        assert!(save(WhisperFrom::JsonField).validate().is_err());
        let mut field = save(WhisperFrom::JsonField);
        field.field = Some("payment_request".into());
        assert!(field.validate().is_ok());
        field.pattern = Some(WhisperPattern::Bolt11);
        assert!(field.validate().is_err(), "an extra field is refused");
        let mut line = save(WhisperFrom::Line);
        line.line = Some(0);
        assert!(line.validate().is_err());
        let mut path = save(WhisperFrom::File);
        path.path = Some("relative".into());
        assert!(path.validate().is_err());
    }

    #[test]
    fn an_escaped_brace_is_literal_everywhere_and_never_a_reference() {
        let values = BTreeMap::from([("inv".to_owned(), b"lnbcrt1".to_vec())]);
        // A template that names no whisper is no longer refused (PS-63).
        assert!(placeholders("Hello \\{{customer}}").is_empty());
        assert!(used_names(&["Hello \\{{customer}}".into()], "", None).is_empty());
        for placement in [Placement::Argument, Placement::Stdin] {
            assert_eq!(
                fill("Hello \\{{customer}}", &values, placement).unwrap(),
                b"Hello {{customer}}"
            );
        }
        // Mixed with a real reference; the escape wins only where it is written.
        assert_eq!(
            fill("pay {{inv}} \\{{inv}}", &values, Placement::Argument).unwrap(),
            b"pay lnbcrt1 {{inv}}"
        );
        assert_eq!(
            fill("echo \\{{inv}} {{inv}}", &values, Placement::Script).unwrap(),
            b"echo {{inv}} 'lnbcrt1'"
        );
        // Template syntax that was never a name loses its backslash too.
        assert_eq!(
            fill("--format \\{{.Names}}", &values, Placement::Argument).unwrap(),
            b"--format {{.Names}}"
        );
        assert!(has_escape("a \\{{b}}") && !has_escape("a {{b}} {{.c}}"));
    }

    #[test]
    fn names_avoid_template_syntax() {
        assert!(valid_name("invoice-1"));
        assert!(valid_name("seat7.tok_2"));
        for bad in ["", ".Field", "-x", "a b", "json .", &"x".repeat(65)] {
            assert!(!valid_name(bad), "{bad:?}");
        }
        assert_eq!(
            placeholders("pay {{inv}} {{.Field}} {{ json . }} {{inv}} {{tok}}"),
            BTreeSet::from(["inv".to_owned(), "tok".to_owned()])
        );
        assert_eq!(
            used_names(&["a{{x}}".into()], "{{y}}", Some("{{z}}")).len(),
            3
        );
        let workspace_request = [
            crate::workspace::WORKSPACE_RUNNER.to_owned(),
            "workspace".to_owned(),
            "request".to_owned(),
            r#"{"file":{"content":"Hello {{customer}}"}}"#.to_owned(),
        ];
        assert!(used_names(&workspace_request, "", None).is_empty());
    }

    #[test]
    fn values_go_in_raw_quoted_or_as_bytes() {
        let values = BTreeMap::from([
            ("tok".to_owned(), b"it's".to_vec()),
            ("bin".to_owned(), vec![0, 159]),
        ]);
        assert_eq!(
            fill("--token={{tok}}", &values, Placement::Argument).unwrap(),
            b"--token=it's"
        );
        assert_eq!(
            fill("echo {{tok}}; {{.Field}}", &values, Placement::Script).unwrap(),
            b"echo 'it'\\''s'; {{.Field}}"
        );
        assert_eq!(
            fill("{{bin}}", &values, Placement::Stdin).unwrap(),
            [0, 159]
        );
        assert_eq!(
            fill("{{bin}}", &values, Placement::Argument),
            Err("whisper_not_text")
        );
        assert_eq!(
            fill("{{missing}}", &values, Placement::Argument),
            Err("whisper_not_found")
        );
    }

    #[test]
    fn redaction_replaces_long_values_and_keeps_short_ones() {
        let values = vec![
            ("tok".to_owned(), TOKEN.as_bytes().to_vec()),
            ("amount".to_owned(), b"700".to_vec()),
        ];
        assert_eq!(
            redact(&format!("sent 700: {TOKEN}\n{TOKEN}"), &values),
            "sent 700: {{tok}}\n{{tok}}"
        );
        let nested = vec![
            ("short".to_owned(), b"abcdefgh".to_vec()),
            ("long".to_owned(), b"xxabcdefghyy".to_vec()),
        ];
        assert_eq!(
            redact("xxabcdefghyy abcdefgh", &nested),
            "{{long}} {{short}}"
        );
    }

    #[test]
    fn sources_find_one_value_or_say_why() {
        let out = format!("Recovered saga\nToken: {TOKEN}\n{{\"token\":\"{TOKEN}\"}}\n");
        let mut matched = save(WhisperFrom::Match);
        matched.pattern = Some(WhisperPattern::CashuToken);
        assert_eq!(extract(&matched, out.as_bytes()).unwrap(), TOKEN.as_bytes());
        let two = format!("{TOKEN}\n{TOKEN}x");
        assert_eq!(
            extract(&matched, two.as_bytes()),
            Err(WhisperMiss {
                code: "whisper_ambiguous",
                matches: Some(2),
                hint: None,
            })
        );
        assert_eq!(
            extract(&matched, b"none here").unwrap_err().code,
            "whisper_not_found"
        );
        let mut field = save(WhisperFrom::JsonField);
        field.field = Some("invoice.payment_request".into());
        let json = format!("log line\n{{\"invoice\":{{\"payment_request\":\"{INVOICE}\"}}}}");
        assert_eq!(
            extract(&field, json.as_bytes()).unwrap(),
            INVOICE.as_bytes()
        );
        let mut line = save(WhisperFrom::Line);
        line.line = Some(2);
        assert_eq!(extract(&line, b"one\n  two  \n").unwrap(), b"two");
        let mut prefix = save(WhisperFrom::Prefix);
        prefix.prefix = Some("bcrt1".into());
        let text = format!("Your address is {ADDRESS}.");
        assert_eq!(
            extract(&prefix, text.as_bytes()).unwrap(),
            ADDRESS.as_bytes()
        );
        assert_eq!(
            extract(&save(WhisperFrom::Stdout), b"  \n")
                .unwrap_err()
                .code,
            "whisper_empty"
        );
    }

    #[test]
    fn kinds_are_recognized() {
        assert_eq!(kind(TOKEN.as_bytes()), "cashu_token");
        assert_eq!(kind(INVOICE.as_bytes()), "bolt11");
        assert_eq!(kind(INVOICE.to_uppercase().as_bytes()), "bolt11");
        assert_eq!(kind(ADDRESS.as_bytes()), "bitcoin_address");
        assert_eq!(
            kind(b"mipcBbFg9gMiCh81Kj8tqqdgoZub1ZJRfn"),
            "bitcoin_address"
        );
        assert_eq!(kind(format!("02{}", "a".repeat(64)).as_bytes()), "pubkey");
        assert_eq!(kind("f".repeat(64).as_bytes()), "hex32");
        assert_eq!(
            kind(b"lno1qgsqvgnwgcg35z6ee2h3yczraddm72xrfua9uve2rlrm9deu7xyfzrc"),
            "bolt12"
        );
        assert_eq!(kind(b"hello"), "text");
        assert_eq!(kind(&[0xff]), "binary");
        assert!(!WhisperPattern::Bolt11.fits("lnbcfoo1qqq"));
    }
}
