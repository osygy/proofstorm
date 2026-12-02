//! `connect` against a live cell. Each endpoint kind is checked with a real
//! client through its tunnel, using only `connection.json` and the files it
//! names. The connection folder's lifecycle is checked too, as is a port the
//! endpoint already holds, and ports that stay the same across reconnecting
//! and recreating the cell.

use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    net::TcpStream,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use base64::Engine;
use serde_json::{Value, json};
use tonic::transport::{Certificate, ClientTlsConfig, Endpoint, Identity};

use crate::{GateContext, http::curl, json as expect, process, qualification::Observer};

const CELL: &str = "connect-gate";
/// `mint` with its dependencies, plus a CLN node it doesn't depend on.
const TARGETS: &[&str] = &["mint", "peer-cln", "--with-links"];
const ENDPOINTS: &[&str] = &[
    "mint:http",
    "mint:management",
    "peer-cln:grpc",
    "peer-cln:rest",
    "mint-lnd:rpc",
    "mint-lnd:rest",
    "database:postgres",
    "chain:rpc",
];
/// CDK management checks the client's protocol version. Any answer from CDK
/// itself, accepted or `FailedPrecondition`, proves the mTLS session.
const CDK_MANAGEMENT_PROTOCOL: &str = "1.0.0";

fn cell_document() -> Value {
    json!({
        "api_version": "proofstorm/v1alpha1",
        "name": CELL,
        "components": [
            {"id": "chain", "kind": "bitcoin", "implementation": "bitcoin-core", "version": proofstorm_core::BITCOIN_VERSION, "config_version": "bitcoin-core/31/v1", "control": "cell", "config": {}},
            {"id": "mint-lnd", "kind": "lightning", "implementation": "lnd", "version": proofstorm_core::LND_VERSION, "config_version": "lnd/0.20/v1", "control": "cell", "config": {"alias": "connect-gate-lnd"}},
            {"id": "peer-cln", "kind": "lightning", "implementation": "cln", "version": proofstorm_core::CLN_VERSION, "config_version": "cln/26.06/v1", "control": "cell", "config": {"alias": "connect-gate-cln"}},
            {"id": "database", "kind": "database", "implementation": "postgresql", "version": "17.11", "config_version": "postgresql/17/v1", "control": "cell", "config": {"storage_size": "1Gi"}},
            {"id": "mint", "kind": "mint", "implementation": "cdk", "version": proofstorm_core::CDK_VERSION, "config_version": "cdk-mintd/0.18/v1", "control": "target", "config": {"name": "Connect gate"}}
        ],
        "links": [
            {"id": "lnd-chain", "kind": "chain_backend", "from": "mint-lnd", "to": "chain", "binding": {"type": "chain", "network": "regtest"}},
            {"id": "cln-chain", "kind": "chain_backend", "from": "peer-cln", "to": "chain", "binding": {"type": "chain", "network": "regtest"}},
            {"id": "mint-bolt11", "kind": "payment_backend", "from": "mint", "to": "mint-lnd", "binding": {"type": "payment", "method": "bolt11", "unit": "sat"}},
            {"id": "mint-database", "kind": "database_backend", "from": "mint", "to": "database", "binding": {"type": "database", "role": "primary"}}
        ],
        "policy": {"allow": [], "limits": {"max_components": 64, "max_links": 256, "max_config_bytes": 65536}}
    })
}

/// The cell `storm up` creates, with a qualification case's planned versions.
/// Other gates create cells through the MCP client, which records those
/// versions for the case; `storm up` bypasses it, so they're recorded here.
fn planned_document(observer: Option<&Observer>) -> Result<Value> {
    let mut document = cell_document();
    if let Some(observer) = observer {
        observer.document(&mut document)?;
    }
    Ok(document)
}

pub fn run(context: &GateContext) -> Result<()> {
    context.qualification_stage("materialize")?;
    let spec = context.work().join("connections-cell.json");
    fs::write(
        &spec,
        serde_json::to_vec_pretty(&planned_document(context.qualification_observer.as_ref())?)?,
    )?;
    super::with_cleanup(
        || body(context, &spec),
        || {
            // The body may fail before the cell exists.
            let removed = process::capture(context.command(&["rm", CELL, "--wait", "600"])?, 660)?;
            let stderr = String::from_utf8_lossy(&removed.stderr);
            ensure!(
                removed.status.success() || stderr.contains("was not found"),
                "removing the connect gate cell failed: {stderr}"
            );
            context.kubectl.assert_no_instance_namespaces()?;
            context.kubectl.assert_no_cell_actions()
        },
    )
}

fn body(context: &GateContext, spec: &Path) -> Result<()> {
    let namespace = up(context, spec)?;

    context.qualification_stage("connect")?;
    let first = Session::open(context, "first")?;
    let endpoints = first.endpoints()?;
    ensure!(
        endpoints.keys().map(String::as_str).collect::<Vec<_>>() == sorted(ENDPOINTS),
        "connect selected {:?}, expected {ENDPOINTS:?}",
        endpoints.keys().collect::<Vec<_>>()
    );
    first.check_private()?;
    let checks = check_all(context, &namespace, &endpoints)?;
    let ports = ports(&endpoints)?;
    let rune = string(&endpoints["peer-cln:rest"], "/rune")?.to_owned();

    // A second session can't take a port the first holds, and never makes a folder.
    let busy = context.work().join("connect-busy");
    let refused = process::capture(
        context.command(&["connect", CELL, "mint:http", "--dir", path(&busy)?])?,
        120,
    )?;
    let stderr = String::from_utf8_lossy(&refused.stderr);
    ensure!(
        !refused.status.success() && stderr.contains("is in use") && !busy.exists(),
        "a held port was not refused loudly: {stderr}"
    );

    context.qualification_stage("lifecycle")?;
    first.stop()?;
    let again = Session::open(context, "again")?;
    let reconnected = again.endpoints()?;
    ensure!(
        ports == self::ports(&reconnected)?,
        "ports changed on reconnect"
    );
    ensure!(
        string(&reconnected["peer-cln:rest"], "/rune")? == rune,
        "reconnecting minted another CLN rune"
    );
    again.stop()?;

    // Ports are remembered by cell name, so a recreated cell keeps them; its
    // credentials are new and must work too.
    context.qualification_stage("recreate")?;
    context.cli(&["rm", CELL, "--wait", "600"])?;
    let namespace = up(context, spec)?;
    let recreated = Session::open(context, "recreated")?;
    let fresh = recreated.endpoints()?;
    ensure!(
        ports == self::ports(&fresh)?,
        "ports changed after recreating the cell"
    );
    let fresh_checks = check_all(context, &namespace, &fresh)?;
    recreated.stop()?;

    context.record(
        "connections.json",
        &json!({"passed": true, "endpoints": ENDPOINTS, "checks": checks,
            "recreated_checks": fresh_checks, "held_port_refused": true,
            "sigterm_deletes_folder": true, "ports_stable_on_reconnect": true,
            "rune_reused_on_reconnect": true, "ports_stable_after_recreate": true}),
    )
}

/// Create the cell and wait until it's ready; returns its namespace. `up`
/// waits at most two minutes, less than five components can take on a fresh
/// runtime, so it returns on acceptance and `status` is polled instead.
fn up(context: &GateContext, spec: &Path) -> Result<String> {
    context.cli(&["up", path(spec)?, "--wait", "0"])?;
    let deadline = Instant::now() + Duration::from_mins(20);
    loop {
        let view = context.cli(&["status", CELL])?;
        if view["runtime"]["phase"] == "ready" {
            return Ok(proofstorm_kube::instance_namespace(expect::string(
                &view,
                "/runtime/instance/instance_key",
            )?));
        }
        ensure!(
            Instant::now() < deadline,
            "connect gate cell not ready: {}",
            view["runtime"]
        );
        sleep(Duration::from_secs(5));
    }
}

/// A running `connect` process and its folder.
struct Session {
    child: Child,
    dir: PathBuf,
}

impl Session {
    fn open(context: &GateContext, label: &str) -> Result<Self> {
        let dir = context.work().join(format!("connect-{label}"));
        let mut args = vec!["connect", CELL];
        args.extend_from_slice(TARGETS);
        args.extend(["--dir", path(&dir)?]);
        let mut command = context.command(&args)?;
        let log = |stream: &str| {
            fs::File::create(context.work().join(format!("connect-{label}.{stream}")))
        };
        command
            .stdin(Stdio::null())
            .stdout(log("stdout")?)
            .stderr(log("stderr")?);
        let mut session = Self {
            child: command.spawn().context("start connect")?,
            dir,
        };
        let deadline = Instant::now() + Duration::from_secs(180);
        loop {
            if let Some(status) = session.child.try_wait()? {
                let stderr =
                    fs::read_to_string(context.work().join(format!("connect-{label}.stderr")))?;
                bail!("connect exited early ({status}): {stderr}");
            }
            if session.document().is_ok() {
                return Ok(session);
            }
            ensure!(
                Instant::now() < deadline,
                "connect wrote no connection.json"
            );
            sleep(Duration::from_millis(500));
        }
    }

    fn document(&self) -> Result<Value> {
        Ok(serde_json::from_slice(&fs::read(
            self.dir.join("connection.json"),
        )?)?)
    }

    fn endpoints(&self) -> Result<BTreeMap<String, Value>> {
        let document = self.document()?;
        ensure!(
            document["format_version"] == 1 && document["cell"] == CELL,
            "unexpected connection.json header"
        );
        expect::array(&document, "/endpoints")?
            .iter()
            .map(|entry| {
                ensure!(
                    entry["access"] == "loopback_only",
                    "endpoint is not loopback-only"
                );
                Ok((
                    format!(
                        "{}:{}",
                        string(entry, "/component")?,
                        string(entry, "/endpoint")?
                    ),
                    entry.clone(),
                ))
            })
            .collect()
    }

    /// The folder is owner-only and every file in it is owner-read/write only.
    fn check_private(&self) -> Result<()> {
        let mode =
            |path: &Path| -> Result<u32> { Ok(fs::metadata(path)?.permissions().mode() & 0o777) };
        ensure!(mode(&self.dir)? == 0o700, "connection folder is not 0700");
        let mut pending = vec![self.dir.clone()];
        while let Some(dir) = pending.pop() {
            for entry in fs::read_dir(dir)? {
                let path = entry?.path();
                if path.is_dir() {
                    pending.push(path);
                } else {
                    ensure!(mode(&path)? == 0o600, "{} is not 0600", path.display());
                }
            }
        }
        Ok(())
    }

    /// SIGTERM ends the session cleanly and deletes the folder.
    fn stop(mut self) -> Result<()> {
        let pid = nix::unistd::Pid::from_raw(i32::try_from(self.child.id())?);
        nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGTERM)?;
        let deadline = Instant::now() + Duration::from_secs(30);
        let status = loop {
            if let Some(status) = self.child.try_wait()? {
                break status;
            }
            ensure!(Instant::now() < deadline, "connect ignored SIGTERM");
            sleep(Duration::from_millis(200));
        };
        ensure!(status.success(), "connect exited with {status} on SIGTERM");
        ensure!(!self.dir.exists(), "SIGTERM left the connection folder");
        Ok(())
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// One real client call per endpoint, using only connection.json and its files.
fn check_all(
    context: &GateContext,
    namespace: &str,
    endpoints: &BTreeMap<String, Value>,
) -> Result<Value> {
    let mut results = serde_json::Map::new();

    let mint = &endpoints["mint:http"];
    let info = curl(&[
        "-sSf",
        "--max-time",
        "10",
        &format!("{}/v1/info", string(mint, "/url")?),
    ])?;
    ensure!(info.contains("\"pubkey\""), "mint /v1/info answered {info}");
    // The tunnel also listens on ::1, where a client resolving localhost may go.
    let ipv6 = std::net::TcpListener::bind("[::1]:0").is_ok();
    if ipv6 {
        let port = integer(mint, "/port")?;
        curl(&[
            "-sSfg",
            "--max-time",
            "10",
            &format!("http://[::1]:{port}/v1/info"),
        ])?;
    }
    results.insert("mint_http".into(), json!({"ipv4": true, "ipv6": ipv6}));

    let management = &endpoints["mint:management"];
    let version = [("x-cdk-protocol-version", CDK_MANAGEMENT_PROTOCOL)];
    let path = "/cdk_mint_management_v1.CdkMint/GetInfo";
    let answered = block_on(grpc(management, true, path, &version))??;
    ensure!(
        answered
            .as_ref()
            .err()
            .is_none_or(|s| s.code() == tonic::Code::FailedPrecondition),
        "mint management refused the session: {answered:?}"
    );
    let anonymous = block_on(grpc(management, false, path, &version))?;
    ensure!(
        !matches!(&anonymous, Ok(Ok(())))
            && !matches!(&anonymous, Ok(Err(s)) if s.code() == tonic::Code::FailedPrecondition),
        "mint management accepted a client without a certificate"
    );
    results.insert(
        "mint_management".into(),
        json!({"mtls": true, "without_certificate_refused": true}),
    );

    let cln = &endpoints["peer-cln:grpc"];
    block_on(grpc(cln, true, "/cln.Node/Getinfo", &[]))??
        .map_err(|status| anyhow::anyhow!("CLN gRPC Getinfo failed: {status}"))?;
    ensure!(
        !matches!(
            block_on(grpc(cln, false, "/cln.Node/Getinfo", &[]))?,
            Ok(Ok(()))
        ),
        "CLN gRPC accepted a client without a certificate"
    );
    results.insert(
        "cln_grpc".into(),
        json!({"getinfo": true, "without_certificate_refused": true}),
    );

    let rest = &endpoints["peer-cln:rest"];
    let url = format!("{}/v1/getinfo", string(rest, "/url")?);
    let rune = format!("Rune: {}", string(rest, "/rune")?);
    let getinfo = curl(&["-sSf", "--max-time", "10", "-X", "POST", "-H", &rune, &url])?;
    ensure!(
        getinfo.contains("\"id\""),
        "CLN REST getinfo answered {getinfo}"
    );
    let anonymous = curl(&[
        "-s",
        "-o",
        "/dev/null",
        "-w",
        "%{http_code}",
        "--max-time",
        "10",
        "-X",
        "POST",
        &url,
    ])?;
    ensure!(
        anonymous.trim() != "200",
        "CLN REST answered without a rune"
    );
    results.insert(
        "cln_rest".into(),
        json!({"getinfo": true, "without_rune_status": anonymous.trim()}),
    );

    results.insert("lnd".into(), check_lnd(context, endpoints)?);
    results.insert(
        "postgres".into(),
        check_postgres(context, namespace, &endpoints["database:postgres"])?,
    );

    let chain = &endpoints["chain:rpc"];
    let user = format!(
        "{}:{}",
        string(chain, "/username")?,
        string(chain, "/password")?
    );
    let body = r#"{"jsonrpc":"1.0","id":"gate","method":"getblockchaininfo","params":[]}"#;
    let reply = curl(&[
        "-sSf",
        "--max-time",
        "10",
        "--user",
        &user,
        "--data-binary",
        body,
        string(chain, "/url")?,
    ])?;
    ensure!(
        reply.contains("\"regtest\""),
        "bitcoind RPC answered {reply}"
    );
    results.insert("bitcoind_rpc".into(), json!({"getblockchaininfo": true}));
    Ok(Value::Object(results))
}

/// LND REST with the macaroon, a real gRPC `GetInfo` over HTTP/2, and an
/// lndconnect URI that carries the same macaroon. rustls refuses LND's
/// self-signed certificate (a CA used as its own leaf), so these use curl.
fn check_lnd(context: &GateContext, endpoints: &BTreeMap<String, Value>) -> Result<Value> {
    let rest = &endpoints["mint-lnd:rest"];
    let cert = string(rest, "/files/tls_cert")?;
    let macaroon = fs::read(string(rest, "/files/macaroon")?)?;
    let header = format!("Grpc-Metadata-macaroon: {}", hex(&macaroon));
    let url = format!("{}/v1/getinfo", string(rest, "/url")?);
    let info = curl(&[
        "-sSf",
        "--max-time",
        "10",
        "--cacert",
        cert,
        "-H",
        &header,
        &url,
    ])?;
    ensure!(
        info.contains("\"identity_pubkey\""),
        "LND REST getinfo answered {info}"
    );

    let rpc = &endpoints["mint-lnd:rpc"];
    let request = context.work().join("lnd-getinfo.grpc");
    let response = context.work().join("lnd-getinfo.reply");
    fs::write(&request, [0u8; 5])?; // One empty, uncompressed gRPC message.
    let status = curl(&[
        "-sS",
        "--http2",
        "--max-time",
        "10",
        "--cacert",
        string(rpc, "/files/tls_cert")?,
        "-H",
        "content-type: application/grpc",
        "-H",
        "te: trailers",
        "-H",
        &format!(
            "macaroon: {}",
            hex(&fs::read(string(rpc, "/files/macaroon")?)?)
        ),
        "--data-binary",
        &format!("@{}", path(&request)?),
        "-o",
        path(&response)?,
        "-w",
        "%{http_code}",
        &format!("{}/lnrpc.Lightning/GetInfo", string(rpc, "/url")?),
    ])?;
    let reply = fs::read(&response)?;
    // A refused call answers with trailers only, so an empty body.
    ensure!(
        status.trim() == "200" && reply.len() > 5 && reply[0] == 0,
        "LND gRPC GetInfo failed: HTTP {status}, {} reply bytes",
        reply.len()
    );

    let uri = string(rpc, "/lndconnect")?;
    let prefix = format!("lndconnect://localhost:{}?", integer(rpc, "/port")?);
    let query = uri
        .strip_prefix(&prefix)
        .context("lndconnect host or port")?;
    let encoded = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("macaroon="))
        .context("lndconnect macaroon")?;
    ensure!(
        base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(encoded)? == macaroon,
        "lndconnect carries a different macaroon"
    );
    Ok(json!({"rest_getinfo": true, "grpc_getinfo": true, "lndconnect": true}))
}

/// The tunnel reaches PostgreSQL, and connection.json's credentials and
/// database open the mint's database on that server.
fn check_postgres(context: &GateContext, namespace: &str, endpoint: &Value) -> Result<Value> {
    let port = u16::try_from(integer(endpoint, "/port")?)?;
    // An SSLRequest: any PostgreSQL server answers one byte, 'S' or 'N'.
    let mut socket = TcpStream::connect(("127.0.0.1", port))?;
    socket.set_read_timeout(Some(Duration::from_secs(10)))?;
    socket.write_all(&[0, 0, 0, 8, 0x04, 0xd2, 0x16, 0x2f])?;
    let mut answer = [0u8; 1];
    socket.read_exact(&mut answer)?;
    ensure!(
        matches!(&answer, b"S" | b"N"),
        "the tunnel did not reach PostgreSQL"
    );

    let databases = expect::array(endpoint, "/databases")?;
    ensure!(
        databases.len() == 1,
        "expected one linked database: {databases:?}"
    );
    let database = string(&databases[0], "/name")?;
    let user = string(endpoint, "/username")?;
    ensure!(
        databases[0]["component"] == "mint"
            && string(&databases[0], "/url")?.starts_with(&format!("postgresql://{user}:"))
            && string(&databases[0], "/url")?.ends_with(&format!("@127.0.0.1:{port}/{database}")),
        "unexpected database entry: {}",
        databases[0]
    );
    // Authenticate with the exported password over the pod's own address:
    // loopback may be `trust` in pg_hba, so it would prove nothing. The
    // password goes on stdin so it never appears in a command line or error.
    let pods = context.kubectl.get_json(&[
        "get",
        "pods",
        "-n",
        namespace,
        "-l",
        "proofstorm.dev/component=database",
    ])?;
    let address = string(&expect::array(&pods, "/items")?[0], "/status/podIP")?;
    let script = "read -r PGPASSWORD; export PGPASSWORD; \
        psql -At -h \"$1\" -U \"$2\" -d \"$3\" -c 'select current_database()'";
    let select = |password: &str| {
        context.kubectl.exec_stdin(
            namespace,
            "statefulset/database",
            &["sh", "-c", script, "sh", address, user, database],
            &format!("{password}\n"),
        )
    };
    let selected = select(string(endpoint, "/password")?)?;
    ensure!(
        selected.trim() == database,
        "exported credentials did not open {database}"
    );
    ensure!(
        select("not-the-password").is_err(),
        "PostgreSQL accepted a wrong password, so the credential check proves nothing"
    );
    Ok(json!({"reachable": true, "database": database, "credentials": true}))
}

/// Run `future` on its own runtime, off the worker's Tokio thread: the gate
/// may already be inside the CLI's runtime, where `block_on` panics.
fn block_on<T: Send>(future: impl std::future::Future<Output = T> + Send) -> Result<T> {
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                Ok(tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?
                    .block_on(future))
            })
            .join()
            .map_err(|_| anyhow::anyhow!("gRPC probe worker panicked"))?
    })
}

#[derive(Clone, PartialEq, prost::Message)]
struct Empty {}

/// A unary gRPC call to `localhost` through the tunnel, verifying the server
/// against the exported CA, with the exported client identity when
/// `authenticate`. The outer error is a transport or TLS failure; the inner
/// one is the server's own answer.
async fn grpc(
    endpoint: &Value,
    authenticate: bool,
    path: &'static str,
    metadata: &[(&'static str, &str)],
) -> Result<Result<(), tonic::Status>> {
    let ca = Certificate::from_pem(fs::read(string(endpoint, "/files/ca")?)?);
    let mut tls = ClientTlsConfig::new().ca_certificate(ca);
    if authenticate {
        tls = tls.identity(Identity::from_pem(
            fs::read(string(endpoint, "/files/client_cert")?)?,
            fs::read(string(endpoint, "/files/client_key")?)?,
        ));
    }
    let port = integer(endpoint, "/port")?;
    tokio::time::timeout(Duration::from_secs(15), async {
        let channel = Endpoint::from_shared(format!("https://localhost:{port}"))?
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(10))
            .tls_config(tls)?
            .connect()
            .await?;
        let mut client = tonic::client::Grpc::new(channel).max_decoding_message_size(1 << 20);
        client.ready().await?;
        let mut request = tonic::Request::new(Empty {});
        for (key, value) in metadata {
            request.metadata_mut().insert(*key, value.parse()?);
        }
        Ok(client
            .unary(
                request,
                tonic::codegen::http::uri::PathAndQuery::from_static(path),
                tonic_prost::ProstCodec::<Empty, Empty>::default(),
            )
            .await
            .map(|_| ()))
    })
    .await
    .context("gRPC call deadline")?
}

fn ports(endpoints: &BTreeMap<String, Value>) -> Result<BTreeMap<String, u64>> {
    endpoints
        .iter()
        .map(|(key, entry)| Ok((key.clone(), integer(entry, "/port")?)))
        .collect()
}

fn sorted(names: &[&'static str]) -> Vec<&'static str> {
    let mut names = names.to_vec();
    names.sort_unstable();
    names
}

fn string<'a>(value: &'a Value, pointer: &str) -> Result<&'a str> {
    expect::string(value, pointer)
}

fn integer(value: &Value, pointer: &str) -> Result<u64> {
    expect::integer(value, pointer)
}

fn path(path: &Path) -> Result<&str> {
    path.to_str().context("work path is not UTF-8")
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use proofstorm_qualification::{Identity, Scenario};

    /// A qualification case fails unless every planned version is recorded, so
    /// the cell `run` writes must record them on both platforms.
    #[test]
    fn the_planned_cell_records_every_planned_version() {
        let plan = proofstorm_qualification::plan(
            Identity {
                revision: "a".repeat(40),
                run_id: "0".into(),
                attempt: 1,
            },
            proofstorm_qualification::Mode::Compatibility,
        )
        .unwrap();
        let mut covered = std::collections::BTreeSet::new();
        for case in &plan.cases {
            if !matches!(&case.scenario, Scenario::Gate { name, .. } if name == "connections") {
                continue;
            }
            covered.insert(case.platform.as_str());
            let observer = Observer::new(case.clone());
            planned_document(Some(&observer)).unwrap();
            observer.finish().unwrap();
        }
        assert_eq!(covered.len(), 2, "both platforms");
        // Outside qualification the authored cell is used as written.
        assert_eq!(planned_document(None).unwrap(), cell_document());
    }
}
