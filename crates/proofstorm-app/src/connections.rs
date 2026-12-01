//! Explicit local application access, independent of activity sessions.
//!
//! `ENDPOINTS` is the one list of what outside tools may reach on loopback.
//! Each socket tunnels through a Kubernetes pod port-forward, so it bypasses
//! cell network policies. Only the developer holds `CellConnect`: MCP agents
//! never export credentials.
use crate::{Error, cell::Cells};
use base64::Engine;
use k8s_openapi::api::core::v1::{Pod, Secret, Service};
use kube::{
    Api, ResourceExt,
    api::{AttachParams, ListParams},
};
use proofstorm_core::{
    Capability, CellInstance, CellSpec, ComponentSpec, LinkKind, PublishedRevision,
};
use proofstorm_store::{CellHandlePhase, PortOwner};
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, VecDeque},
    io::ErrorKind,
    net::{Ipv4Addr, Ipv6Addr, SocketAddr},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{
    io::AsyncReadExt,
    net::{TcpListener, TcpStream},
    task::JoinSet,
};

pub use proofstorm_view::Authentication;

/// Where an endpoint listens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reach {
    /// The component Service's port with the endpoint's name.
    Service,
    /// A port on the pod's own loopback, absent from the Service. The pod
    /// port-forward still reaches it.
    Pod(u16),
}

/// What an endpoint needs besides its address, and where it comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Credentials {
    None,
    BitcoinRpc,
    /// Owner password from the server's `<component>-credentials` Secret.
    Postgres,
    /// `tls.cert` and `admin.macaroon`, read from the LND pod.
    Lnd,
    /// An admin rune, created once and kept in the CLN node's own volume.
    ClnRune,
    /// CLN's own generated gRPC certificates, read from the pod.
    ClnGrpc,
    /// A Proofstorm-generated mTLS identity in Secret `<component>-<suffix>`.
    TlsSecret(&'static str),
}

impl Credentials {
    const fn authentication(self) -> Authentication {
        match self {
            Self::None => Authentication::None,
            Self::BitcoinRpc | Self::Postgres => Authentication::Basic,
            Self::Lnd => Authentication::Macaroon,
            Self::ClnRune => Authentication::Rune,
            Self::ClnGrpc | Self::TlsSecret(_) => Authentication::Mtls,
        }
    }
}

#[derive(Debug)]
struct Spec {
    implementation: &'static str,
    endpoint: &'static str,
    reach: Reach,
    protocol: &'static str,
    credentials: Credentials,
}

const fn spec(
    implementation: &'static str,
    endpoint: &'static str,
    reach: Reach,
    protocol: &'static str,
    credentials: Credentials,
) -> Spec {
    Spec {
        implementation,
        endpoint,
        reach,
        protocol,
        credentials,
    }
}

const MINT_MANAGEMENT: Reach = Reach::Pod(8086);
const MINT_MANAGEMENT_TLS: Credentials = Credentials::TlsSecret("management-tls");

/// Every locally connectable endpoint. Nothing else is exported.
/// Kept as one row per endpoint so the whole allowlist reads at a glance.
#[rustfmt::skip]
const ENDPOINTS: &[Spec] = &[
    spec("bitcoin-core", "rpc",        Reach::Service, "http",       Credentials::BitcoinRpc),
    spec("cdk",          "http",       Reach::Service, "http",       Credentials::None),
    spec("cdk",          "management", MINT_MANAGEMENT, "grpc",      MINT_MANAGEMENT_TLS),
    spec("nutshell",     "http",       Reach::Service, "http",       Credentials::None),
    spec("nutshell",     "management", MINT_MANAGEMENT, "grpc",      MINT_MANAGEMENT_TLS),
    spec("lnd",          "rpc",        Reach::Service, "grpc",       Credentials::Lnd),
    spec("lnd",          "rest",       Reach::Service, "https",      Credentials::Lnd),
    // On by default since CLN v24.11, on the pod's loopback.
    spec("cln",          "grpc",       Reach::Pod(9736), "grpc",     Credentials::ClnGrpc),
    spec("cln",          "rest",       Reach::Service, "http",       Credentials::ClnRune),
    spec("cln-hold",     "grpc",       Reach::Service, "grpc",       Credentials::TlsSecret("cln-tls")),
    spec("postgresql",   "postgres",   Reach::Service, "postgresql", Credentials::Postgres),
];

fn specs_of(implementation: &str) -> impl Iterator<Item = &'static Spec> {
    ENDPOINTS
        .iter()
        .filter(move |s| s.implementation == implementation)
}

fn component_spec<'a>(cell: &'a CellSpec, component: &str) -> Result<&'a ComponentSpec, Error> {
    cell.components
        .iter()
        .find(|c| c.id == component)
        .ok_or_else(|| {
            Error::problem(
                "component_not_found",
                format!("component {component} is not part of this cell"),
            )
        })
}

fn find(cell: &CellSpec, component: &str, endpoint: &str) -> Result<&'static Spec, Error> {
    let implementation = &component_spec(cell, component)?.implementation;
    specs_of(implementation)
        .find(|s| s.endpoint == endpoint)
        .ok_or_else(|| {
            let supported = specs_of(implementation)
                .map(|s| s.endpoint)
                .collect::<Vec<_>>();
            Error::problem(
                "connection_unsupported",
                if supported.is_empty() {
                    format!("{component} ({implementation}) has no endpoints that can be connected locally")
                } else {
                    format!(
                        "{component}:{endpoint} can't be connected locally; {component} supports {}",
                        supported.join(", ")
                    )
                },
            )
        })
}

/// What a component endpoint needs to connect, or why it can't be connected.
pub fn endpoint(
    revision: &PublishedRevision,
    component: &str,
    endpoint: &str,
) -> Result<Authentication, Error> {
    Ok(find(&revision.cell, component, endpoint)?
        .credentials
        .authentication())
}

/// The endpoints `targets` name, as (component, endpoint). A target is a
/// component (all of its endpoints) or `component:endpoint`. With
/// `with_links`, add every component the targets depend on through backend
/// links, transitively; peer and network-path links are never followed, and
/// linked components with nothing to connect are skipped.
pub fn select(
    cell: &CellSpec,
    targets: &[String],
    with_links: bool,
) -> Result<Vec<(String, String)>, Error> {
    fn add(selected: &mut Vec<(String, String)>, component: &str, endpoint: &str) {
        if !selected
            .iter()
            .any(|(c, e)| c == component && e == endpoint)
        {
            selected.push((component.to_owned(), endpoint.to_owned()));
        }
    }
    let mut selected = Vec::new();
    let mut named = Vec::new();
    for target in targets {
        let (component, endpoint) = match target.split_once(':') {
            Some((component, endpoint)) => (component, Some(endpoint)),
            None => (target.as_str(), None),
        };
        if let Some(endpoint) = endpoint {
            find(cell, component, endpoint)?;
            add(&mut selected, component, endpoint);
        } else {
            let implementation = &component_spec(cell, component)?.implementation;
            if specs_of(implementation).next().is_none() {
                return Err(Error::problem(
                    "connection_unsupported",
                    format!(
                        "{component} ({implementation}) has no endpoints that can be connected locally"
                    ),
                ));
            }
            for spec in specs_of(implementation) {
                add(&mut selected, component, spec.endpoint);
            }
        }
        named.push(component.to_owned());
    }
    if with_links {
        let mut seen = named.iter().cloned().collect::<BTreeSet<_>>();
        let mut queue = named.into_iter().collect::<VecDeque<_>>();
        while let Some(from) = queue.pop_front() {
            for link in &cell.links {
                if link.from != from || !link.kind.is_backend() || !seen.insert(link.to.clone()) {
                    continue;
                }
                if let Ok(component) = component_spec(cell, &link.to) {
                    for spec in specs_of(&component.implementation) {
                        add(&mut selected, &link.to, spec.endpoint);
                    }
                }
                queue.push_back(link.to.clone());
            }
        }
    }
    Ok(selected)
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct ConnectionDescriptor {
    pub cell: String,
    pub component: String,
    pub endpoint: String,
    pub protocol: String,
    /// `localhost` for TLS endpoints (their certificates name it), otherwise
    /// `127.0.0.1`. The tunnel listens on both loopback addresses.
    pub host: String,
    pub port: u16,
    pub url: String,
    pub authentication: Authentication,
    pub access: String,
    pub fault_path: String,
    pub lifetime: String,
}

/// One credential file an endpoint needs.
struct File {
    /// Field name in `connection.json`.
    key: &'static str,
    name: &'static str,
    bytes: Vec<u8>,
}

/// Credential material for one endpoint. Never part of descriptors, status
/// or output; only written to the private connection folder.
#[derive(Default)]
struct Material {
    username: Option<String>,
    password: Option<String>,
    rune: Option<String>,
    files: Vec<File>,
    /// PostgreSQL databases this server holds: (name, owning component).
    databases: Vec<(String, String)>,
}

/// Loopback listeners on one port: IPv4 always, IPv6 where the host has it,
/// so a client resolving `localhost` to `::1` reaches the same tunnel.
struct Listeners {
    v4: TcpListener,
    v6: Option<TcpListener>,
}

impl Listeners {
    async fn bind(port: u16) -> std::io::Result<Self> {
        let v4 = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
        let port = v4.local_addr()?.port();
        let v6 = match TcpListener::bind((Ipv6Addr::LOCALHOST, port)).await {
            Ok(listener) => Some(listener),
            // Something else holds [::1]:port; clients could reach it instead.
            Err(error) if error.kind() == ErrorKind::AddrInUse => return Err(error),
            Err(_) => None,
        };
        Ok(Self { v4, v6 })
    }

    fn port(&self) -> u16 {
        self.v4.local_addr().map_or(0, |a| a.port())
    }

    async fn accept(&self) -> std::io::Result<(TcpStream, SocketAddr)> {
        match &self.v6 {
            Some(v6) => tokio::select! {
                accepted = self.v4.accept() => accepted,
                accepted = v6.accept() => accepted,
            },
            None => self.v4.accept().await,
        }
    }
}

/// Holds no credential material in its descriptor; safe for status output.
pub struct Connection {
    pub descriptor: ConnectionDescriptor,
    material: Material,
    listeners: Listeners,
    cells: Cells,
    instance: CellInstance,
    reach: Reach,
}

impl Cells {
    /// Open every endpoint `targets` name; see [`select`]. `port` fixes the
    /// local port and needs exactly one endpoint.
    pub async fn connect_set(
        &self,
        name: &str,
        targets: &[String],
        with_links: bool,
        port: Option<u16>,
    ) -> Result<Vec<Connection>, Error> {
        self.store
            .authorize(&self.workspace, &self.principal, Capability::CellConnect)?;
        let cell = self.resolve(name)?;
        let (_, revision) = self.store.operation_context(
            &self.workspace,
            &self.principal,
            &cell.instance_id,
            Capability::CellConnect,
        )?;
        let selected = select(&revision.cell, targets, with_links)?;
        if port.is_some() && selected.len() != 1 {
            return Err(Error::problem(
                "connection_port_ambiguous",
                format!(
                    "a fixed local port needs exactly one endpoint, but this selects {}; name one as component:endpoint",
                    selected.len()
                ),
            ));
        }
        let mut connections = Vec::with_capacity(selected.len());
        for (component, endpoint) in &selected {
            connections.push(self.connect(&cell.name, component, endpoint, port).await?);
        }
        Ok(connections)
    }

    /// Open one endpoint. Without `port`, reuse the port this endpoint had
    /// before, or pick a free one and remember it.
    pub async fn connect(
        &self,
        name: &str,
        component: &str,
        endpoint_name: &str,
        port: Option<u16>,
    ) -> Result<Connection, Error> {
        self.store
            .authorize(&self.workspace, &self.principal, Capability::CellConnect)?;
        let cell = self.resolve(name)?;
        if cell.phase != CellHandlePhase::Open {
            return Err(Error::problem(
                "connection_refused",
                "connection requires an open cell",
            ));
        }
        let (instance, revision) = self.store.operation_context(
            &self.workspace,
            &self.principal,
            &cell.instance_id,
            Capability::CellConnect,
        )?;
        let spec = find(&revision.cell, component, endpoint_name)?;
        // Verify a real service and ready target before advertising a local address.
        let (pod, _) = tokio::time::timeout(
            Duration::from_secs(10),
            resolve_target(
                &self.runtime,
                &instance,
                component,
                spec.reach,
                endpoint_name,
            ),
        )
        .await
        .map_err(|_| Error::problem("connection_timeout", "Connection setup timed out"))??;
        let material = tokio::time::timeout(
            Duration::from_secs(20),
            read_material(
                &self.runtime,
                &instance,
                &revision.cell,
                component,
                &pod,
                spec,
            ),
        )
        .await
        .map_err(|_| {
            Error::problem(
                "connection_timeout",
                format!("reading {component}:{endpoint_name} credentials timed out"),
            )
        })??;
        let owner = PortOwner {
            cell: cell.name.clone(),
            component: component.into(),
            endpoint: endpoint_name.into(),
        };
        let listeners = self.listen(&owner, port).await?;
        let host = if matches!(spec.protocol, "grpc" | "https") {
            "localhost"
        } else {
            "127.0.0.1"
        };
        let port = listeners.port();
        let scheme = if spec.protocol == "grpc" {
            "https"
        } else {
            spec.protocol
        };
        Ok(Connection {
            descriptor: ConnectionDescriptor {
                cell: cell.name,
                component: component.into(),
                endpoint: endpoint_name.into(),
                protocol: spec.protocol.into(),
                host: host.into(),
                port,
                url: format!("{scheme}://{host}:{port}"),
                authentication: spec.credentials.authentication(),
                access: "loopback_only".into(),
                fault_path: "kubernetes_tunnel_bypasses_cell_network_policies".into(),
                lifetime: "until this connection process stops or the cell closes; existing TCP sessions may fail on component restart".into(),
            },
            material,
            listeners,
            cells: self.clone(),
            instance,
            reach: spec.reach,
        })
    }

    /// Bind the requested port, else the remembered one, else a free port
    /// that no other endpoint remembers. Never quietly moves a known port.
    async fn listen(&self, owner: &PortOwner, requested: Option<u16>) -> Result<Listeners, Error> {
        let (workspace, principal) = (&self.workspace, &self.principal);
        let remembered = self.store.remembered_port(workspace, principal, owner)?;
        if let Some(port) = requested.or(remembered) {
            if let Some(other) = self.store.port_owner(workspace, principal, port)?
                && other != *owner
            {
                return Err(Error::problem(
                    "connection_port_remembered",
                    format!("local port {port} is remembered for {other}; choose another port"),
                ));
            }
            let listeners = Listeners::bind(port).await.map_err(|error| {
                if error.kind() == ErrorKind::AddrInUse {
                    Error::problem(
                        "connection_port_in_use",
                        format!(
                            "local port {port} for {owner} is in use; stop what holds it, or choose another port for this endpoint"
                        ),
                    )
                } else {
                    io_error(error)
                }
            })?;
            self.store
                .remember_port(workspace, principal, owner, port)?;
            return Ok(listeners);
        }
        for _ in 0..8 {
            let listeners = match Listeners::bind(0).await {
                Ok(listeners) => listeners,
                Err(error) if error.kind() == ErrorKind::AddrInUse => continue,
                Err(error) => return Err(io_error(error)),
            };
            if self
                .store
                .port_owner(workspace, principal, listeners.port())?
                .is_some()
            {
                continue;
            }
            self.store
                .remember_port(workspace, principal, owner, listeners.port())?;
            return Ok(listeners);
        }
        Err(Error::problem(
            "connection_port_unavailable",
            "could not find a free local port",
        ))
    }
}

/// The connection folder. Dropping it deletes the folder and everything in it.
pub struct ConnectionDir(PathBuf);

impl ConnectionDir {
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for ConnectionDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Write `connection.json` and each endpoint's credential files into a new
/// private folder at `path`. The folder must not exist yet.
pub fn write_dir(path: &Path, connections: &[Connection]) -> Result<ConnectionDir, Error> {
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path).map_err(|error| {
        if error.kind() == ErrorKind::AlreadyExists {
            Error::problem(
                "connection_dir_exists",
                format!(
                    "{} already exists; remove it or choose a new folder",
                    path.display()
                ),
            )
        } else {
            io_error(error)
        }
    })?;
    let dir = ConnectionDir(path.canonicalize().map_err(io_error)?);
    let mut endpoints = Vec::with_capacity(connections.len());
    for connection in connections {
        endpoints.push(connection.entry(&dir.0, &mut builder)?);
    }
    let cell = connections.first().map(|c| c.descriptor.cell.as_str());
    let document = json!({"format_version": 1, "cell": cell, "endpoints": endpoints});
    write_private(
        &dir.0.join("connection.json"),
        &serde_json::to_vec_pretty(&document).map_err(|e| Error::failure(e.to_string(), None))?,
    )?;
    Ok(dir)
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<(), Error> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(io_error)?;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(io_error)
}

impl Connection {
    /// This endpoint's `connection.json` entry, writing its files under
    /// `<root>/<component>/<endpoint>/`.
    fn entry(&self, root: &Path, builder: &mut std::fs::DirBuilder) -> Result<Value, Error> {
        let descriptor = &self.descriptor;
        let material = &self.material;
        let mut entry =
            serde_json::to_value(descriptor).map_err(|e| Error::failure(e.to_string(), None))?;
        if !material.files.is_empty() {
            let dir = root.join(&descriptor.component).join(&descriptor.endpoint);
            builder.recursive(true);
            builder.create(&dir).map_err(io_error)?;
            let mut files = serde_json::Map::new();
            for file in &material.files {
                let path = dir.join(file.name);
                write_private(&path, &file.bytes)?;
                files.insert(file.key.into(), json!(path));
            }
            entry["files"] = Value::Object(files);
        }
        if let Some(username) = &material.username {
            entry["username"] = json!(username);
        }
        if let Some(password) = &material.password {
            entry["password"] = json!(password);
        }
        if let Some(rune) = &material.rune {
            entry["rune"] = json!(rune);
        }
        if descriptor.protocol == "postgresql" {
            let user = material.username.as_deref().unwrap_or_default();
            let password = percent_encode(material.password.as_deref().unwrap_or_default());
            let host = format!("{}:{}", descriptor.host, descriptor.port);
            entry["databases"] = material
                .databases
                .iter()
                .map(|(name, component)| {
                    json!({"name": name, "component": component,
                        "url": format!("postgresql://{user}:{password}@{host}/{name}")})
                })
                .collect();
        }
        if descriptor.authentication == Authentication::Macaroon {
            let file = |name| material.files.iter().find(|f| f.name == name);
            if let (Some(cert), Some(macaroon)) = (file("tls.cert"), file("admin.macaroon")) {
                entry["lndconnect"] = json!(lndconnect(
                    &descriptor.host,
                    descriptor.port,
                    &cert.bytes,
                    &macaroon.bytes
                ));
            }
        }
        Ok(entry)
    }

    /// Bounded concurrent TCP forwarding. Dropping this future aborts accepted
    /// connections; each connection re-resolves the current workload after restart.
    pub async fn serve(self) -> Result<(), Error> {
        self.serve_until(std::future::pending()).await
    }

    /// Cancel cooperatively so all forwarded sockets are closed before returning.
    pub(crate) async fn serve_until(
        self,
        stop: impl std::future::Future<Output = ()>,
    ) -> Result<(), Error> {
        let mut tasks = JoinSet::new();
        let result = {
            let serving = async {
                let mut health = tokio::time::interval(Duration::from_secs(1));
                loop {
                    tokio::select! {
                        accepted=self.listeners.accept(), if tasks.len()<32 => {
                            let (socket,_)=accepted.map_err(io_error)?;
                            let runtime=self.cells.runtime.clone();
                            let instance=self.instance.clone();
                            let component=self.descriptor.component.clone();
                            let endpoint=self.descriptor.endpoint.clone();
                            let reach=self.reach;
                            tasks.spawn(async move {forward(runtime,instance,component,reach,endpoint,socket).await});
                        },
                        completed=tasks.join_next(), if !tasks.is_empty() => {
                            if let Some(result)=completed {
                                match result {Ok(Ok(()))=>{},Ok(Err(error))=>eprintln!("connection ended: {error}"),Err(error)=>eprintln!("connection task ended: {error}")}
                            }
                        },
                        _=health.tick()=> {
                            self.cells.runtime_available()?;
                            self.cells.store.authorize(&self.cells.workspace,&self.cells.principal,Capability::CellConnect)?;
                            let cell=self.cells.resolve(&self.descriptor.cell)?;
                            if cell.phase!=CellHandlePhase::Open || self.cells.resolve_instance(&self.descriptor.cell)?.instance_key!=self.instance.instance_key {return Ok(());}
                            let cells=Api::<proofstorm_kube::ProofstormCell>::namespaced(self.cells.runtime.client.clone(),&self.cells.runtime.control_namespace);
                            let Some(cell)=tokio::time::timeout(Duration::from_secs(5), cells.get_opt(&self.instance.resource_name)).await.map_err(|_| Error::problem("connection_health_timeout", "runtime health check timed out; connection closed"))?? else {return Ok(());};
                            if proofstorm_kube::require_open_cell(&cell).is_err() {return Ok(());}
                        }
                    }
                }
            };
            tokio::pin!(serving);
            tokio::select! { biased; () = stop => Ok(()), result = &mut serving => result }
        };
        tasks.abort_all();
        while tasks.join_next().await.is_some() {}
        result
    }
}

/// The component's ready pod and the port to forward to.
async fn resolve_target(
    runtime: &crate::Runtime,
    instance: &CellInstance,
    component: &str,
    reach: Reach,
    endpoint: &str,
) -> Result<(String, u16), Error> {
    let namespace = proofstorm_kube::instance_namespace(&instance.instance_key);
    let services = Api::<Service>::namespaced(runtime.client.clone(), &namespace);
    let service = services.get(component).await?;
    if service
        .metadata
        .labels
        .as_ref()
        .and_then(|l| l.get(proofstorm_kube::INSTANCE_LABEL))
        != Some(&instance.instance_key)
    {
        return Err(Error::problem(
            "connection_identity_mismatch",
            "service does not belong to the selected cell",
        ));
    }
    let port = match reach {
        Reach::Pod(port) => port,
        Reach::Service => service
            .spec
            .as_ref()
            .and_then(|s| s.ports.as_ref())
            .and_then(|ports| ports.iter().find(|p| p.name.as_deref() == Some(endpoint)))
            .and_then(|p| u16::try_from(p.port).ok())
            .ok_or_else(|| {
                Error::problem(
                    "connection_port_mismatch",
                    "service no longer advertises the selected endpoint",
                )
            })?,
    };
    let pods = Api::<Pod>::namespaced(runtime.client.clone(), &namespace)
        .list(&ListParams::default().labels(&format!(
            "proofstorm.dev/instance={},proofstorm.dev/component={component}",
            instance.instance_key
        )))
        .await?;
    let pod = pods
        .items
        .into_iter()
        .find(|p| {
            p.metadata.deletion_timestamp.is_none()
                && p.status
                    .as_ref()
                    .and_then(|s| s.conditions.as_ref())
                    .is_some_and(|conditions| {
                        conditions
                            .iter()
                            .any(|c| c.type_ == "Ready" && c.status == "True")
                    })
        })
        .ok_or_else(|| {
            Error::problem(
                "component_unavailable",
                "component has no ready workload; retry after recovery",
            )
        })?;
    Ok((pod.name_any(), port))
}

const LND_DIR: &str = "/home/lnd/.lnd";
const CLN_NETWORK_DIR: &str = "/home/cln/.lightning/regtest";
/// Reuse the node's connect rune, or create and keep one. Runes are stored in
/// CLN's database, so connecting again must not mint another.
const CLN_RUNE_SCRIPT: &str = r#"f=/home/cln/.lightning/regtest/proofstorm-connect.rune
if [ ! -s "$f" ]; then
  lightning-cli --lightning-dir=/home/cln/.lightning --network=regtest createrune >"$f.tmp"
  mv "$f.tmp" "$f"
fi
cat "$f""#;

async fn read_material(
    runtime: &crate::Runtime,
    instance: &CellInstance,
    cell: &CellSpec,
    component: &str,
    pod: &str,
    spec: &Spec,
) -> Result<Material, Error> {
    let namespace = proofstorm_kube::instance_namespace(&instance.instance_key);
    let pods = Api::<Pod>::namespaced(runtime.client.clone(), &namespace);
    let secrets = Api::<Secret>::namespaced(runtime.client.clone(), &namespace);
    Ok(match spec.credentials {
        Credentials::None => Material::default(),
        Credentials::BitcoinRpc => Material {
            username: Some(proofstorm_kube::BITCOIN_RPC_USER.into()),
            password: Some(proofstorm_kube::BITCOIN_RPC_PASSWORD.into()),
            ..Material::default()
        },
        Credentials::Postgres => {
            let secret = secrets.get(&format!("{component}-credentials")).await?;
            Material {
                username: Some(secret_text(&secret, "POSTGRES_USER")?),
                password: Some(secret_text(&secret, "POSTGRES_PASSWORD")?),
                databases: cell
                    .links
                    .iter()
                    .filter(|l| l.kind == LinkKind::DatabaseBackend && l.to == component)
                    .filter_map(|l| Some((l.database_name()?, l.from.clone())))
                    .collect(),
                ..Material::default()
            }
        }
        Credentials::Lnd => Material {
            files: pod_files(
                &pods,
                pod,
                [
                    ("tls_cert", "tls.cert", format!("{LND_DIR}/tls.cert")),
                    (
                        "macaroon",
                        "admin.macaroon",
                        format!("{LND_DIR}/data/chain/bitcoin/regtest/admin.macaroon"),
                    ),
                ],
            )
            .await?,
            ..Material::default()
        },
        Credentials::ClnRune => {
            let output = exec_read(&pods, pod, &["sh", "-ec", CLN_RUNE_SCRIPT]).await?;
            let rune = serde_json::from_slice::<Value>(&output)
                .ok()
                .and_then(|v| v["rune"].as_str().map(str::to_owned))
                .ok_or_else(|| {
                    Error::problem(
                        "connection_credentials_unavailable",
                        format!("{component} returned no rune"),
                    )
                })?;
            Material {
                rune: Some(rune),
                ..Material::default()
            }
        }
        Credentials::ClnGrpc => Material {
            files: pod_files(
                &pods,
                pod,
                [
                    ("ca", "ca.pem", format!("{CLN_NETWORK_DIR}/ca.pem")),
                    (
                        "client_cert",
                        "client.pem",
                        format!("{CLN_NETWORK_DIR}/client.pem"),
                    ),
                    (
                        "client_key",
                        "client-key.pem",
                        format!("{CLN_NETWORK_DIR}/client-key.pem"),
                    ),
                ],
            )
            .await?,
            ..Material::default()
        },
        Credentials::TlsSecret(suffix) => {
            let secret = secrets.get(&format!("{component}-{suffix}")).await?;
            let mut files = Vec::new();
            for (key, name, item) in [
                ("ca", "ca.pem", "ca.pem"),
                ("client_cert", "client.pem", "client.pem"),
                ("client_key", "client-key.pem", "client.key"),
            ] {
                files.push(File {
                    key,
                    name,
                    bytes: secret_bytes(&secret, item)?,
                });
            }
            Material {
                files,
                ..Material::default()
            }
        }
    })
}

/// Read each (key, file name, path) from the component container.
async fn pod_files<const N: usize>(
    pods: &Api<Pod>,
    pod: &str,
    files: [(&'static str, &'static str, String); N],
) -> Result<Vec<File>, Error> {
    let mut read = Vec::with_capacity(N);
    for (key, name, path) in files {
        read.push(File {
            key,
            name,
            bytes: exec_read(pods, pod, &["cat", &path]).await?,
        });
    }
    Ok(read)
}

fn secret_bytes(secret: &Secret, key: &str) -> Result<Vec<u8>, Error> {
    secret
        .data
        .as_ref()
        .and_then(|data| data.get(key))
        .map(|value| value.0.clone())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            Error::problem(
                "connection_credentials_unavailable",
                format!(
                    "{} has no {key} yet; retry once the component is ready",
                    secret.name_any()
                ),
            )
        })
}

fn secret_text(secret: &Secret, key: &str) -> Result<String, Error> {
    String::from_utf8(secret_bytes(secret, key)?).map_err(|_| {
        Error::problem(
            "connection_credentials_unavailable",
            format!("{} {key} is not text", secret.name_any()),
        )
    })
}

/// Run `command` in the component container without recording it: its output
/// is credential material and must never reach the activity log.
async fn exec_read(pods: &Api<Pod>, pod: &str, command: &[&str]) -> Result<Vec<u8>, Error> {
    const LIMIT: u64 = 64 * 1024;
    let unavailable = |reason: &str| {
        Error::problem(
            "connection_credentials_unavailable",
            format!(
                "could not read credentials from {pod} ({}): {reason}",
                command.join(" ")
            ),
        )
    };
    let mut process = pods
        .exec(
            pod,
            command.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>(),
            &AttachParams::default()
                .container("component")
                .stdin(false)
                .stdout(true)
                .stderr(false),
        )
        .await?;
    let stdout = process.stdout().ok_or_else(|| unavailable("no output"))?;
    let status = process
        .take_status()
        .ok_or_else(|| unavailable("no status"))?;
    let (bytes, status) = tokio::join!(
        async {
            let mut bytes = Vec::new();
            stdout
                .take(LIMIT + 1)
                .read_to_end(&mut bytes)
                .await
                .map(|_| bytes)
        },
        status
    );
    let bytes = bytes.map_err(io_error)?;
    if status.and_then(|s| s.status).as_deref() != Some("Success") {
        return Err(unavailable("the command failed"));
    }
    if bytes.len() as u64 > LIMIT {
        return Err(unavailable("output too large"));
    }
    process
        .join()
        .await
        .map_err(|e| unavailable(&e.to_string()))?;
    Ok(bytes)
}

/// `lndconnect://host:port?cert=…&macaroon=…`: the certificate as DER and the
/// macaroon, both base64url without padding.
fn lndconnect(host: &str, port: u16, cert_pem: &[u8], macaroon: &[u8]) -> Option<String> {
    let engine = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let body = std::str::from_utf8(cert_pem)
        .ok()?
        .lines()
        .filter(|line| !line.starts_with("-----"))
        .collect::<String>();
    let der = base64::engine::general_purpose::STANDARD
        .decode(body.trim())
        .ok()?;
    Some(format!(
        "lndconnect://{host}:{port}?cert={}&macaroon={}",
        engine.encode(der),
        engine.encode(macaroon)
    ))
}

/// Encode everything but RFC 3986 unreserved characters, for URL userinfo.
fn percent_encode(text: &str) -> String {
    use std::fmt::Write;
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

struct ForwardGuard(kube::api::Portforwarder);
impl Drop for ForwardGuard {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn forward(
    runtime: crate::Runtime,
    instance: CellInstance,
    component: String,
    reach: Reach,
    endpoint: String,
    mut socket: TcpStream,
) -> Result<(), Error> {
    let (pod, port) = tokio::time::timeout(
        Duration::from_secs(10),
        resolve_target(&runtime, &instance, &component, reach, &endpoint),
    )
    .await
    .map_err(|_| Error::problem("connection_timeout", "Workload lookup timed out"))??;
    let pods = Api::<Pod>::namespaced(
        runtime.client.clone(),
        &proofstorm_kube::instance_namespace(&instance.instance_key),
    );
    let mut forwarder = ForwardGuard(
        tokio::time::timeout(Duration::from_secs(10), pods.portforward(&pod, &[port]))
            .await
            .map_err(|_| Error::problem("connection_timeout", "Tunnel setup timed out"))??,
    );
    let mut stream = forwarder.0.take_stream(port).ok_or_else(|| {
        Error::problem(
            "connection_stream_missing",
            "runtime did not open the requested stream",
        )
    })?;
    tokio::io::copy_bidirectional(&mut socket, &mut stream)
        .await
        .map_err(io_error)?;
    Ok(())
}

#[allow(
    clippy::needless_pass_by_value,
    reason = "map_err consumes the I/O error"
)]
fn io_error(error: std::io::Error) -> Error {
    Error::failure(
        error.to_string(),
        Some(serde_json::json!({"code":"connection_io_failure"})),
    )
}

#[cfg(test)]
#[path = "connections_tests.rs"]
mod tests;
