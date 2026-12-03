use super::*;
use proofstorm_core::board::{Audience, BoardPost};

fn post(store: &Store, agent: &str, instance: &str, value: Value) -> u64 {
    let post: BoardPost = serde_json::from_value(value).unwrap();
    let id = format!("{agent}-{}", post.topic.len() + post.title.len());
    store
        .board_post("local", agent, instance, &id, &post)
        .unwrap()
        .1
        .post
}

/// A served cell whose board holds alice's private post, her post to bob
/// (read once by bob) and bob's reply to the whole cell.
struct Served {
    address: std::net::SocketAddr,
    instance: String,
    posts: [u64; 3],
    server: tokio::task::JoinHandle<Result<(), proofstorm_app::Error>>,
}

impl Served {
    async fn get(&self, path: &str) -> (u16, Value) {
        let response = reqwest::get(format!("http://{}{path}", self.address))
            .await
            .unwrap();
        let status = response.status().as_u16();
        (status, response.json::<Value>().await.unwrap())
    }
}

async fn serve_board() -> Served {
    let store = Store::memory().unwrap();
    seed(&store);
    for agent in ["alice", "bob"] {
        store.put_principal(agent).unwrap();
        for capability in [
            Capability::CellOperate,
            Capability::BoardPost,
            Capability::BoardRead,
        ] {
            store.grant("local", agent, capability).unwrap();
        }
    }
    let cells = service(store.clone(), Arc::new(Mutex::new(Cluster::default())));
    let instance = cells.up("demo", &spec()).await.unwrap().cell.instance_id;
    let private = post(
        &store,
        "alice",
        &instance,
        json!({"topic": "notes", "title": "Scratch", "parts": [{"name": "note", "kind": "text", "body": "fee reserve"}]}),
    );
    let shared = post(
        &store,
        "alice",
        &instance,
        json!({"topic": "mint/restart-swap", "title": "Swap accepted after restart", "share_with": ["bob"],
               "parts": [{"name": "repro", "kind": "code", "lang": "sh", "body": "cdk-cli balance"},
                         {"name": "receipt", "kind": "json", "body": {"amount": 700}}]}),
    );
    let reply = post(
        &store,
        "bob",
        &instance,
        json!({"topic": "mint/restart-swap", "title": "Reproduced", "share": true, "reply_to": shared,
               "parts": [{"name": "note", "kind": "text", "body": "Same on my wallet"}]}),
    );
    let read = store
        .board_post_read(
            "local",
            proofstorm_store::BoardReader::Agent("bob"),
            &instance,
            shared,
        )
        .unwrap()
        .0;
    let (request, result) =
        proofstorm_core::board::read_record("board_read", &json!({"post": shared}), &[read]);
    store
        .record_local_action(
            "local",
            "bob",
            &proofstorm_store::LocalAction {
                instance_id: &instance,
                id: "bob-read",
                kind: proofstorm_core::OperationKind::BoardRead,
                capability: Capability::BoardRead,
                request: &request,
                result: &result,
            },
        )
        .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    Served {
        address,
        instance,
        posts: [private, shared, reply],
        server: tokio::spawn(proofstorm_app::http::serve_listener(cells, listener)),
    }
}

fn numbers(view: &Value) -> Vec<u64> {
    view["posts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|post| post["post"].as_u64().unwrap())
        .collect()
}

#[tokio::test]
async fn the_gui_lists_every_post_with_its_audience() {
    let served = serve_board().await;
    let [private, shared, reply] = served.posts;
    let board = format!("/v1/board?instance_id={}", served.instance);
    let (status, view) = served.get(&board).await;
    assert_eq!(status, 200, "{view}");
    assert_eq!(numbers(&view), [reply, shared, private]);
    assert_eq!(view["total"], 3);
    assert_eq!(
        view["topics"],
        json!([{"topic": "mint/restart-swap", "posts": 2}, {"topic": "notes", "posts": 1}])
    );
    assert_eq!(view["posts"][2]["audience"], Audience::OnlyAuthor.as_str());
    assert_eq!(view["posts"][1]["share_with"], json!(["bob"]));
    for (query, expected) in [
        ("topic=mint", vec![reply, shared]),
        ("audience=only_author", vec![private]),
        ("audience=cell", vec![reply]),
        ("query=CDK-CLI", vec![shared]),
        ("query=bob", vec![reply]),
        ("query=wallet&topic=notes", vec![]),
        ("limit=1", vec![reply]),
        (&format!("before={reply}"), vec![shared, private]),
    ] {
        let (status, page) = served.get(&format!("{board}&{query}")).await;
        assert_eq!((status, numbers(&page)), (200, expected), "{query}");
    }
    let (_, first) = served.get(&format!("{board}&limit=1")).await;
    assert_eq!(first["next_before"], reply);
    served.server.abort();
}

#[tokio::test]
async fn the_gui_reads_a_post_its_thread_and_who_read_it() {
    let served = serve_board().await;
    let [_, shared, reply] = served.posts;
    let instance = &served.instance;
    let (status, read) = served
        .get(&format!(
            "/v1/board/post?instance_id={instance}&post={shared}"
        ))
        .await;
    assert_eq!(status, 200, "{read}");
    assert_eq!(read["parts"][1]["body"], json!({"amount": 700}));
    let thread: Vec<u64> = read["thread"]
        .as_array()
        .unwrap()
        .iter()
        .map(|post| post["post"].as_u64().unwrap())
        .collect();
    assert_eq!(thread, [shared, reply]);
    assert_eq!(read["read_by"][0]["principal_id"], "bob");
    assert_eq!(read["read_by"][0]["reads"], 1);
    for (path, code) in [
        (
            format!("/v1/board/post?instance_id={instance}&post=999"),
            404,
        ),
        (format!("/v1/board?instance_id={instance}&limit=0"), 400),
        (
            format!("/v1/board?instance_id={instance}&topic=Bad%20Topic"),
            400,
        ),
        (
            format!("/v1/board?instance_id={instance}&audience=everyone"),
            400,
        ),
        ("/v1/board?instance_id=missing".to_owned(), 404),
    ] {
        assert_eq!(served.get(&path).await.0, code, "{path}");
    }
    served.server.abort();
}
