use super::*;

#[tokio::test]
async fn edit_preparation_resumes_existing_publication_receipts_and_rechecks_permissions() {
    let store = Store::memory().unwrap();
    seed(&store);
    let cluster = Arc::new(Mutex::new(Cluster::default()));
    let cells = service(store.clone(), cluster.clone());
    let handle = cells.up("prepare-edit", &spec()).await.unwrap().cell;
    let mut desired = spec();
    desired.components[0]
        .config
        .insert("txindex".into(), json!(false));
    let id = format!(
        "edit-{}",
        &proofstorm_core::digest_json(&(
            &handle.instance_id,
            1_u64,
            &desired,
            true,
            Vec::<String>::new()
        ))[7..39]
    );

    // Seed the exact stage receipts used before shared preparation. An interruption
    // after publication must resume this revision even if the draft later changes.
    store
        .create_draft("local", "developer", &id, &desired, &format!("{id}:draft"))
        .unwrap();
    let published = store
        .publish("local", "developer", &id, 1, &format!("{id}:publish"))
        .unwrap();
    store
        .edit_draft("local", "developer", &id, 1, &spec(), "later-draft-edit")
        .unwrap();
    let request_count = cluster.lock().unwrap().requests.len();
    store
        .revoke("local", "developer", Capability::CellPublish)
        .unwrap();
    let denied = cells
        .plan_edit("prepare-edit", &desired, true, &[])
        .unwrap_err();
    assert_eq!(denied.details.unwrap()["code"], "access_denied");
    assert!(
        store
            .update_plan("local", "developer", &id)
            .unwrap()
            .is_none()
    );

    store
        .grant("local", "developer", Capability::CellPublish)
        .unwrap();
    let plan = cells
        .plan_edit("prepare-edit", &desired, true, &[])
        .unwrap();
    assert_eq!(plan.target_revision, published.digest);
    assert_eq!(plan.target.instance_id, handle.instance_id);
    assert_eq!(plan.target.expected_generation, 1);
    assert!(plan.target.delete_data);
    assert_eq!(
        store.update_plan("local", "developer", &id).unwrap(),
        Some(plan)
    );
    assert_eq!(
        store.read_draft("local", "developer", &id).unwrap().version,
        2
    );
    assert_eq!(
        store
            .instance("local", "developer", &handle.instance_id)
            .unwrap()
            .generation,
        1
    );
    assert_eq!(cluster.lock().unwrap().requests.len(), request_count);
}

#[tokio::test]
async fn a_new_cell_preview_checks_like_up_and_saves_nothing() {
    let store = Store::memory().unwrap();
    seed(&store);
    let cluster = Arc::new(Mutex::new(Cluster::default()));
    let cells = service(store.clone(), cluster.clone());
    assert!(cells.is_new("fresh").unwrap());
    let preview = cells.preview_new("fresh", &spec()).unwrap();
    assert_eq!(preview.new_cell, "fresh");
    assert_eq!(preview.components.len(), 1);
    assert_eq!(preview.components[0].id, "chain");
    assert!(!preview.components[0].details.resolved_version.is_empty());
    // Nothing runs yet, so no version is confirmed.
    assert_eq!(preview.components[0].details.observed_version, None);
    assert!(cluster.lock().unwrap().requests.is_empty());
    assert!(cells.is_new("fresh").unwrap());

    // What `up` refuses, a preview refuses.
    let mut unknown = spec();
    unknown.components[0].version = Some("0.0.1".into());
    let refused = cells.preview_new("fresh", &unknown).unwrap_err();
    assert_eq!(refused.details.unwrap()["code"], "cell_invalid");
    assert!(cells.up("fresh", &unknown).await.is_err());
    assert!(cells.preview_new("Not A Name", &spec()).is_err());

    // The same cell is then created as previewed, and later previews are edits.
    let view = cells.up("fresh", &spec()).await.unwrap();
    assert!(!cells.is_new("fresh").unwrap());
    let builds = cells.component_builds(&view).unwrap();
    assert_eq!(
        builds[0].details.resolved_version,
        preview.components[0].details.resolved_version
    );
}

#[tokio::test]
async fn a_component_report_names_its_build_and_carries_the_catalogs_notes() {
    let store = Store::memory().unwrap();
    seed(&store);
    let cells = service(store, Arc::new(Mutex::new(Cluster::default())));
    cells.up("report", &spec()).await.unwrap();
    let report = cells.component_report("report", "chain").await.unwrap();
    assert_eq!(report.component.implementation, "bitcoin-core");
    assert!(
        report
            .usage_notes
            .iter()
            .any(|note| note.contains("bitcoin-cli")),
        "{:?}",
        report.usage_notes
    );
    let missing = cells.component_report("report", "mint").await.unwrap_err();
    assert!(missing.message.contains("its components are chain"));
}
