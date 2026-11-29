use super::component_reference::component_image_any;
use proofstorm_core::{
    API_VERSION, CellPolicy, CellSpec, ComponentKind, ComponentSpec, PublishedRevision,
    default_catalog, digest_json,
};
use std::collections::BTreeMap;

fn component_reference_revision() -> PublishedRevision {
    let catalog = default_catalog();
    let component = |id: &str, implementation: &str| {
        let entry = catalog
            .entries
            .iter()
            .find(|entry| entry.id == implementation)
            .expect("fixture implementation");
        ComponentSpec {
            resources: None,
            id: id.into(),
            kind: entry.kind,
            implementation: entry.id.clone(),
            version: Some(entry.version.clone()),
            config_version: entry.config_version.clone(),
            control: entry.allowed_control[0],
            config: BTreeMap::new(),
        }
    };
    let authored = CellSpec {
        api_version: API_VERSION.into(),
        name: "component-references".into(),
        components: vec![
            component("wallet-b", "nutshell-wallet"),
            component("chain", "bitcoin-core"),
            component("wallet-a", "nutshell-wallet"),
        ],
        links: vec![],
        policy: CellPolicy::default(),
    };
    let cell = proofstorm_core::resolve_effective_cell(&authored, catalog)
        .expect("effective component fixture");
    let lock = proofstorm_core::resolve_lock(&cell, catalog).expect("locked component fixture");
    PublishedRevision {
        workspace_id: "alpha".into(),
        digest: digest_json(&(&cell, &lock)),
        cell,
        lock,
    }
}

#[test]
fn component_references_return_typed_recovery_alternatives() {
    let revision = component_reference_revision();
    let expected_image = default_catalog()
        .entries
        .iter()
        .find(|entry| entry.id == "nutshell-wallet")
        .expect("wallet catalog entry")
        .image
        .clone();
    assert_eq!(
        component_image_any(&revision, "wallet-a", ComponentKind::Wallet)
            .expect("known typed component"),
        expected_image
    );

    let unknown = component_image_any(&revision, "invented-wallet", ComponentKind::Wallet)
        .expect_err("unknown component must fail closed");
    let unknown_data = unknown.details.expect("structured unknown-ID error");
    assert_eq!(unknown_data["code"], "component_id_unknown");
    assert_eq!(unknown_data["requested_id"], "invented-wallet");
    assert_eq!(unknown_data["expected_kind"], "wallet");
    assert_eq!(
        unknown_data["valid_component_ids"],
        serde_json::json!(["wallet-a", "wallet-b"])
    );

    let wrong_kind = component_image_any(&revision, "chain", ComponentKind::Wallet)
        .expect_err("wrong component kind must fail closed");
    let wrong_kind_data = wrong_kind.details.expect("structured kind error");
    assert_eq!(wrong_kind_data["code"], "component_kind_mismatch");
    assert_eq!(wrong_kind_data["actual_kind"], "bitcoin");
    assert_eq!(wrong_kind_data["expected_kind"], "wallet");
    assert_eq!(
        wrong_kind_data["valid_component_ids"],
        serde_json::json!(["wallet-a", "wallet-b"])
    );
}
