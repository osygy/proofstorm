use super::*;
use std::collections::BTreeMap;

/// A mint on LND and PostgreSQL behind Keycloak, a CLN peer of LND, and a
/// second chain only reachable through a peer link.
fn cell() -> CellSpec {
    let component = |id: &str, kind: &str, implementation: &str| {
        json!({"id": id, "kind": kind, "implementation": implementation, "version": "1",
            "config_version": "test/v1", "control": "cell", "config": {}})
    };
    let link = |id: &str, kind: &str, from: &str, to: &str| json!({"id": id, "kind": kind, "from": from, "to": to});
    serde_json::from_value(json!({
        "api_version": proofstorm_core::API_VERSION,
        "name": "demo",
        "components": [
            component("chain", "bitcoin", "bitcoin-core"),
            component("other-chain", "bitcoin", "bitcoin-core"),
            component("lnd", "lightning", "lnd"),
            component("cln", "lightning", "cln"),
            component("mint", "mint", "cdk"),
            component("db", "database", "postgresql"),
            component("identity", "identity_provider", "keycloak"),
        ],
        "links": [
            link("lnd-chain", "chain_backend", "lnd", "chain"),
            link("cln-chain", "chain_backend", "cln", "chain"),
            link("chains", "bitcoin_peer", "chain", "other-chain"),
            link("lnd-cln", "lightning_peer", "lnd", "cln"),
            link("mint-lnd", "payment_backend", "mint", "lnd"),
            {"id": "mint-db", "kind": "database_backend", "from": "mint", "to": "db",
                "binding": {"type": "database", "role": "primary"}},
            link("mint-identity", "authentication_backend", "mint", "identity"),
        ],
    }))
    .unwrap()
}

fn selected(targets: &[&str], with_links: bool) -> Vec<String> {
    let targets = targets.iter().map(|t| (*t).to_owned()).collect::<Vec<_>>();
    select(&cell(), &targets, with_links)
        .unwrap()
        .into_iter()
        .map(|(c, e)| format!("{c}:{e}"))
        .collect()
}

#[test]
fn a_component_brings_all_its_endpoints_and_a_suffix_narrows_to_one() {
    assert_eq!(selected(&["mint"], false), ["mint:http", "mint:management"]);
    assert_eq!(selected(&["cln"], false), ["cln:grpc", "cln:rest"]);
    assert_eq!(
        selected(&["lnd:rpc", "lnd", "lnd:rpc"], false),
        ["lnd:rpc", "lnd:rest"]
    );
}

#[test]
fn links_follow_dependencies_transitively_but_never_peers() {
    // mint → lnd → chain, and mint → db. Keycloak has nothing to connect; the
    // CLN peer of LND and the chain's Bitcoin peer are not dependencies.
    assert_eq!(
        selected(&["mint"], true),
        [
            "mint:http",
            "mint:management",
            "lnd:rpc",
            "lnd:rest",
            "db:postgres",
            "chain:rpc",
        ]
    );
}

#[test]
fn unsupported_targets_are_refused_with_what_is_supported() {
    let refuse = |target: &str| {
        select(&cell(), &[target.to_owned()], false)
            .unwrap_err()
            .to_string()
    };
    assert!(refuse("mint:p2p").contains("mint supports http, management"));
    assert!(refuse("identity").contains("no endpoints that can be connected locally"));
    assert!(refuse("nope").contains("not part of this cell"));
}

#[test]
fn every_endpoint_is_listed_once_and_pod_only_ports_stay_off_the_service() {
    let mut seen = BTreeSet::new();
    for spec in ENDPOINTS {
        assert!(
            seen.insert((spec.implementation, spec.endpoint)),
            "{spec:?}"
        );
    }
    // Pod-only endpoints must never appear on a Service or to the prober.
    let pod_only = ENDPOINTS
        .iter()
        .filter(|s| matches!(s.reach, Reach::Pod(_)))
        .map(|s| (s.implementation, s.endpoint))
        .collect::<Vec<_>>();
    assert_eq!(
        pod_only,
        [
            ("cdk", "management"),
            ("nutshell", "management"),
            ("cln", "grpc")
        ]
    );
    for (implementation, endpoint) in pod_only {
        let component: ComponentSpec = serde_json::from_value(json!({"id": "c",
            "kind": if implementation == "cln" {"lightning"} else {"mint"},
            "implementation": implementation, "version": "1", "config_version": "x",
            "control": "cell", "config": {}}))
        .unwrap();
        assert!(!proofstorm_kube::component_ports(&component).contains_key(endpoint));
    }
}

#[test]
fn lndconnect_carries_the_certificate_as_der_and_the_macaroon() {
    let der = b"certificate-bytes";
    let pem = format!(
        "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n",
        base64::engine::general_purpose::STANDARD.encode(der)
    );
    let uri = lndconnect("localhost", 40_001, pem.as_bytes(), b"\x02macaroon").unwrap();
    let engine = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    assert_eq!(
        uri,
        format!(
            "lndconnect://localhost:40001?cert={}&macaroon={}",
            engine.encode(der),
            engine.encode(b"\x02macaroon")
        )
    );
}

#[test]
fn percent_encoding_keeps_only_unreserved_characters() {
    assert_eq!(percent_encode("aZ09-._~"), "aZ09-._~");
    assert_eq!(percent_encode("p@ss:w/rd"), "p%40ss%3Aw%2Frd");
}

#[test]
fn the_connection_folder_is_new_private_and_deleted_on_drop() {
    let parent = tempfile::tempdir().unwrap();
    let path = parent.path().join("conn");
    let dir = write_dir(&path, &[]).unwrap();
    let document: Value =
        serde_json::from_slice(&std::fs::read(path.join("connection.json")).unwrap()).unwrap();
    assert_eq!(document["format_version"], 1);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&path), 0o700);
        assert_eq!(mode(&path.join("connection.json")), 0o600);
    }
    let error = write_dir(&path, &[]).err().unwrap().to_string();
    assert!(error.contains("already exists"), "{error}");
    drop(dir);
    assert!(!path.exists());
    // An existing folder is never adopted, so it is never deleted either.
    std::fs::create_dir(&path).unwrap();
    std::fs::write(path.join("mine"), "keep").unwrap();
    assert!(write_dir(&path, &[]).is_err());
    assert_eq!(std::fs::read_to_string(path.join("mine")).unwrap(), "keep");
}

#[test]
fn credentials_map_to_the_authentication_tools_expect() {
    let by_endpoint = ENDPOINTS
        .iter()
        .map(|s| {
            (
                format!("{}:{}", s.implementation, s.endpoint),
                s.credentials.authentication(),
            )
        })
        .collect::<BTreeMap<_, _>>();
    assert_eq!(by_endpoint["lnd:rpc"], Authentication::Macaroon);
    assert_eq!(by_endpoint["cln:rest"], Authentication::Rune);
    assert_eq!(by_endpoint["cln:grpc"], Authentication::Mtls);
    assert_eq!(by_endpoint["cdk:management"], Authentication::Mtls);
    assert_eq!(by_endpoint["postgresql:postgres"], Authentication::Basic);
}
