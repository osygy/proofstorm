//! Whispers on a live cell: a large value kept across a controller restart,
//! refusals before anything runs, and real Lightning and Cashu moves where no
//! value is ever retyped or returned; searches find decoded facts, never values.
//! Every saved gate file is checked for leaks.
use super::cocod_wallet::{balance, coco, native, operation, private, restart, start_session};
use crate::{GateContext, McpClient, cell};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::path::Path;

const INSTANCE: &str = "cocod-wallet-instance";
const CANARY: &str = "whisper-custody-canary-";
const REPEATS: usize = 24_000;

fn save(directory: &Path, id: &str, value: &Value) -> Result<()> {
    std::fs::write(
        directory.join(format!("{id}.json")),
        serde_json::to_vec_pretty(value)?,
    )?;
    Ok(())
}

/// Call a whisper tool, which answers in one call, and keep its result.
fn tool(
    client: &mut McpClient,
    directory: &Path,
    id: &str,
    name: &str,
    mut args: Value,
) -> Result<Value> {
    args["name"] = json!(INSTANCE);
    let value = client.call(name, args)?;
    save(directory, id, &value)?;
    Ok(value)
}

/// Run a command that saves whispers; each named one must be stored and the
/// pod's copies retired.
fn whisper(
    client: &mut McpClient,
    directory: &Path,
    id: &str,
    wallet: &str,
    args: Value,
    names: &[&str],
) -> Result<Value> {
    let receipt = private(client, directory, id, wallet, args, 0)?;
    let section = &receipt["whispers"];
    if section["stored"] != true || receipt["private_files_retired"] != true {
        bail!("{id}: whispers not stored and retired: {receipt}");
    }
    for name in names {
        if section["saved"][name].is_null() {
            bail!("{id} did not save {name}: {section}");
        }
    }
    Ok(receipt)
}

fn peek(client: &mut McpClient, directory: &Path, name: &str) -> Result<Value> {
    let facts = tool(
        client,
        directory,
        &format!("peek-{name}"),
        "whisper_peek",
        json!({"whisper":name}),
    )?;
    if facts.get("value").is_some() {
        bail!("a peek without raw returned the value");
    }
    Ok(facts)
}

fn listed<'a>(list: &'a Value, name: &str) -> Result<&'a Value> {
    list["whispers"]
        .as_array()
        .and_then(|items| items.iter().find(|item| item["name"] == name))
        .ok_or_else(|| anyhow::anyhow!("whisper {name} not listed: {list}"))
}

/// `whisper_list`'s query finds the facts a peek decodes, through the cell
/// action's schema and the controller, and never a value or its peeked ends.
fn searches(client: &mut McpClient, directory: &Path) -> Result<()> {
    let tokens = tool(
        client,
        directory,
        "search-mint",
        "whisper_list",
        json!({"kind":"cashu_token","query":"MINT:3338"}),
    )?;
    for name in ["out", "back"] {
        let item = listed(&tokens, name)?;
        if !item["matched"]["token.mint"]
            .as_str()
            .is_some_and(|mint| mint.contains("mint:3338"))
        {
            bail!("search did not find {name}'s mint: {item}");
        }
    }
    if listed(&tokens, "inv").is_ok() {
        bail!("the kind filter kept an invoice: {tokens}");
    }
    let invoices = tool(
        client,
        directory,
        "search-invoice",
        "whisper_list",
        json!({"kind":"bolt11","query":"5000000"}),
    )?;
    let inv = listed(&invoices, "inv")?;
    if inv["matched"]["invoice.amount_msat"] != 5_000_000 {
        bail!("search did not find the invoice amount: {inv}");
    }
    for (id, query) in [
        ("search-value", "custody-canary"),
        ("search-ends", "cashuB"),
    ] {
        let found = tool(
            client,
            directory,
            id,
            "whisper_list",
            json!({"query": query}),
        )?;
        if found["whispers"]
            .as_array()
            .is_none_or(|items| !items.is_empty())
        {
            bail!("a search for {query:?} reached a whisper value: {found}");
        }
    }
    Ok(())
}

fn restart_controller(context: &GateContext, directory: &Path) -> Result<()> {
    let pods = |context: &GateContext| {
        context.kubectl.get_json(&[
            "get",
            "pods",
            "-n",
            "proofstorm-system",
            "-l",
            "app.kubernetes.io/name=proofstormd",
        ])
    };
    let before = pods(context)?;
    context.kubectl.run(&[
        "rollout",
        "restart",
        "deployment/proofstormd",
        "-n",
        "proofstorm-system",
    ])?;
    context.kubectl.run(&[
        "rollout",
        "status",
        "deployment/proofstormd",
        "-n",
        "proofstorm-system",
        "--timeout=120s",
    ])?;
    let after = pods(context)?;
    if before["items"][0]["metadata"]["uid"] == after["items"][0]["metadata"]["uid"] {
        bail!("controller was not replaced");
    }
    save(
        directory,
        "controller-restart",
        &json!({"before":before["items"][0]["metadata"]["uid"],"after":after["items"][0]["metadata"]["uid"]}),
    )
}

/// A refusal that must come before the command runs: failed, with the code and
/// no native exit.
fn refused_before_running(
    client: &mut McpClient,
    directory: &Path,
    id: &str,
    args: Value,
    code: &str,
) -> Result<()> {
    if operation(client, directory, "cell_exec", id, args).is_ok() {
        bail!("{id} was admitted");
    }
    let refused: Value =
        serde_json::from_slice(&std::fs::read(directory.join(format!("{id}.json")))?)?;
    let text = refused.to_string();
    if refused["phase"] != "failed"
        || !text.contains(code)
        || refused["artifact"]["content"].get("exit_code").is_some()
    {
        bail!("{id} did not refuse with {code} before running: {refused}");
    }
    Ok(())
}

fn cdk_balance(client: &mut McpClient, directory: &Path, id: &str, expected: u64) -> Result<()> {
    let receipt = crate::native::json_content(&operation(
        client,
        directory,
        "cell_exec",
        id,
        crate::native::wallet_request("cdk-cli-wallet", "wallet-b", "mint")?,
    )?)?;
    if receipt["balance_sat"] != expected
        || receipt["reserved_sat"] != 0
        || receipt["pending_sat"] != 0
        || receipt["pending_spent_sat"] != 0
    {
        bail!("unexpected native CDK balance categories: {receipt}");
    }
    Ok(())
}

#[allow(
    clippy::too_many_lines,
    reason = "one live cell carries custody, refusals and native moves in order"
)]
pub fn exercise(
    context: &GateContext,
    client: &mut McpClient,
    directory: &Path,
    namespace: &str,
) -> Result<()> {
    // A 552,000-byte value saved from stdout, never echoed anywhere.
    let produced = whisper(
        client,
        directory,
        "big-save",
        "wallet-b",
        json!({"argv":["sh","-c",format!("i=0; while [ \"$i\" -lt {REPEATS} ]; do printf '{CANARY}'; i=$((i+1)); done")],
               "whisper":{"big":{"from":"stdout"}}}),
        &["big"],
    )?;
    let shape = produced["whispers"]["saved"]["big"].clone();
    if shape["bytes"] != CANARY.len() * REPEATS || shape["kind"] != "text" {
        bail!("large whisper shape differs: {shape}");
    }
    // It survives a controller restart.
    restart_controller(context, directory)?;
    let list = tool(
        client,
        directory,
        "list-after-restart",
        "whisper_list",
        json!({}),
    )?;
    let big = listed(&list, "big")?;
    if big["sha256"] != shape["sha256"] || big["mine"] != true {
        bail!("whisper did not survive the controller restart: {big}");
    }
    // Used through stdin on another wallet; the pod checks the bytes by hash.
    let digest = shape["sha256"].as_str().unwrap_or_default().to_owned();
    private(
        client,
        directory,
        "big-use",
        "wallet-a",
        json!({"argv":["sh","-c",
            r#"set -eu; umask 077; data=$(mktemp); trap 'rm -f "$data"' EXIT; cat >"$data"; test "$(wc -c <"$data" | tr -d '[:space:]')" = "$2"; printf '%s  %s\n' "$1" "$data" | sha256sum -c - >/dev/null"#,
            "whisper-digest", digest, (CANARY.len() * REPEATS).to_string()],
            "stdin":"{{big}}"}),
        0,
    )?;
    // Refused before running: an unknown name, and a value too big for one argument.
    refused_before_running(
        client,
        directory,
        "unknown-refused",
        json!({"component":"wallet-a","argv":["sh","-c","exit 99","{{nope}}"],"timeout_seconds":10}),
        "whisper_not_found",
    )?;
    // An escape passes literal braces that name no whisper, in argv, in the
    // script text and on stdin (PS-63); it exits 0 only if all three arrive as
    // `{{nope}}` and nothing was refused.
    private(
        client,
        directory,
        "escape-literal",
        "wallet-a",
        json!({"argv":["sh","-c",
            r#"test "$1" = '\{{nope}}' && test "$(cat)" = '\{{nope}}'"#,
            "escape", "\\{{nope}}"],
            "stdin":"\\{{nope}}"}),
        0,
    )?;
    refused_before_running(
        client,
        directory,
        "argument-refused",
        json!({"component":"wallet-a","argv":["sh","-c","exit 99","{{big}}"],"timeout_seconds":10}),
        "whisper_argument_too_large",
    )?;
    // Peek shows shape without the value; a raw peek of this size is refused.
    let facts = peek(client, directory, "big")?;
    if facts["facts"]["bytes"] != CANARY.len() * REPEATS {
        bail!("peek facts differ: {facts}");
    }
    let too_large = client.call_error(
        "whisper_peek",
        json!({"name":INSTANCE,"whisper":"big","raw":true}),
    )?;
    if !too_large.to_string().contains("whisper_too_large_to_peek") {
        bail!("raw peek of a large value was not refused: {too_large}");
    }
    tool(
        client,
        directory,
        "delete-big",
        "whisper_delete",
        json!({"whisper":"big"}),
    )?;

    // Native protected cocod initialization and mint configuration, as in its
    // existing deterministic lifecycle gate.
    private(
        client,
        directory,
        "initialize-wallet-a",
        "wallet-a",
        json!({"script":coco("initialize http://mint:3338")}),
        0,
    )?;
    restart(
        context,
        client,
        directory,
        namespace,
        "wallet-a",
        "configured-wallet-a",
    )?;
    start_session(client, directory, "wallet-a", "start-wallet-a")?;
    crate::native::bootstrap(
        client,
        INSTANCE,
        "bootstrap",
        "chain",
        "mint-lnd",
        "payer-lnd",
        50_000_000,
        10_000_000,
        5_000_000,
    )?;
    // The mint's invoice reaches the payer as a whisper.
    whisper(
        client,
        directory,
        "funding-invoice",
        "wallet-a",
        json!({"argv":["cocod","receive","bolt11","5000","--mint-url","http://mint:3338"],
               "whisper":{"inv":{"from":"match","pattern":"bolt11"}}}),
        &["inv"],
    )?;
    let invoice = peek(client, directory, "inv")?;
    if invoice["facts"]["invoice"]["amount_msat"] != 5_000_000
        || invoice["facts"]["invoice"]["signature_valid"] != true
    {
        bail!("invoice facts differ: {invoice}");
    }
    let paid = operation(
        client,
        directory,
        "cell_exec",
        "funding-payment",
        json!({"component":"payer-lnd","argv":["lncli","--lnddir=/home/lnd/.lnd","--network=regtest","--rpcserver=127.0.0.1:10009","payinvoice","--force","--json","{{inv}}"],"timeout_seconds":60,"output":{"mode":"json_fields","fields":["status","value_sat"]}}),
    )?;
    if paid["selected_output"]["status"] != "SUCCEEDED" {
        bail!("funding not settled: {paid}");
    }
    native(
        client,
        directory,
        "issuance",
        "wallet-a",
        &coco("wait-balance http://mint:3338 5000"),
    )?;
    balance(client, directory, "funded", "wallet-a", 5000)?;

    // cocod to cdk-cli: the token goes in an argument.
    whisper(
        client,
        directory,
        "cashu-out-send",
        "wallet-a",
        json!({"argv":["cocod","send","cashu","700","--mint-url","http://mint:3338"],
               "whisper":{"out":{"from":"match","pattern":"cashu_token"}}}),
        &["out"],
    )?;
    let token = peek(client, directory, "out")?;
    if token["facts"]["kind"] != "cashu_token" || token["facts"]["token"]["amount"] != 700 {
        bail!("token facts differ: {token}");
    }
    private(
        client,
        directory,
        "cashu-out-receive",
        "wallet-b",
        json!({"argv":["cdk-cli","--work-dir","/wallet/cdk","--unit","sat","--non-interactive","receive","--allow-untrusted","{{out}}"]}),
        0,
    )?;
    cdk_balance(client, directory, "cdk-received", 700)?;
    // cdk-cli back to cocod: the token goes through stdin.
    whisper(
        client,
        directory,
        "cashu-back-send",
        "wallet-b",
        json!({"argv":["cdk-cli","--work-dir","/wallet/cdk","--unit","sat","--non-interactive","send","--mint-url","http://mint:3338","--amount","300"],
               "whisper":{"back":{"from":"match","pattern":"cashu_token"}}}),
        &["back"],
    )?;
    private(
        client,
        directory,
        "cashu-back-receive",
        "wallet-a",
        json!({"argv":["/opt/proofstorm/driver","coco","receive"],"stdin":"{{back}}"}),
        0,
    )?;
    private(
        client,
        directory,
        "cdk-native-reconcile",
        "wallet-b",
        json!({"argv":["cdk-cli","--work-dir","/wallet/cdk","--unit","sat","--non-interactive","check-pending"]}),
        0,
    )?;
    cdk_balance(client, directory, "cdk-final", 400)?;
    balance(client, directory, "cocod-final", "wallet-a", 4600)?;
    let list = tool(client, directory, "list-final", "whisper_list", json!({}))?;
    for name in ["inv", "out", "back"] {
        let item = listed(&list, name)?;
        if item["uses"] != 1 || item["revealed"] != false {
            bail!("whisper {name} use record differs: {item}");
        }
    }
    searches(client, directory)?;
    // No saved gate file holds a whisper value: the canary, a token body past
    // its peeked first characters, or the invoice past its network prefix.
    for entry in std::fs::read_dir(directory)? {
        let path = entry?.path();
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        if [CANARY, "cashuBo2", "cashuA", "lnbcrt50u1"]
            .iter()
            .any(|value| text.contains(value))
        {
            bail!("a whisper value leaked into {}", path.display());
        }
    }
    cell::wait_ready(client, INSTANCE)?;
    Ok(())
}
