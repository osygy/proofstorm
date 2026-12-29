//! The live view, and the quick read after an action.
use super::*;
use std::time::Duration;

struct Served {
    url: String,
    client: reqwest::Client,
    server: tokio::task::JoinHandle<Result<(), proofstorm_app::Error>>,
}
impl Served {
    async fn new(cells: Cells) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        Self {
            url: format!("http://{}", listener.local_addr().unwrap()),
            client: reqwest::Client::new(),
            server: tokio::spawn(proofstorm_app::http::serve_listener(cells, listener)),
        }
    }
    async fn get(&self, path: &str) -> (u16, String) {
        let response = self
            .client
            .get(format!("{}{path}", self.url))
            .send()
            .await
            .unwrap();
        (response.status().as_u16(), response.text().await.unwrap())
    }
}
impl Drop for Served {
    fn drop(&mut self) {
        self.server.abort();
    }
}

fn finish(cells: &Cells, id: &str) {
    cells
        .store
        .record_operation_result(
            "local",
            id,
            OperationPhase::Succeeded,
            json!({"exit_code":3,"private":"SECRET-IN-ARTIFACT"}),
        )
        .unwrap();
}

#[tokio::test]
async fn live_reads_are_scoped_bounded_passive_and_credential_free() {
    let store = Store::memory().unwrap();
    seed(&store);
    let cluster = Arc::new(Mutex::new(Cluster::default()));
    let cells = service(store.clone(), cluster.clone());
    let cell = cells.up("demo", &spec()).await.unwrap().cell;
    let mut secret = command();
    secret.argv.push("SECRET-IN-ARGV".into());
    cells.exec("demo", "chain", secret, "done").await.unwrap();
    finish(&cells, "done");
    cells
        .exec("demo", "chain", command(), "unfinished")
        .await
        .unwrap();
    let served = Served::new(observer(&cells)).await;
    let path = format!("/v1/live?instance_id={}", cell.instance_id);
    let (status, body) = served.get(&path).await;
    assert_eq!(status, 200);
    for secret in ["SECRET", "\"argv\"", "\"config\"", "\"request\""] {
        assert!(!body.contains(secret), "leaked {secret}");
    }
    let view: proofstorm_app::environment::LiveView = serde_json::from_str(&body).unwrap();
    assert!(!view.truncated && view.moves.is_empty());
    let mut seen = view
        .activity
        .iter()
        .map(|a| (a.id.as_str(), a.native_exit_code, a.components.clone()))
        .collect::<Vec<_>>();
    seen.sort();
    assert_eq!(
        seen,
        [
            ("done", Some(3), vec!["chain".to_owned()]),
            ("unfinished", None, vec!["chain".to_owned()])
        ]
    );
    // Later on, only what is still unfinished.
    let later = view.now_ms / 1000 + 5;
    let (_, body) = served.get(&format!("{path}&since={later}")).await;
    let view: proofstorm_app::environment::LiveView = serde_json::from_str(&body).unwrap();
    assert_eq!(view.activity.len(), 1);
    assert_eq!(view.activity[0].id, "unfinished");

    for (query, expected) in [
        ("/v1/live".to_owned(), 400),
        (format!("{path}&since=soon"), 400),
        (format!("{path}&unknown=true"), 400),
        ("/v1/live?instance_id=missing".to_owned(), 404),
    ] {
        assert_eq!(served.get(&query).await.0, expected, "{query}");
    }
    assert!(
        cluster
            .lock()
            .unwrap()
            .requests
            .iter()
            .all(|(_, path)| !path.ends_with("/exec")),
        "a viewer without exec permission ran a reader"
    );
    store.replace_grants("local", "viewer", []).unwrap();
    assert_eq!(served.get(&path).await.0, 403);
}

#[tokio::test]
async fn live_reads_say_when_they_leave_actions_out() {
    let store = Store::memory().unwrap();
    seed(&store);
    let cells = service(store.clone(), Arc::new(Mutex::new(Cluster::default())));
    let cell = cells.up("demo", &spec()).await.unwrap().cell;
    for n in 0..4 {
        cells
            .exec("demo", "chain", command(), &format!("op-{n}"))
            .await
            .unwrap();
    }
    let read = |limit| {
        store
            .activity_since("local", "developer", &cell.instance_id, 0, limit)
            .unwrap()
    };
    let (all, truncated) = read(4);
    assert_eq!((all.len(), truncated), (4, false));
    let (newest, truncated) = read(3);
    assert_eq!((newest.len(), truncated), (3, true));
    assert_eq!(newest[0].id, all[0].id);
}

/// Two chains whose pods are ready to be read. Reads fail in this cluster,
/// but it records which pods they went to.
async fn two_chains(cluster: &Arc<Mutex<Cluster>>, cells: &Cells) -> String {
    let mut spec = spec();
    let mut second = spec.components[0].clone();
    second.id = "chain-two".into();
    spec.components.push(second);
    let cell = cells.up("demo", &spec).await.unwrap().cell;
    let instance = cells
        .store
        .instance("local", "developer", &cell.instance_id)
        .unwrap();
    let revision = cells
        .store
        .revision("local", "developer", &instance.revision_digest)
        .unwrap();
    let pods = ["chain", "chain-two"].map(|id| {
        let entry = revision
            .lock
            .entries
            .iter()
            .find(|entry| entry.component_id == id)
            .unwrap();
        json!({
            "metadata":{"name":format!("{id}-0"),"labels":{"proofstorm.dev/component":id,"proofstorm.dev/instance":instance.instance_key},
                "annotations":{proofstorm_kube::ROLLOUT_DIGEST_ANNOTATION:entry.rollout_digest}},
            "spec":{"containers":[{"name":"component"}]},
            "status":{"containerStatuses":[{"name":"component","image":"chain","imageID":"chain","ready":true,"restartCount":0,"state":{"running":{}}}]}
        })
    });
    let namespace = proofstorm_kube::instance_namespace(&instance.instance_key);
    cluster.lock().unwrap().objects.insert(
        format!("/api/v1/namespaces/{namespace}/pods"),
        json!({"apiVersion":"v1","kind":"PodList","metadata":{},"items":pods}),
    );
    cell.instance_id
}

#[tokio::test]
async fn a_finished_action_is_read_at_once_only_while_a_page_is_open() {
    let store = Store::memory().unwrap();
    seed(&store);
    let cluster = Arc::new(Mutex::new(Cluster::default()));
    let cells = service(store, cluster.clone());
    two_chains(&cluster, &cells).await;
    for id in ["unwatched", "op"] {
        cells.exec("demo", "chain", command(), id).await.unwrap();
    }
    let served = Served::new(cells.clone()).await;
    let read = |cluster: &Arc<Mutex<Cluster>>, from: usize| {
        cluster.lock().unwrap().requests[from..]
            .iter()
            .filter(|(_, path)| path.ends_with("/exec"))
            .map(|(_, path)| path.rsplit('/').nth(1).unwrap().to_owned())
            .collect::<std::collections::BTreeSet<_>>()
    };
    let settle = async |from: usize| {
        loop {
            if !read(&cluster, from).is_empty() {
                // Both commands of one read, and any stray one.
                tokio::time::sleep(Duration::from_millis(200)).await;
                return read(&cluster, from);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let sweep = tokio::time::timeout(Duration::from_secs(4), settle(0))
        .await
        .expect("no sweep");
    assert_eq!(sweep.len(), 2);
    // With no page open, the change waits for the next sweep.
    let from = cluster.lock().unwrap().requests.len();
    finish(&cells, "unwatched");
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    assert!(read(&cluster, from).is_empty());
    let mut stream = served
        .client
        .get(format!("{}/v1/events", served.url))
        .send()
        .await
        .unwrap();
    let from = cluster.lock().unwrap().requests.len();
    finish(&cells, "op");
    // Well before the next sweep, five seconds after the last.
    let quick = tokio::time::timeout(Duration::from_secs(3), settle(from))
        .await
        .expect("no quick read after the action finished");
    assert_eq!(quick.into_iter().collect::<Vec<_>>(), ["chain-0"]);
    tokio::time::timeout(Duration::from_secs(3), async {
        let mut received = String::new();
        while !received.contains("event: activity") {
            received.push_str(&String::from_utf8_lossy(
                &stream.chunk().await.unwrap().unwrap(),
            ));
        }
    })
    .await
    .expect("the journal change was not announced");
}
