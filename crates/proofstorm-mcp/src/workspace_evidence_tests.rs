use super::*;
use proofstorm_app::cell::{CaptureSummary, WorkspaceCaptureRequest};
use proofstorm_core::EvidenceBundle;
use proofstorm_core::workspace::evidence::{
    CapturedFile, TaskCapture, WorkspaceEvidence, WorkspaceEvidenceContent,
};

fn fixture() -> (
    Store,
    WorkspaceCaptureRequest,
    WorkspaceEvidence,
    CellInstance,
) {
    let store = tests::seeded_store();
    for cap in [
        Capability::ExperimentCreate,
        Capability::ExperimentRead,
        Capability::ExperimentClose,
        Capability::ComponentExecLive,
        Capability::ArtifactRead,
        Capability::CellStatus,
        Capability::CellOperate,
        Capability::CellClose,
    ] {
        store.grant("alpha", "designer", cap).unwrap();
    }
    let spec: CellSpec =
        serde_json::from_str(include_str!("../../../examples/workspace/cell.json")).unwrap();
    store
        .create_draft("alpha", "designer", "capture", &spec, "draft")
        .unwrap();
    let revision = store
        .publish("alpha", "designer", "capture", 1, "publish")
        .unwrap();
    let instance = store
        .materialize(
            "alpha",
            "designer",
            "capture-instance",
            &revision.digest,
            "materialize",
        )
        .unwrap();
    let request:WorkspaceCaptureRequest=serde_json::from_value(serde_json::json!({"name":"capture-instance","component":"scripts","request_id":"first-capture","selection":{"task_id":"miner","output_paths":["binary.dat"]}})).unwrap();
    let capture_id = request.capture_id("alpha", "designer");
    let start =
        serde_json::from_value(serde_json::json!({"task_id":"miner","script":"sleep 60"})).unwrap();
    let snapshot = TaskCapture {
        capture_id: capture_id.clone(),
        capture_request_digest: digest_json(&request),
        selection: request.selection.clone(),
        observed_at_unix: 1,
        task: serde_json::json!({"task_id":"miner","phase":"running","request_digest":digest_json(&start),"source_digest":digest_json(&serde_json::json!({}))}),
        request: start,
        files: vec![CapturedFile::from_bytes(
            "output/binary.dat".into(),
            0,
            &[0, 255, 128],
        )],
    };
    let evidence=WorkspaceEvidence::new(WorkspaceEvidenceContent{capture_id,principal_id:"designer".into(),instance_id:instance.id.clone(),instance_key:instance.instance_key.clone(),revision_digest:revision.digest,component:"scripts".into(),workspace_pod_uid:"pod".into(),snapshot,controller_observed_at_unix:2,controller_actions:vec![serde_json::json!({"action_id":"partition","status":{"phase":"Succeeded","artifact":{"cleanup_verified":true}}})]}).unwrap();
    (store, request, evidence, instance)
}

/// Record `evidence` for `request` the way the app does: the request is the
/// action's request and the summary its result.
fn record(
    store: &Store,
    request: &WorkspaceCaptureRequest,
    evidence: &WorkspaceEvidence,
) -> Result<proofstorm_store::RecordedCapture, StoreError> {
    store.record_workspace_capture(
        "alpha",
        "designer",
        &serde_json::to_value(request).unwrap(),
        &serde_json::to_value(CaptureSummary::from(evidence)).unwrap(),
        evidence,
    )
}

fn lookup(
    store: &Store,
    evidence: &WorkspaceEvidence,
) -> Result<Option<proofstorm_store::RecordedCapture>, StoreError> {
    store.workspace_capture(
        "alpha",
        "designer",
        &evidence.content.capture_id,
        &evidence.content.snapshot.capture_request_digest,
    )
}

#[tokio::test]
async fn a_capture_is_an_action_exported_offline_with_binary_bodies_and_exact_retry_identity() {
    let (store, request, evidence, instance) = fixture();
    let (action, stored) = record(&store, &request, &evidence).unwrap();
    assert_eq!(stored, evidence);
    assert_eq!(action.id, evidence.content.capture_id);
    assert_eq!(action.kind, OperationKind::WorkspaceCapture);
    assert_eq!(action.phase, OperationPhase::Succeeded);
    assert_eq!(action.principal_id, "designer");
    let mut later = evidence.content.clone();
    later.controller_observed_at_unix = 999;
    assert_eq!(
        record(&store, &request, &WorkspaceEvidence::new(later).unwrap()).unwrap(),
        (action.clone(), evidence.clone()),
        "a retry returns the first capture"
    );
    let gateway = ProofstormMcp::new(store.clone(), "alpha", "designer")
        .unwrap()
        .offline();
    let receipt = gateway
        .proofstorm_workspace_capture(Parameters(request.clone()))
        .await
        .unwrap()
        .0;
    assert_eq!(receipt.sequence, action.sequence);
    assert_eq!(receipt.capture, CaptureSummary::from(&evidence));
    let export = store
        .cell_export("alpha", "designer", &instance.id)
        .unwrap();
    assert!(export.still_running.is_empty());
    let bundle = export.bundle;
    assert_eq!(bundle.content.workspace_captures, vec![evidence.clone()]);
    assert_eq!(bundle.content.revisions.len(), 1);
    assert_eq!(
        bundle
            .content
            .activity
            .iter()
            .map(|recorded| (recorded.id.as_str(), recorded.sequence))
            .collect::<Vec<_>>(),
        [(action.id.as_str(), action.sequence)]
    );
    assert_eq!(
        bundle.content.artifacts[0].artifact.content,
        serde_json::to_value(&receipt.capture).unwrap()
    );
    assert_eq!(
        store
            .cell_export("alpha", "designer", &instance.id)
            .unwrap()
            .bundle,
        bundle,
        "a repeated export is byte-for-byte the same"
    );
    let encoded = serde_json::to_vec(&bundle).unwrap();
    let guard = store.try_lifecycle_guard().unwrap().unwrap();
    store.purge_cell(&instance).unwrap();
    drop(guard);
    assert!(
        lookup(&store, &evidence).unwrap().is_none(),
        "removal purges the capture with its action"
    );
    let downloaded: EvidenceBundle = serde_json::from_slice(&encoded).unwrap();
    let retained = &downloaded.content.workspace_captures[0];
    retained.validate().unwrap();
    assert_eq!(
        retained.content.snapshot.files[0].bytes().unwrap(),
        [0, 255, 128]
    );
    assert_eq!(downloaded.digest, digest_json(&downloaded.content));
}

#[test]
fn capture_admission_refuses_corruption_other_cells_changed_revisions_and_closing_cells() {
    let (store, request, evidence, _) = fixture();
    let refused = |changed: WorkspaceEvidenceContent| {
        let changed = WorkspaceEvidence::new(changed).unwrap();
        assert!(record(&store, &request, &changed).is_err());
        assert!(
            lookup(&store, &changed).unwrap().is_none(),
            "a refused capture records neither its action nor its content"
        );
    };
    let mut corrupt = evidence.clone();
    corrupt.content.snapshot.files[0].content_base64 = "changed".into();
    assert!(record(&store, &request, &corrupt).is_err());
    let mut other_cell = evidence.content.clone();
    other_cell.instance_key = "another-cell".into();
    refused(other_cell);
    let mut old_revision = evidence.content.clone();
    old_revision.revision_digest = digest_json(&"older revision");
    refused(old_revision);

    record(&store, &request, &evidence).unwrap();
    let mut changed = evidence.content.clone();
    changed.snapshot.capture_request_digest = digest_json(&"different request");
    assert!(matches!(
        record(&store, &request, &WorkspaceEvidence::new(changed).unwrap()),
        Err(StoreError::IdempotencyConflict { .. })
    ));

    let instance = &evidence.content.instance_id;
    store
        .begin_instance_close("alpha", "designer", instance)
        .unwrap();
    let mut late = evidence.content.clone();
    late.capture_id = "late".into();
    late.snapshot.capture_id = "late".into();
    late.snapshot.capture_request_digest = digest_json(&"late-request");
    refused(late);

    assert_eq!(
        lookup(&store, &evidence).unwrap().map(|(_, stored)| stored),
        Some(evidence.clone())
    );
    store
        .revoke("alpha", "designer", Capability::ArtifactRead)
        .unwrap();
    assert!(lookup(&store, &evidence).is_err());
}
