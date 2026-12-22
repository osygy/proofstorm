//! The cell board with three agents on one workspace cell: Alice hands Bob a
//! whisper by name, posts privately, to Bob, and to the whole cell, and Bob
//! replies. Each agent lists, searches and reads only what it may see; Bob
//! copies a script from a post into the workspace and runs it; Carol, left
//! out, reaches nothing private by any path. The operator's export holds every
//! post and every read.
use crate::{GateContext, McpClient, cell, json as expect, native};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const NAME: &str = "board-cell";
const WORKSPACE: &str = "acceptance-board";
const DESK: &str = "desk";
const SCRIPT: &str = "#!/bin/sh\nprintf 'board-script-ran %s\\n' \"$1\"\n";
/// Prints more than one page of log.
const CHATTY: &str =
    "echo first-line; i=0; while [ $i -lt 1500 ]; do echo \"line $i\"; i=$((i+1)); done";
const MARKER: &str = "private-board-marker";

/// The numbers and action IDs of the four posts.
struct Posts {
    private: u64,
    private_operation: String,
    to_bob: u64,
    cell: u64,
    reply: u64,
}

pub fn run(context: &GateContext) -> Result<()> {
    let mut alice = context.default_session(WORKSPACE, "alice")?;
    let mut bob = context.default_session(WORKSPACE, "bob")?;
    let mut carol = context.default_session(WORKSPACE, "carol")?;
    let ready = create(&mut alice)?;
    let result = (|| -> Result<()> {
        handoff(&mut alice, &mut bob, &mut carol)?;
        let posts = post(&mut alice, &mut bob)?;
        visibility(&mut alice, &mut bob, &mut carol, &posts)?;
        copy_and_run(&mut bob, &mut carol, &posts)?;
        task_log(&mut bob)?;
        nothing_private(&mut carol, &posts)?;
        roster(&mut carol, &ready)?;
        exported(context, &alice, &posts)
    })();
    let removed = alice.call("cell_remove", json!({"name":NAME,"timeout_seconds":120}));
    result?;
    removed?;
    cell::wait_closed(&mut alice, NAME)?;
    context.record("board-result.json", &json!({"passed":true,"agents":3}))?;
    Ok(())
}

/// One busybox workspace, the lightest cell that runs commands and takes files.
fn create(client: &mut McpClient) -> Result<Value> {
    let catalog = client.call("catalog_list", json!({"implementations":["workspace"]}))?;
    let entry = expect::array(&catalog, "/items")?
        .iter()
        .find(|entry| entry["preferred"] == true)
        .context("preferred workspace release missing")?
        .clone();
    let spec = json!({"api_version":"proofstorm/v1alpha1","name":NAME,"links":[],
        "components":[{"id":DESK,"kind":entry["kind"],"implementation":"workspace",
            "version":entry["version"],"config_version":entry["config_version"],
            "control":entry["recommended_control"],"config":{}}]});
    let preview = client.call(
        "cell_plan",
        json!({"name":NAME,"request_id":"board-create","cell":spec}),
    )?;
    cell::apply(client, &preview)?;
    cell::wait_ready(client, NAME)
}

/// Run a public command on the desk and return its checked receipt.
fn exec(client: &mut McpClient, id: &str, mut args: Value) -> Result<Value> {
    args["name"] = json!(NAME);
    args["component"] = json!(DESK);
    args["request_id"] = json!(id);
    args["timeout_seconds"] = json!(60);
    args["output"] = json!({"mode":"public"});
    client.call("cell_exec", args)?;
    native::wait(client, id)
}

/// Alice saves a value for Bob only: Bob uses it, Carol is refused before
/// anything runs and cannot list it.
fn handoff(alice: &mut McpClient, bob: &mut McpClient, carol: &mut McpClient) -> Result<()> {
    let saved = exec(
        alice,
        "board-handoff-save",
        json!({"script":"printf 'board-handoff-%s' \"$(cat /proc/sys/kernel/random/uuid)\"",
               "whisper":{"tok":{"from":"stdout","share_with":["bob"]}}}),
    )?;
    let digest = expect::string(&saved, "/whispers/saved/tok/sha256")?.to_owned();
    let used = exec(
        bob,
        "board-handoff-use",
        json!({"argv":["sh","-c","printf %s \"$1\" | sha256sum","-","{{tok}}"]}),
    )?;
    ensure!(
        expect::string(&used, "/stdout")?.starts_with(&digest),
        "Bob's {{{{tok}}}} is not the value Alice saved: {used}"
    );
    let listed = bob.call("whisper_list", json!({"name":NAME,"owner":"alice"}))?;
    let tok = &expect::array(&listed, "/whispers")?
        .first()
        .context("Bob cannot list Alice's whisper")?
        .clone();
    ensure!(
        tok["name"] == "tok" && tok["owner"] == "alice" && tok["shared_with"] == json!(["bob"]),
        "Bob's listing of Alice's whisper differs: {tok}"
    );
    carol.call(
        "cell_exec",
        json!({"name":NAME,"component":DESK,"request_id":"board-handoff-refused",
               "argv":["sh","-c","exit 9","-","{{tok}}"],"timeout_seconds":30}),
    )?;
    let refused = cell::wait_operation_phase(carol, "board-handoff-refused", "failed", 60)?;
    ensure!(
        refused.to_string().contains("whisper_not_found")
            && refused.pointer("/artifact/content/exit_code").is_none(),
        "Carol's {{{{tok}}}} was not refused before running: {refused}"
    );
    let hidden = carol.call("whisper_list", json!({"name":NAME}))?;
    ensure!(
        expect::array(&hidden, "/whispers")?.is_empty(),
        "Carol lists a whisper shared only with Bob: {hidden}"
    );
    Ok(())
}

fn board_post(client: &mut McpClient, id: &str, mut body: Value) -> Result<Value> {
    body["name"] = json!(NAME);
    body["request_id"] = json!(id);
    client.call("board_post", body)
}

fn number(posted: &Value) -> Result<u64> {
    posted["post"].as_u64().context("post number missing")
}

/// Alice posts privately, to Bob, and to the whole cell; Bob replies.
fn post(alice: &mut McpClient, bob: &mut McpClient) -> Result<Posts> {
    let private_body = json!({"topic":"notes/alice","title":"Only for me",
        "parts":[{"name":"note","kind":"text","body":format!("{MARKER}: Alice keeps this")}]});
    let private = board_post(alice, "board-private", private_body.clone())?;
    let retried = board_post(alice, "board-private", private_body)?;
    ensure!(
        retried["post"] == private["post"] && private["audience"] == "only_author",
        "a retried private post differs: {private} {retried}"
    );
    let to_bob = board_post(
        alice,
        "board-to-bob",
        json!({"topic":"handoff/bob","title":"A script for Bob","share_with":["bob"],
            "parts":[{"name":"note","kind":"text","body":"Run it with one argument."},
                     {"name":"script","kind":"code","lang":"sh","body":SCRIPT}]}),
    )?;
    ensure!(
        to_bob["audience"] == "listed" && to_bob["share_with"] == json!(["bob"]),
        "the post to Bob has the wrong audience: {to_bob}"
    );
    let shared = board_post(
        alice,
        "board-cell-plan",
        json!({"topic":"plan/round-1","title":"Round one plan","share":true,
            "parts":[{"name":"plan","kind":"text","body":"line one\nline two: round one starts\nline three"},
                     {"name":"receipt","kind":"json","body":{"amount":700,"unit":"sat"}}]}),
    )?;
    let reply = board_post(
        bob,
        "board-reply",
        json!({"topic":"plan/round-1","title":"Bob agrees","share":true,
            "reply_to":number(&shared)?,"parts":[{"name":"note","kind":"text","body":"agreed"}]}),
    )?;
    ensure!(
        reply["thread"] == shared["post"] && reply["author"] == "bob",
        "the reply did not join the thread: {reply}"
    );
    Ok(Posts {
        private: number(&private)?,
        private_operation: expect::string(&private, "/operation_id")?.to_owned(),
        to_bob: number(&to_bob)?,
        cell: number(&shared)?,
        reply: number(&reply)?,
    })
}

fn listed(client: &mut McpClient, filters: Value) -> Result<Vec<u64>> {
    let mut request = filters;
    request["name"] = json!(NAME);
    let listed = client.call("board_list", request)?;
    expect::array(&listed, "/posts")?
        .iter()
        .map(|header| header["post"].as_u64().context("post number missing"))
        .collect()
}

fn found(client: &mut McpClient, query: &str) -> Result<Vec<(u64, Value)>> {
    let found = client.call("board_search", json!({"name":NAME,"query":query}))?;
    expect::array(&found, "/matches")?
        .iter()
        .map(|hit| {
            Ok((
                hit["post"].as_u64().context("post number missing")?,
                hit["hits"][0]["part"].clone(),
            ))
        })
        .collect()
}

/// Listing, search and reads return only posts the caller is in the audience for.
fn visibility(
    alice: &mut McpClient,
    bob: &mut McpClient,
    carol: &mut McpClient,
    posts: &Posts,
) -> Result<()> {
    let all = [posts.reply, posts.cell, posts.to_bob, posts.private];
    ensure!(listed(alice, json!({}))? == all, "Alice's listing differs");
    ensure!(listed(bob, json!({}))? == all[..3], "Bob's listing differs");
    ensure!(
        listed(carol, json!({}))? == all[..2],
        "Carol's listing differs"
    );
    ensure!(
        listed(carol, json!({"topic":"plan"}))? == all[..2]
            && listed(bob, json!({"thread":posts.cell}))? == all[..2]
            && listed(bob, json!({"kind":"code"}))? == [posts.to_bob],
        "list filters differ"
    );
    ensure!(
        found(bob, "board-script-ran")? == [(posts.to_bob, json!("script"))],
        "Bob cannot find the script"
    );
    ensure!(
        found(carol, "board-script-ran")?.is_empty() && found(bob, MARKER)?.is_empty(),
        "a search reached a post outside the caller's audience"
    );
    ensure!(
        found(alice, MARKER)? == [(posts.private, json!("note"))],
        "Alice cannot find her own post"
    );
    let script = bob.call(
        "board_read",
        json!({"name":NAME,"post":posts.to_bob,"part":"script"}),
    )?;
    ensure!(
        script["text"] == SCRIPT && script["next_offset"].is_null(),
        "Bob's read of the script differs: {script}"
    );
    let amount = carol.call(
        "board_read",
        json!({"name":NAME,"post":posts.cell,"part":"receipt","pointer":"/amount"}),
    )?;
    ensure!(
        amount["text"] == "700",
        "a JSON pointer read differs: {amount}"
    );
    for post in [posts.to_bob, posts.private] {
        let refused = carol.call_error("board_read", json!({"name":NAME,"post":post}))?;
        ensure!(
            refused.to_string().contains("not_found"),
            "Carol read post {post}: {refused}"
        );
    }
    Ok(())
}

/// Bob copies the script into the workspace and runs it straight away: the
/// copy returns once the file is in place (PS-75). Carol's copy of the same
/// post writes nothing.
fn copy_and_run(bob: &mut McpClient, carol: &mut McpClient, posts: &Posts) -> Result<()> {
    let copied = bob.call(
        "board_copy",
        json!({"name":NAME,"post":posts.to_bob,"part":"script","component":DESK,
               "path":"src/board-script.sh","executable":true,"request_id":"board-copy"}),
    )?;
    ensure!(
        copied["terminal"] == true && copied["timed_out"] == false,
        "the copy returned before the file was in place: {copied}"
    );
    let written = native::json_content(cell::artifact_content(&copied)?)?;
    ensure!(
        written["path"] == "src/board-script.sh"
            && written["bytes"] == SCRIPT.len()
            && written["sha256"] == format!("{:x}", Sha256::digest(SCRIPT))
            && written["executable"] == true,
        "the copy wrote something else: {written}"
    );
    let ran = exec(
        bob,
        "board-copy-run",
        json!({"script":"./src/board-script.sh copied"}),
    )?;
    ensure!(
        ran["stdout"] == "board-script-ran copied\n",
        "the copied script did not run as posted: {ran}"
    );
    let refused = carol.call_error(
        "board_copy",
        json!({"name":NAME,"post":posts.to_bob,"part":"script","component":DESK,
               "path":"src/carol.sh","request_id":"board-copy-carol"}),
    )?;
    ensure!(
        refused.to_string().contains("not_found"),
        "Carol copied a post shared only with Bob: {refused}"
    );
    exec(
        carol,
        "board-copy-carol-absent",
        json!({"script":"test ! -e src/carol.sh"}),
    )?;
    Ok(())
}

/// One workspace call's answer, which must come without `operation_wait` (PS-85).
fn workspace(client: &mut McpClient, tool: &str, id: &str, request: Value) -> Result<Value> {
    let mut args = request;
    args["name"] = json!(NAME);
    args["component"] = json!(DESK);
    args["request_id"] = json!(id);
    let answer = client.call(tool, args)?;
    ensure!(
        answer["terminal"] == true && answer["timed_out"] == false,
        "{tool} returned before its result: {answer}"
    );
    native::json_content(cell::artifact_content(&answer)?)
}

/// Bob follows a task's log from its first line to its last, a page a call.
fn task_log(bob: &mut McpClient) -> Result<()> {
    workspace(
        bob,
        "workspace_task",
        "board-task-start",
        json!({"task":{"action":"start","task_id":"chatty","script":CHATTY}}),
    )?;
    let mut log = String::new();
    let mut offset = 0;
    for page in 0..60 {
        let read = workspace(
            bob,
            "workspace_task",
            &format!("board-task-log-{page}"),
            json!({"task":{"action":"logs","task_id":"chatty","offset":offset}}),
        )?;
        log.push_str(expect::string(&read, "/content")?);
        offset = read["next_offset"].as_u64().context("next offset")?;
        if read["phase"] == "succeeded" && read["next_offset"] == read["end_offset"] {
            ensure!(
                read["exit_code"] == 0 && page > 0,
                "the log ended early: {read}"
            );
            let expected = (0..1500).fold("first-line\n".to_owned(), |log, line| {
                log + &format!("line {line}\n")
            });
            ensure!(log == expected, "the task's log has gaps or repeats");
            let latest = workspace(
                bob,
                "workspace_task",
                "board-task-latest",
                json!({"task":{"action":"logs","task_id":"chatty"}}),
            )?;
            ensure!(
                latest["bytes"].as_u64() > Some(4096)
                    && expect::string(&latest, "/content")?.ends_with("line 1499\n"),
                "the latest output is not the log's end: {latest}"
            );
            let script = workspace(
                bob,
                "workspace_file",
                "board-file-read",
                json!({"file":{"action":"read","path":"src/board-script.sh"}}),
            )?;
            ensure!(
                script["content"] == SCRIPT && script["next_offset"].is_null(),
                "the file read differs: {script}"
            );
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    anyhow::bail!("the task did not finish")
}

/// Carol cannot reach Alice's private post through the general activity tools.
fn nothing_private(carol: &mut McpClient, posts: &Posts) -> Result<()> {
    let read = carol.call_error(
        "operation_read",
        json!({"operation_id":posts.private_operation}),
    )?;
    ensure!(
        read.to_string().contains("not_found"),
        "Carol read Alice's private post record: {read}"
    );
    let searched = carol.call("activity_search", json!({"name":NAME,"query":MARKER}))?;
    ensure!(
        expect::array(&searched, "/items")?.is_empty(),
        "Carol's activity search reached a private post or read: {searched}"
    );
    Ok(())
}

/// Every agent that acted shows in the cell's agents.
fn roster(client: &mut McpClient, ready: &Value) -> Result<()> {
    let read = client.call(
        "environment_read",
        json!({"instance_id":ready["instance_id"],"sections":["agents"]}),
    )?;
    let agents: Vec<&str> = expect::array(&read["cells"]["items"][0], "/agents/items")?
        .iter()
        .filter_map(|agent| agent["principal_id"].as_str())
        .collect();
    ensure!(
        agents == ["alice", "bob", "carol"],
        "the cell's agents differ: {agents:?}"
    );
    Ok(())
}

/// The operator's export holds every post whole and every agent's reads,
/// including the copy, and no record of Carol's refused copy.
fn exported(context: &GateContext, alice: &McpClient, posts: &Posts) -> Result<()> {
    let export = cell::export(context, alice, NAME)?;
    let activity = expect::array(&export, "/content/activity")?;
    let of_kind = |kind: &str| {
        activity
            .iter()
            .filter(move |action| action["kind"] == kind)
            .collect::<Vec<_>>()
    };
    let mut titles: Vec<&str> = of_kind("board_post")
        .iter()
        .filter_map(|action| action["request"]["title"].as_str())
        .collect();
    titles.sort_unstable();
    ensure!(
        titles
            == [
                "A script for Bob",
                "Bob agrees",
                "Only for me",
                "Round one plan"
            ],
        "the export's posts differ: {titles:?}"
    );
    ensure!(
        of_kind("board_post")
            .iter()
            .any(|action| action["sequence"] == posts.private
                && action["request"]["parts"][0]["body"]
                    .as_str()
                    .is_some_and(|body| body.contains(MARKER))),
        "the export lost the private post's body"
    );
    let reads = of_kind("board_read");
    for agent in ["alice", "bob", "carol"] {
        ensure!(
            reads.iter().any(|action| action["principal_id"] == agent),
            "the export has no board read by {agent}"
        );
    }
    let copies: Vec<&str> = reads
        .iter()
        .filter(|action| action["request"]["tool"] == "board_copy")
        .filter_map(|action| action["principal_id"].as_str())
        .collect();
    ensure!(copies == ["bob"], "the export's copies differ: {copies:?}");
    Ok(())
}
