use super::*;
use serde_json::{Value, json};

/// A cell with two agents on it, each with the default grants.
fn agents() -> (Store, ProofstormMcp, ProofstormMcp) {
    let store = tests::seeded_store();
    proofstorm_app::developer::configure(&store, "alpha", "designer").unwrap();
    proofstorm_app::developer::configure(&store, "alpha", "reviewer").unwrap();
    let spec: CellSpec =
        serde_json::from_str(include_str!("../../../examples/workspace/cell.json")).unwrap();
    store
        .create_draft("alpha", "designer", "board", &spec, "draft")
        .unwrap();
    let revision = store
        .publish("alpha", "designer", "board", 1, "publish")
        .unwrap();
    store
        .materialize(
            "alpha",
            "designer",
            "board-instance",
            &revision.digest,
            "materialize",
        )
        .unwrap();
    let designer = ProofstormMcp::new(store.clone(), "alpha", "designer").unwrap();
    let reviewer = ProofstormMcp::new(store.clone(), "alpha", "reviewer").unwrap();
    (store, designer, reviewer)
}

fn content(result: Result<CallToolResult, ErrorData>) -> Value {
    result.unwrap().structured_content.unwrap()
}

fn code(result: Result<CallToolResult, ErrorData>) -> String {
    result.unwrap_err().data.unwrap()["code"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn post(mcp: &ProofstormMcp, request: &Value) -> Result<CallToolResult, ErrorData> {
    let mut request = request.clone();
    request["name"] = json!("board-instance");
    mcp.proofstorm_board_post(Parameters(serde_json::from_value(request).unwrap()))
}

fn list(mcp: &ProofstormMcp, filter: &Value) -> Value {
    let mut request = filter.clone();
    request["name"] = json!("board-instance");
    content(mcp.proofstorm_board_list(Parameters(serde_json::from_value(request).unwrap())))
}

fn search(mcp: &ProofstormMcp, request: &Value) -> Result<CallToolResult, ErrorData> {
    let mut request = request.clone();
    request["name"] = json!("board-instance");
    mcp.proofstorm_board_search(Parameters(serde_json::from_value(request).unwrap()))
}

fn read(mcp: &ProofstormMcp, request: &Value) -> Result<CallToolResult, ErrorData> {
    let mut request = request.clone();
    request["name"] = json!("board-instance");
    mcp.proofstorm_board_read(Parameters(serde_json::from_value(request).unwrap()))
}

fn numbers(listing: &Value) -> Vec<u64> {
    listing["posts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|post| post["post"].as_u64().unwrap())
        .collect()
}

fn finding() -> Value {
    json!({
        "request_id": "finding", "topic": "mint/restart-swap",
        "title": "Swap accepted after restart", "share": true,
        "parts": [
            {"name": "note", "kind": "text", "body": "line one\nthe swap went through\nline three"},
            {"name": "repro", "kind": "code", "lang": "sh", "body": "storm restart mint\ncdk-cli swap"},
            {"name": "receipt", "kind": "json", "body": {"amount": 700, "quote": {"state": "PAID"}}}]})
}

#[test]
fn agents_post_and_list_what_is_shared_with_them() {
    let (_store, designer, reviewer) = agents();
    let posted = content(post(&designer, &finding()));
    let number = posted["post"].as_u64().unwrap();
    assert_eq!(posted["audience"], "cell");
    assert_eq!(posted["thread"], number);
    assert!(posted["hash"].as_str().unwrap().starts_with("sha256:"));
    // A retry with the same request_id returns the first post.
    assert_eq!(content(post(&designer, &finding())), posted);
    let mut changed = finding();
    changed["title"] = json!("Something else");
    assert_eq!(code(post(&designer, &changed)), "idempotency_conflict");
    // Another agent's request_id is its own.
    let private = content(post(
        &reviewer,
        &json!({"request_id": "finding", "topic": "notes", "title": "Mine only",
            "parts": [{"name": "note", "kind": "text", "body": "private"}]}),
    ));
    assert_eq!(private["audience"], "only_author");
    let reply = content(post(
        &reviewer,
        &json!({"request_id": "reply", "topic": "mint/restart-swap", "title": "Reproduced",
            "share_with": ["designer"], "reply_to": number,
            "parts": [{"name": "note", "kind": "text", "body": "same here"}]}),
    ));
    assert_eq!(reply["thread"], number);

    let theirs = list(&designer, &json!({}));
    assert_eq!(numbers(&theirs), [reply["post"].as_u64().unwrap(), number]);
    assert!(
        theirs["posts"][1].get("parts").unwrap()[0]
            .get("body")
            .is_none()
    );
    assert_eq!(
        numbers(&list(&reviewer, &json!({"topic": "notes"}))),
        [private["post"].as_u64().unwrap()]
    );
    assert_eq!(
        numbers(&list(&designer, &json!({"topic": "notes"}))),
        [] as [u64; 0]
    );
    assert_eq!(
        numbers(&list(&designer, &json!({"limit": 1}))),
        [reply["post"].as_u64().unwrap()]
    );
}

#[test]
fn a_search_finds_lines_and_a_read_pages_through_one_part() {
    let (_store, designer, reviewer) = agents();
    let number = content(post(&designer, &finding()))["post"]
        .as_u64()
        .unwrap();
    let private = content(post(
        &reviewer,
        &json!({"request_id": "private", "topic": "notes", "title": "Mine only",
            "parts": [{"name": "note", "kind": "text", "body": "private"}]}),
    ));

    let found = content(search(
        &reviewer,
        &json!({"query": "SWAP", "case_insensitive": true}),
    ));
    let hits = &found["matches"][0]["hits"];
    assert_eq!(found["matches"].as_array().unwrap().len(), 1);
    assert_eq!(hits[0]["part"], Value::Null, "the title matches first");
    assert_eq!(
        (&hits[1]["part"], &hits[1]["line"]),
        (&json!("note"), &json!(2))
    );
    assert_eq!(found["matches"][0]["more_hits"], false);
    assert_eq!(hits.as_array().unwrap().len(), 3);
    assert_eq!(
        code(search(&reviewer, &json!({"query": ""}))),
        "board_search_query_empty"
    );
    assert_eq!(
        code(search(&reviewer, &json!({"query": "(", "regex": true}))),
        "search_regex_invalid"
    );

    let note = content(read(&reviewer, &json!({"post": number})));
    assert_eq!(
        (&note["part"], &note["text"]),
        (
            &json!("note"),
            &json!("line one\nthe swap went through\nline three")
        )
    );
    let second = content(read(
        &reviewer,
        &json!({"post": number, "start_line": 2, "limit": 5}),
    ));
    assert_eq!(
        (&second["text"], &second["offset"], &second["next_offset"]),
        (&json!("the s"), &json!(9), &json!(14))
    );
    let receipt = content(read(&reviewer, &json!({"post": number, "part": "receipt"})));
    assert_eq!(
        receipt["text"],
        "{\n  \"amount\": 700,\n  \"quote\": {\n    \"state\": \"PAID\"\n  }\n}"
    );
    let state = content(read(
        &reviewer,
        &json!({"post": number, "part": "receipt", "pointer": "/quote/state"}),
    ));
    assert_eq!(state["text"], "PAID");
    for (request, expected) in [
        (
            json!({"post": number, "part": "missing"}),
            "board_part_unknown",
        ),
        (
            json!({"post": number, "pointer": "/x"}),
            "board_read_invalid",
        ),
        (
            json!({"post": number, "part": "receipt", "pointer": "/nope"}),
            "board_pointer_missing",
        ),
        (
            json!({"post": number, "offset": 1, "start_line": 1}),
            "board_read_invalid",
        ),
        (json!({"post": private["post"]}), "not_found"),
    ] {
        assert_eq!(code(read(&designer, &request)), expected, "{request}");
    }
}

#[test]
fn every_list_search_and_read_is_recorded_with_the_posts_it_returned() {
    let (store, designer, reviewer) = agents();
    let number = content(post(&designer, &finding()))["post"].clone();
    list(&reviewer, &json!({"topic": "mint"}));
    content(search(&reviewer, &json!({"query": "swap"})));
    content(read(&reviewer, &json!({"post": number, "part": "repro"})));
    let activity = store
        .activity("alpha", "reviewer", "board-instance", 0, 100)
        .unwrap();
    let reads: Vec<_> = activity
        .iter()
        .filter(|action| action.kind == OperationKind::BoardRead)
        .collect();
    assert_eq!(reads.len(), 3);
    let hash = store
        .board_post_read(
            "alpha",
            proofstorm_store::BoardReader::Agent("reviewer"),
            "board-instance",
            number.as_u64().unwrap(),
        )
        .unwrap()
        .0
        .hash;
    for (action, tool) in reads
        .iter()
        .zip(["board_list", "board_search", "board_read"])
    {
        assert_eq!(action.principal_id, "reviewer");
        assert_eq!(action.phase, OperationPhase::Succeeded);
        assert_eq!(action.request["tool"], tool);
        assert_eq!(
            action.artifact.as_ref().unwrap().content["posts"],
            json!([{"post": number, "hash": hash}])
        );
    }
    assert_eq!(reads[2].request["arguments"]["part"], "repro");
    // The designer sees that the reviewer read, not what.
    let seen = store
        .activity("alpha", "designer", "board-instance", 0, 100)
        .unwrap();
    let theirs = seen
        .iter()
        .find(|action| action.kind == OperationKind::BoardRead)
        .unwrap();
    assert!(!theirs.request.to_string().contains("repro"));
}

#[test]
fn an_agent_without_board_grants_cannot_post_or_read() {
    let (store, designer, _) = agents();
    content(post(&designer, &finding()));
    store.put_principal("outsider").unwrap();
    for capability in [
        Capability::CellRead,
        Capability::CellStatus,
        Capability::ActivityRead,
    ] {
        store.grant("alpha", "outsider", capability).unwrap();
    }
    let outsider = ProofstormMcp::new(store, "alpha", "outsider").unwrap();
    assert!(post(&outsider, &finding()).is_err());
    assert!(read(&outsider, &json!({"post": 1})).is_err());
}

fn copy_request(post: &Value, part: Option<&str>, path: &str) -> BoardCopyRequest {
    let mut request = json!({"name": "board-instance", "post": post, "component": "scripts",
        "path": path, "request_id": "copy"});
    if let Some(part) = part {
        request["part"] = json!(part);
    }
    serde_json::from_value(request).unwrap()
}

fn copies(store: &Store, reader: &str) -> Vec<CellOperation> {
    store
        .activity("alpha", reader, "board-instance", 0, 100)
        .unwrap()
        .into_iter()
        .filter(|action| action.kind == OperationKind::BoardRead && action.principal_id == reader)
        .collect()
}

#[test]
fn a_copy_takes_the_part_whole_and_is_recorded_as_a_read() {
    let (store, designer, reviewer) = agents();
    let number = content(post(&designer, &finding()))["post"].clone();
    let board = reviewer.board();
    let script = board
        .copy_source(&copy_request(&number, Some("repro"), "src/repro.sh"))
        .unwrap();
    assert_eq!(script, b"storm restart mint\ncdk-cli swap");
    let receipt = board
        .copy_source(&copy_request(&number, Some("receipt"), "data/receipt.json"))
        .unwrap();
    assert_eq!(
        String::from_utf8(receipt).unwrap(),
        content(read(&reviewer, &json!({"post": number, "part": "receipt"})))["text"]
    );
    let recorded = copies(&store, "reviewer");
    assert_eq!(recorded[0].request["tool"], "board_copy");
    assert_eq!(recorded[0].request["arguments"]["path"], "src/repro.sh");
    assert_eq!(
        recorded[0].artifact.as_ref().unwrap().content["posts"][0]["post"],
        number
    );

    // Nothing is read for a copy that cannot happen.
    let before = copies(&store, "reviewer").len();
    for (request, expected) in [
        (
            copy_request(&number, None, "../escape"),
            "board_copy_invalid",
        ),
        (
            copy_request(&number, Some("missing"), "src/x"),
            "board_part_unknown",
        ),
        (copy_request(&json!(9999), None, "src/x"), "not_found"),
    ] {
        assert_eq!(
            code(
                board
                    .copy_source(&request)
                    .map(|_| CallToolResult::success(vec![]))
            ),
            expected
        );
    }
    assert_eq!(copies(&store, "reviewer").len(), before);
}

#[tokio::test]
async fn without_a_runtime_a_copy_neither_reads_nor_writes() {
    let (store, designer, reviewer) = agents();
    let number = content(post(&designer, &finding()))["post"].clone();
    assert!(
        reviewer
            .proofstorm_board_copy(Parameters(copy_request(&number, None, "src/note.txt")))
            .await
            .is_err()
    );
    assert!(copies(&store, "reviewer").is_empty());
}
