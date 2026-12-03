use super::*;

fn resource(name: &str) -> Value {
    json!({"name":name,"owner":null,"cluster":"","created":"original","driver":"local"})
}

fn container(name: &str, owner: Option<&str>, cluster: &str) -> Value {
    json!({"name":name,"owner":owner,"cluster":cluster,"running":true,"restarting":false,"started":"original","restarts":1,"mounts":[],"networks":{}})
}

/// A Proofstorm installation already running (like the dev runtime), beside
/// another project's containers, network and volume.
fn inventory() -> Value {
    let owned = |name: &str| json!({"name":name,"owner":"live","cluster":"proofstorm-live","created":"original","driver":"local"});
    json!({"format_version":2,
        "containers":{
            "live":container("/k3d-proofstorm-live-server", Some("live"), "proofstorm-live"),
            "orchard":container("/orchard", None, "")},
        "networks":{"live-net":owned("k3d-proofstorm-live"),"orchard-net":resource("orchard-net")},
        "volumes":{"live-volume":owned("k3d-proofstorm-live-images"),"orchard-data":resource("orchard-data")},
        "configuration_sha256":{"config":"original"}})
}

#[test]
fn other_projects_can_restart_rebuild_or_vanish_and_are_only_reported() {
    let before = inventory();
    let mut after = before.clone();
    after["containers"]["orchard"]["restarts"] = json!(2);
    after["containers"]["orchard"]["started"] = json!("later");
    after["containers"]["new"] = container("/orchard-wallet", None, "");
    after["networks"]
        .as_object_mut()
        .unwrap()
        .remove("orchard-net");
    after["volumes"]["orchard-data"]["created"] = json!("recreated");
    let retained = after.clone();
    assert_eq!(
        verify_run(&before, &after, &json!({})).unwrap(),
        json!({
        "containers":{"added":1,"removed":0,"changed":1},
        "networks":{"added":0,"removed":1,"changed":0},
        "volumes":{"added":0,"removed":0,"changed":1}})
    );
    assert_eq!(after, retained);
    assert!(verify_with_exclusions(&before, &after, &json!({})).is_err());
    // The same activity while collecting the baseline is allowed too.
    exclusions(&before, &after, None).unwrap();
    assert_eq!(verify_run(&before, &before, &json!({})).unwrap(), json!({}));
}

#[test]
fn proofstorm_resources_and_checked_files_stay_strict() {
    let before = inventory();
    for pointer in [
        "/containers/live/running",
        "/containers/live/mounts",
        "/containers/live/networks",
        "/containers/live/owner",
        "/networks/live-net/owner",
        "/networks/live-net/created",
        "/volumes/live-volume/created",
        "/configuration_sha256/config",
    ] {
        let mut after = before.clone();
        after["containers"]["new"] = resource("unrelated");
        *after.pointer_mut(pointer).unwrap() = json!("changed");
        assert!(
            verify_run(&before, &after, &json!({})).is_err(),
            "{pointer}"
        );
    }
    for (kind, id) in [
        ("containers", "live"),
        ("networks", "live-net"),
        ("volumes", "live-volume"),
    ] {
        let mut after = before.clone();
        let original = after[kind].as_object_mut().unwrap().remove(id).unwrap();
        assert!(verify_run(&before, &after, &json!({})).is_err());
        after[kind]["replacement"] = original;
        assert!(verify_run(&before, &after, &json!({})).is_err());
    }
    // Dropping the label or the reserved name never turns a Proofstorm
    // resource into another project's.
    let mut after = before.clone();
    after["containers"]["live"] = container("/renamed", None, "");
    assert!(verify_run(&before, &after, &json!({})).is_err());
}

#[test]
fn installation_labels_and_current_or_legacy_helpers_block_exemption() {
    let before = inventory();
    for kind in ["containers", "networks", "volumes"] {
        for (key, value) in [
            ("owner", "any-installation"),
            ("cluster", "proofstorm-12345678"),
            ("cluster", "pst-legacy"),
            ("name", "/k3d-proofstorm-12345678-tools"),
            ("name", "k3d-pst-legacy-images"),
        ] {
            let mut after = before.clone();
            after[kind]["private-new-id"] = resource("unrelated-name");
            after[kind]["private-new-id"][key] = json!(value);
            let error = verify_run(&before, &after, &json!({}))
                .unwrap_err()
                .to_string();
            assert!(!error.contains("private-new-id"));
        }
    }
}

#[test]
fn missing_or_invalid_ownership_cannot_mean_unrelated() {
    let before = inventory();
    for field in ["name", "owner", "cluster"] {
        for value in [None, Some(json!(42))] {
            let mut after = before.clone();
            let mut new = resource("other");
            if let Some(value) = value {
                new[field] = value;
            } else {
                new.as_object_mut().unwrap().remove(field);
            }
            after["containers"]["new"] = new;
            assert!(verify_run(&before, &after, &json!({})).is_err());
        }
    }
}

#[test]
fn lifecycle_exclusions_still_require_prior_observation() {
    let first = inventory();
    let mut before = first.clone();
    before["containers"]["live"]["restarts"] = json!(2);
    let excluded = exclusions(&first, &before, None).unwrap();
    let mut after = before.clone();
    after["containers"]["live"]["restarts"] = json!(3);
    after["volumes"]["new"] = resource("other-volume");
    assert!(verify_run(&before, &after, &json!({})).is_err());
    verify_run(&before, &after, &excluded).unwrap();
    after["containers"]["live"]["running"] = json!(false);
    assert!(verify_run(&before, &after, &excluded).is_err());
}

#[test]
fn only_proofstorm_containers_hold_up_the_baseline() {
    let mut first = inventory();
    first["containers"]["orchard"]["restarting"] = json!(true);
    assert!(!awaiting_restart(&first, &first));
    first["containers"]["live"]["restarting"] = json!(true);
    assert!(awaiting_restart(&first, &first));
}

#[test]
fn older_inventories_remain_strict_and_cannot_claim_the_new_policy() {
    let old = json!({"containers":{},"networks":[],"volumes":[],"configuration_sha256":{}});
    verify_with_exclusions(&old, &old, &json!({})).unwrap();
    assert!(verify_run(&old, &old, &json!({})).is_err());
    assert!(verify_run(&inventory(), &old, &json!({})).is_err());
    let mut changed = old.clone();
    changed["containers"]["new"] = resource("unrelated");
    assert!(exclusions(&old, &changed, None).is_err());
}

#[test]
#[ignore = "requires local Docker; read-only inventory, no resources created or removed"]
fn live_ownership_inventory_matches_the_docker_inspect_schema() {
    let observed = snapshot(None).unwrap();
    assert_eq!(
        verify_run(&observed, &observed, &json!({})).unwrap(),
        json!({})
    );
    for kind in ["containers", "networks", "volumes"] {
        for resource in observed[kind].as_object().unwrap().values() {
            unowned(resource).unwrap();
        }
    }
}
