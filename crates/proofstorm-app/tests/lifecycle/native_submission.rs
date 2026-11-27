use super::*;
use proofstorm_app::cell::NativeExecutionRequest;
use proofstorm_core::OperationKind;

pub(super) fn request(
    instance: &str,
    component: &str,
    command: NativeCommand,
    id: &str,
) -> NativeExecutionRequest {
    NativeExecutionRequest {
        instance_id: instance.into(),
        experiment_id: String::new(),
        session_id: String::new(),
        operation_id: id.into(),
        idempotency_key: id.into(),
        component: component.into(),
        script: command.script,
        argv: command.argv,
        timeout_seconds: command.timeout_seconds,
        output: command.output,
        whisper: command.whisper,
        stdin: command.stdin,
    }
}

#[tokio::test]
async fn both_legacy_request_shapes_resume_without_changing_identity() {
    let store = Store::memory().unwrap();
    seed(&store);
    let cluster = Arc::new(Mutex::new(Cluster::default()));
    let cells = service(store.clone(), cluster.clone());
    let cell = cells.up("demo", &spec()).await.unwrap().cell;
    store
        .create_experiment(
            "local",
            "developer",
            "explicit-run",
            &cell.instance_id,
            "run",
        )
        .unwrap();
    for (id, run) in [
        ("application", ""),
        ("mcp-implicit", ""),
        ("mcp-explicit", "explicit-run"),
    ] {
        // These are the two persisted shapes from before the shared submitter.
        // Do not derive the expected payload from the new request serialization.
        let payload = if id == "application" {
            json!({"component":"chain","script":"","argv":["bitcoin-cli","-help"],"timeout_seconds":10,"output":{"mode":"private","fields":[]}})
        } else {
            json!({"name":cell.instance_id,"run_id":run,"request_id":id,"component":"chain","script":"","argv":["bitcoin-cli","-help"],"timeout_seconds":10,"output":{"mode":"private","fields":[]}})
        };
        let previous = store
            .create_operation(
                "local",
                "developer",
                &cell.instance_id,
                run,
                "",
                id,
                OperationKind::ComponentExecLive,
                &payload,
                id,
                Capability::ComponentExecLive,
            )
            .unwrap();
        let mut explicit = request(&cell.instance_id, "chain", command(), id);
        explicit.experiment_id = run.into();
        let submitted = if id == "application" {
            cells.exec("demo", "chain", command(), id).await.unwrap()
        } else {
            // MCP native submission needs no general artifact-reading authority.
            store
                .revoke("local", "developer", Capability::ArtifactRead)
                .unwrap();
            let result = cells.execute_native(explicit.clone()).await.unwrap();
            store
                .grant("local", "developer", Capability::ArtifactRead)
                .unwrap();
            result
        };
        assert_eq!(submitted.phase, OperationPhase::Running);
        assert_eq!(submitted.request, previous.request);
        assert_eq!(submitted.request_digest, previous.request_digest);
        assert_eq!(submitted.resource_name, previous.resource_name);
        assert_eq!(submitted.session_id, previous.session_id);
        assert_eq!(submitted.experiment_id, previous.experiment_id);
        let terminal = store
            .record_operation_result(
                "local",
                id,
                OperationPhase::Succeeded,
                json!({"exit_code":0,"cleanup_verified":true}),
            )
            .unwrap();
        let requests_before = cluster.lock().unwrap().requests.len();
        let replay = if id == "application" {
            cells.exec("demo", "chain", command(), id).await.unwrap()
        } else {
            cells.execute_native(explicit.clone()).await.unwrap()
        };
        assert_eq!(replay, terminal);
        assert_eq!(cluster.lock().unwrap().requests.len(), requests_before);
        explicit.argv.push("changed".into());
        assert!(cells.execute_native(explicit).await.is_err());
        assert_eq!(cluster.lock().unwrap().requests.len(), requests_before);
    }
}
