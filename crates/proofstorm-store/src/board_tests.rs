use super::*;
use crate::{LocalAction, OperationPhase, Workspace};
use proofstorm_core::{
    CellSpec, PublishedRevision,
    board::{Audience, PartKind},
};
use serde_json::{Value, json};

const AGENTS: [&str; 3] = ["alice", "bob", "carol"];

fn seed(store: &Store) {
    store
        .put_workspace(&Workspace {
            id: "workspace".into(),
            name: "workspace".into(),
        })
        .unwrap();
    for principal in AGENTS {
        store.put_principal(principal).unwrap();
        for capability in [
            Capability::CellOperate,
            Capability::CellClose,
            Capability::CellStatus,
            Capability::ArtifactRead,
            Capability::ActivityRead,
            Capability::BoardPost,
            Capability::BoardRead,
        ] {
            store.grant("workspace", principal, capability).unwrap();
        }
    }
    let cell: CellSpec = serde_json::from_value(json!({
        "api_version": proofstorm_core::API_VERSION, "name": "cell", "links": [],
        "components": [{"id":"mint","kind":"mint","implementation":"cdk-mint","config_version":"test","control":"cell","config":{}}]}))
    .unwrap();
    let revision = PublishedRevision {
        workspace_id: "workspace".into(),
        digest: "revision".into(),
        cell,
        lock: proofstorm_core::ResolvedLock {
            api_version: proofstorm_core::API_VERSION.into(),
            digest: "lock".into(),
            entries: vec![],
        },
    };
    let db = store.lock().unwrap();
    db.execute(
        "INSERT INTO revisions VALUES('revision','workspace','draft',1,?1)",
        [serde_json::to_string(&revision).unwrap()],
    )
    .unwrap();
    db.execute(
        "INSERT INTO instances VALUES('workspace','instance','revision','lock','instance-key','cell')",
        [],
    )
    .unwrap();
}

fn board() -> Store {
    let store = Store::memory().unwrap();
    seed(&store);
    store
}

fn post(topic: &str, title: &str, audience: &Value, reply_to: Option<u64>) -> BoardPost {
    let mut post = json!({
        "topic": topic, "title": title,
        "parts": [{"name": "note", "kind": "text", "body": format!("{title}\nsecond line")}]});
    post.as_object_mut()
        .unwrap()
        .extend(audience.as_object().unwrap().clone());
    if let Some(parent) = reply_to {
        post["reply_to"] = json!(parent);
    }
    serde_json::from_value(post).unwrap()
}

fn publish(store: &Store, author: &str, id: &str, post: &BoardPost) -> BoardHeader {
    store
        .board_post("workspace", author, "instance", id, post)
        .unwrap()
        .1
}

fn numbers(store: &Store, reader: &str, filter: &BoardFilter) -> Vec<u64> {
    store
        .board_headers(
            "workspace",
            BoardReader::Agent(reader),
            "instance",
            filter,
            None,
            200,
        )
        .unwrap()
        .0
        .iter()
        .map(|header| header.post)
        .collect()
}

fn code(error: &StoreError) -> &'static str {
    error.code()
}

#[test]
fn each_agent_reads_only_the_posts_shared_with_it() {
    let store = board();
    let mine = publish(
        &store,
        "alice",
        "mine",
        &post("notes", "Only mine", &json!({}), None),
    );
    let cell = publish(
        &store,
        "alice",
        "cell",
        &post("notes", "For everyone", &json!({"share": true}), None),
    );
    let listed = publish(
        &store,
        "alice",
        "listed",
        &post("notes", "For bob", &json!({"share_with": ["bob"]}), None),
    );
    assert_eq!(
        (mine.audience, cell.audience, listed.audience),
        (Audience::OnlyAuthor, Audience::Cell, Audience::Listed)
    );
    assert_eq!((mine.post, cell.post, listed.post), (1, 2, 3));
    assert_eq!(listed.share_with, ["bob"]);
    let all = BoardFilter::default();
    assert_eq!(numbers(&store, "alice", &all), [3, 2, 1]);
    assert_eq!(numbers(&store, "bob", &all), [3, 2]);
    assert_eq!(numbers(&store, "carol", &all), [2]);

    let (header, read) = store
        .board_post_read("workspace", BoardReader::Agent("bob"), "instance", 3)
        .unwrap();
    assert_eq!((header, read.title.as_str()), (listed, "For bob"));
    for (reader, number) in [("carol", 3), ("bob", 1), ("carol", 1), ("alice", 99)] {
        let error = store
            .board_post_read("workspace", BoardReader::Agent(reader), "instance", number)
            .unwrap_err();
        assert!(
            matches!(error, StoreError::NotFound { .. }),
            "{reader} {number}: {error}"
        );
    }
    store.replace_grants("workspace", "carol", []).unwrap();
    assert!(
        store
            .board_headers(
                "workspace",
                BoardReader::Agent("carol"),
                "instance",
                &all,
                None,
                10
            )
            .is_err()
    );
}

#[test]
fn a_listing_narrows_by_topic_folder_author_number_thread_and_part_kind() {
    let store = board();
    let shared = json!({"share": true});
    publish(
        &store,
        "alice",
        "a",
        &post("mint", "Mint itself", &shared, None),
    );
    publish(
        &store,
        "bob",
        "b",
        &post("mint/restart", "After restart", &shared, None),
    );
    publish(
        &store,
        "alice",
        "c",
        &post("minting", "Not the mint folder", &shared, None),
    );
    let reply = publish(
        &store,
        "carol",
        "d",
        &post("mint/restart", "Seen too", &shared, Some(2)),
    );
    assert_eq!((reply.reply_to, reply.thread), (Some(2), 2));
    // A reply to a reply stays in the first post's thread.
    let deeper = publish(
        &store,
        "alice",
        "e",
        &post("mint/restart", "Fixed", &shared, Some(4)),
    );
    assert_eq!(deeper.thread, 2);
    let mut scripted = post("tools", "A script", &shared, None);
    scripted.parts.push(
        serde_json::from_value(
            json!({"name": "script", "kind": "code", "lang": "sh", "body": "true"}),
        )
        .unwrap(),
    );
    publish(&store, "bob", "f", &scripted);

    let filter = |change: &dyn Fn(&mut BoardFilter)| {
        let mut filter = BoardFilter::default();
        change(&mut filter);
        numbers(&store, "carol", &filter)
    };
    assert_eq!(filter(&|f| f.topic = Some("mint".into())), [5, 4, 2, 1]);
    assert_eq!(
        filter(&|f| f.topic = Some("mint/restart".into())),
        [5, 4, 2]
    );
    assert_eq!(filter(&|f| f.author = Some("alice".into())), [5, 3, 1]);
    assert_eq!(filter(&|f| f.after = Some(4)), [6, 5]);
    assert_eq!(filter(&|f| f.thread = Some(2)), [5, 4, 2]);
    assert_eq!(filter(&|f| f.kind = Some(PartKind::Code)), [6]);
    assert_eq!(filter(&|f| f.kind = Some(PartKind::Json)), [] as [u64; 0]);

    // Pages run newest first and continue below the last number shown.
    let page = |before| {
        store
            .board_headers(
                "workspace",
                BoardReader::Agent("carol"),
                "instance",
                &BoardFilter::default(),
                before,
                4,
            )
            .unwrap()
    };
    let (first, next) = page(None);
    assert_eq!(
        (first.iter().map(|h| h.post).collect::<Vec<_>>(), next),
        (vec![6, 5, 4, 3], Some(3))
    );
    let (rest, done) = page(next);
    assert_eq!(rest.iter().map(|h| h.post).collect::<Vec<_>>(), [2, 1]);
    assert!(done.is_none());
    for limit in [0, 201] {
        let error = store
            .board_headers(
                "workspace",
                BoardReader::Agent("carol"),
                "instance",
                &BoardFilter::default(),
                None,
                limit,
            )
            .unwrap_err();
        assert_eq!(code(&error), "board_page_invalid");
    }
}

#[test]
fn a_reply_needs_a_parent_its_author_can_read() {
    let store = board();
    publish(
        &store,
        "alice",
        "private",
        &post("notes", "Mine", &json!({}), None),
    );
    for parent in [1, 42] {
        let error = store
            .board_post(
                "workspace",
                "bob",
                "instance",
                &format!("reply-{parent}"),
                &post("notes", "Re", &json!({"share": true}), Some(parent)),
            )
            .unwrap_err();
        assert_eq!(code(&error), "board_reply_unknown", "{error}");
    }
    // The refused reply left nothing behind: no action, no post.
    assert_eq!(numbers(&store, "alice", &BoardFilter::default()), [1]);
    assert_eq!(
        store
            .activity("workspace", "alice", "instance", 0, 100)
            .unwrap()
            .len(),
        1
    );
    let invalid = store
        .board_post(
            "workspace",
            "bob",
            "instance",
            "bad",
            &post("Bad Topic", "Re", &json!({}), None),
        )
        .unwrap_err();
    assert_eq!(code(&invalid), "board_post_invalid");
}

#[test]
fn a_retry_returns_the_first_post_and_a_changed_post_under_the_same_id_is_refused() {
    let store = board();
    let first = post("notes", "Once", &json!({"share": true}), None);
    let (operation, header) = store
        .board_post("workspace", "alice", "instance", "once", &first)
        .unwrap();
    assert_eq!(operation.phase, OperationPhase::Succeeded);
    assert_eq!(operation.sequence, header.post);
    let (again, same) = store
        .board_post("workspace", "alice", "instance", "once", &first)
        .unwrap();
    assert_eq!((again, same), (operation, header));
    let changed = post("notes", "Twice", &json!({"share": true}), None);
    assert!(matches!(
        store
            .board_post("workspace", "alice", "instance", "once", &changed)
            .unwrap_err(),
        StoreError::IdempotencyConflict { .. }
    ));
    assert_eq!(numbers(&store, "bob", &BoardFilter::default()), [1]);
}

#[test]
fn other_agents_see_that_a_post_happened_but_not_what_it_says() {
    let store = board();
    let (operation, header) = store
        .board_post(
            "workspace",
            "alice",
            "instance",
            "secret",
            &post("notes", "Canary title", &json!({"share": true}), None),
        )
        .unwrap();
    assert_eq!(operation.kind, OperationKind::BoardPost);
    let own = store.operation("workspace", "alice", "secret").unwrap();
    assert_eq!(own.request["title"], "Canary title");
    assert!(matches!(
        store.operation("workspace", "bob", "secret").unwrap_err(),
        StoreError::NotFound { .. }
    ));
    let seen = store
        .activity("workspace", "bob", "instance", 0, 100)
        .unwrap();
    assert_eq!(
        (seen[0].kind, seen[0].principal_id.as_str()),
        (OperationKind::BoardPost, "alice")
    );
    assert!(!serde_json::to_string(&seen).unwrap().contains("Canary"));
    // Bob reads the post itself through the board, where it is shared.
    let (_, read) = store
        .board_post_read(
            "workspace",
            BoardReader::Agent("bob"),
            "instance",
            header.post,
        )
        .unwrap();
    assert_eq!(read.title, "Canary title");
}

#[test]
fn a_cell_export_holds_every_post_and_every_read_whole() {
    let store = board();
    let secret = post("notes", "Private canary", &json!({}), None);
    let (_, header) = store
        .board_post("workspace", "alice", "instance", "private", &secret)
        .unwrap();
    let read_request = json!({"tool": "board_read", "post": header.post});
    let read_result = json!({"posts": [{"post": header.post, "hash": header.hash}]});
    store
        .record_local_action(
            "workspace",
            "alice",
            &LocalAction {
                instance_id: "instance",
                id: "board-read-1",
                kind: OperationKind::BoardRead,
                capability: Capability::BoardRead,
                request: &read_request,
                result: &read_result,
            },
        )
        .unwrap();
    assert!(matches!(
        store
            .operation("workspace", "bob", "board-read-1")
            .unwrap_err(),
        StoreError::NotFound { .. }
    ));

    let export = store.cell_export("workspace", "bob", "instance").unwrap();
    let content = &export.bundle.content;
    let kinds: Vec<_> = content
        .activity
        .iter()
        .map(|action| (action.id.as_str(), action.kind))
        .collect();
    assert_eq!(
        kinds,
        [
            ("private", OperationKind::BoardPost),
            ("board-read-1", OperationKind::BoardRead)
        ]
    );
    assert_eq!(
        content.activity[0].request,
        serde_json::to_value(&secret).unwrap()
    );
    assert_eq!(content.activity[1].request, read_request);
    let encoded = serde_json::to_string(&export.bundle).unwrap();
    assert!(encoded.contains("Private canary") && encoded.contains(&header.hash));
    assert_eq!(
        header.hash,
        proofstorm_core::digest_json(&content.activity[0].request)
    );
}

fn read(store: &Store, agent: &str, id: &str, tool: &str, posts: &[&BoardHeader]) {
    let posts: Vec<BoardHeader> = posts.iter().map(|&header| header.clone()).collect();
    let (request, result) = proofstorm_core::board::read_record(tool, &json!({}), &posts);
    store
        .record_local_action(
            "workspace",
            agent,
            &LocalAction {
                instance_id: "instance",
                id,
                kind: OperationKind::BoardRead,
                capability: Capability::BoardRead,
                request: &request,
                result: &result,
            },
        )
        .unwrap();
}

/// A board with an operator and three posts: alice's own, alice's to the
/// cell, and bob's to alice.
fn operator_board() -> (Store, [BoardHeader; 3]) {
    let store = board();
    store.put_principal("operator").unwrap();
    for capability in [Capability::ActivityRead, Capability::ArtifactRead] {
        store.grant("workspace", "operator", capability).unwrap();
    }
    let mine = publish(
        &store,
        "alice",
        "mine",
        &post("notes", "Only mine", &json!({}), None),
    );
    let cell = publish(
        &store,
        "alice",
        "cell",
        &post(
            "mint/restart",
            "For everyone",
            &json!({"share": true}),
            None,
        ),
    );
    let listed = publish(
        &store,
        "bob",
        "listed",
        &post(
            "mint/swap",
            "For alice",
            &json!({"share_with": ["alice"]}),
            None,
        ),
    );
    (store, [mine, cell, listed])
}

#[test]
fn the_operator_sees_every_post_with_its_audience() {
    let (store, [mine, cell, listed]) = operator_board();
    let operator = BoardReader::Operator("operator");
    let headers = |audience: Option<Audience>| {
        store
            .board_headers(
                "workspace",
                operator,
                "instance",
                &BoardFilter {
                    audience,
                    ..BoardFilter::default()
                },
                None,
                200,
            )
            .unwrap()
            .0
            .iter()
            .map(|header| header.post)
            .collect::<Vec<_>>()
    };
    assert_eq!(headers(None), [listed.post, cell.post, mine.post]);
    assert_eq!(headers(Some(Audience::OnlyAuthor)), [mine.post]);
    assert_eq!(headers(Some(Audience::Cell)), [cell.post]);
    assert_eq!(headers(Some(Audience::Listed)), [listed.post]);
    let (header, whole) = store
        .board_post_read("workspace", operator, "instance", mine.post)
        .unwrap();
    assert_eq!((header, whole.title.as_str()), (mine, "Only mine"));

    let (total, topics) = store
        .board_topics("workspace", operator, "instance", 1000)
        .unwrap();
    let topics: Vec<_> = topics.iter().map(|t| (t.topic.as_str(), t.posts)).collect();
    assert_eq!(total, 3);
    assert_eq!(
        topics,
        [("mint/restart", 1), ("mint/swap", 1), ("notes", 1)]
    );
    let (total, topics) = store
        .board_topics("workspace", BoardReader::Agent("carol"), "instance", 1000)
        .unwrap();
    assert_eq!((total, topics.len()), (1, 1));

    // The operator's view needs what an export needs; board.read is not enough.
    store.put_principal("reader").unwrap();
    store
        .grant("workspace", "reader", Capability::BoardRead)
        .unwrap();
    assert!(
        store
            .board_topics("workspace", BoardReader::Operator("reader"), "instance", 10)
            .is_err()
    );
}

#[test]
fn the_operator_sees_which_agents_read_a_posts_parts() {
    let (store, [mine, cell, _]) = operator_board();
    // Only reads of a post's parts count; a listing names posts it never opened.
    read(&store, "bob", "read-1", "board_read", &[&cell]);
    read(&store, "carol", "read-2", "board_list", &[&cell, &mine]);
    read(&store, "alice", "read-3", "board_read", &[&cell]);
    read(&store, "bob", "read-4", "board_copy", &[&cell]);
    let mut readers: Vec<_> = store
        .board_readers("workspace", "operator", "instance", cell.post)
        .unwrap()
        .into_iter()
        .map(|reader| (reader.principal_id, reader.reads))
        .collect();
    readers.sort();
    assert_eq!(readers, [("alice".to_owned(), 1), ("bob".to_owned(), 2)]);
    assert!(
        store
            .board_readers("workspace", "operator", "instance", mine.post)
            .unwrap()
            .is_empty()
    );
    store.put_principal("reader").unwrap();
    store
        .grant("workspace", "reader", Capability::BoardRead)
        .unwrap();
    assert!(
        store
            .board_readers("workspace", "reader", "instance", cell.post)
            .is_err()
    );
}

#[test]
fn removing_a_cell_removes_its_board() {
    let store = board();
    publish(
        &store,
        "alice",
        "post",
        &post("notes", "Gone", &json!({"share_with": ["bob"]}), None),
    );
    store
        .begin_instance_close("workspace", "alice", "instance")
        .unwrap();
    let refused = store
        .board_post(
            "workspace",
            "bob",
            "instance",
            "late",
            &post("notes", "Too late", &json!({}), None),
        )
        .unwrap_err();
    assert!(refused.to_string().contains("closing"), "{refused}");
    let instance = store.instance_unchecked("workspace", "instance").unwrap();
    let _guard = store.try_lifecycle_guard().unwrap().unwrap();
    store.purge_cell(&instance).unwrap();
    let db = store.lock().unwrap();
    for table in ["board_posts", "board_audience"] {
        let rows: i64 = db
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(rows, 0, "{table}");
    }
}

#[test]
fn a_full_board_refuses_more_posts() {
    let store = board();
    publish(
        &store,
        "alice",
        "first",
        &post("notes", "First", &json!({}), None),
    );
    store
        .lock()
        .unwrap()
        .execute(
            "UPDATE board_posts SET bytes=?1",
            [i64::try_from(MAX_BOARD_BYTES).unwrap()],
        )
        .unwrap();
    let error = store
        .board_post(
            "workspace",
            "alice",
            "instance",
            "second",
            &post("notes", "Second", &json!({}), None),
        )
        .unwrap_err();
    assert_eq!(code(&error), "board_full", "{error}");
}
