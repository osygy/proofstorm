//! Reversible installation shutdown. Persist intent before changing runtime resources.
#[cfg(test)]
mod tests;
mod workloads;

use super::{docker, process, teardown};
use crate::installation::{Installation, InstallationGuard};
use crate::report::Report::{self, Detail, Plan, Step, Warning};
use anyhow::{Context, Result, ensure};
use nix::fcntl::{Flock, FlockArg};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    net::Ipv4Addr,
    os::unix::fs::OpenOptionsExt,
    path::Path,
    time::{Duration, Instant},
};
use workloads::Workload;

const JOURNAL: &str = "runtime-lifecycle.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Stopping,
    Stopped,
    Starting,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    format_version: u32,
    installation_id: String,
    phase: Phase,
    controller: Option<Workload>,
    workloads: Option<Vec<Workload>>,
    workloads_stopped: bool,
    tools_running: bool,
    /// Runtime network addresses recorded before the first container stopped; see `pin`.
    #[serde(default)]
    addresses: BTreeMap<String, Ipv4Addr>,
    /// The GUI was running when stop or start shut it down, so start brings it back.
    #[serde(default)]
    gui: bool,
}

fn read(home: &Path) -> Result<Option<Journal>> {
    let path = home.join(JOURNAL);
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    ensure!(
        metadata.is_file() && metadata.len() <= 4 * 1024 * 1024,
        "invalid runtime lifecycle record"
    );
    let journal: Journal = serde_json::from_slice(&fs::read(path)?)?;
    ensure!(
        journal.format_version == 1 && journal.installation_id == Installation::load(home)?.id,
        "runtime lifecycle record belongs to another installation"
    );
    Ok(Some(journal))
}

fn save(home: &Path, journal: &Journal) -> Result<()> {
    process::save(&home.join(JOURNAL), &serde_json::to_vec(journal)?)?;
    File::open(home)?.sync_all()?;
    Ok(())
}

/// Keep the next start from bringing the GUI back. The returned lock holds off
/// a transition, which would save its own copy of the record, until the caller
/// has stopped the GUI. Nothing is locked when no record asks for the GUI.
pub(crate) fn forget_gui(home: &Path) -> Result<Option<InstallationGuard>> {
    if !read(home)?.is_some_and(|journal| journal.gui) {
        return Ok(None);
    }
    let guard = Installation::lock(home)?;
    if let Some(mut journal) = read(home)? {
        journal.gui = false;
        save(home, &journal)?;
    }
    Ok(Some(guard))
}

/// Checked by long-lived clients for each runtime call, not just at startup.
pub fn ensure_available(home: &Path) -> Result<()> {
    if let Some(journal) = read(home)? {
        anyhow::bail!(unavailable(journal.phase, crate::command_name()));
    }
    Ok(())
}

/// Only a stop that didn't finish has a stop to finish.
fn unavailable(phase: Phase, command: &str) -> String {
    match phase {
        Phase::Stopped => format!("runtime is stopped; run {command} start to resume"),
        Phase::Stopping => format!(
            "runtime is stopping; run {command} stop to finish shutdown, or {command} start to resume"
        ),
        Phase::Starting => format!(
            "runtime is starting; wait for it, or run {command} start again if it was interrupted"
        ),
    }
}

/// A shared cross-process lease closes the check/submission race with shutdown.
/// The OS releases it on cancellation, normal completion, or process death.
#[derive(Debug)]
pub struct AccessGuard {
    _lock: Flock<File>,
}

fn lock(home: &Path, exclusive: bool) -> Result<Flock<File>> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(nix::libc::O_NOFOLLOW)
        .open(home.join("runtime-access.lock"))?;
    ensure!(file.metadata()?.is_file(), "invalid runtime access lock");
    Flock::lock(
        file,
        if exclusive {
            FlockArg::LockExclusiveNonblock
        } else {
            FlockArg::LockSharedNonblock
        },
    )
    .map_err(|(_, error)| anyhow::anyhow!(error))
}

pub fn access(installation: Option<&Installation>) -> Result<Option<AccessGuard>> {
    let Some(installation) = installation else {
        return Ok(None);
    };
    ensure_available(&installation.home)?;
    let guard = lock(&installation.home, false)
        .context("runtime lifecycle transition in progress; retry")?;
    ensure_available(&installation.home)?;
    Ok(Some(AccessGuard { _lock: guard }))
}

async fn exclusive(home: &Path, deadline: Instant) -> Result<Flock<File>> {
    loop {
        match lock(home, true) {
            Ok(guard) => return Ok(guard),
            Err(error)
                if error.downcast_ref::<nix::errno::Errno>()
                    == Some(&nix::errno::Errno::EWOULDBLOCK) => {}
            Err(error) => return Err(error),
        }
        ensure!(
            Instant::now() < deadline,
            "active client calls have not finished; retry stop or run start to cancel shutdown"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn running(home: &Path, id: &str) -> Result<bool> {
    let output = docker(
        home,
        &[
            "inspect",
            "--type",
            "container",
            "--format",
            "{{.State.Running}}",
            id,
        ],
        15,
    )?;
    match output.trim() {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => anyhow::bail!("invalid container state"),
    }
}

/// A stopped runtime is healthy but unavailable. Partial transitions remain explicit.
pub(super) fn doctor(installation: &Installation) -> Result<Option<Value>> {
    let Some(journal) = read(&installation.home)? else {
        return Ok(None);
    };
    ensure!(
        journal.phase == Phase::Stopped,
        "runtime transition incomplete; retry stop or start"
    );
    let containers = teardown::preserved_runtime(installation)?;
    for id in containers.values() {
        ensure!(
            !running(&installation.home, id)?,
            "stopped runtime has a running container; retry stop"
        );
    }
    Ok(Some(
        json!({"state":"stopped","controller_ready":false,"storage_preserved":true,"next":"Run storm start"}),
    ))
}

/// The steps start and stop report, in order.
const START_STEPS: &[&str] = &[
    "Connections",
    "Containers",
    "Kubernetes",
    "Cell services",
    "Readiness",
];
const STOP_STEPS: &[&str] = &[
    "Connections",
    "Operations",
    "Controller",
    "Cell services",
    "Containers",
];

/// Both transitions first wait for active clients, so none acts mid-transition.
fn begin(start: bool, progress: &dyn Fn(Report)) {
    progress(Plan(if start { START_STEPS } else { STOP_STEPS }));
    progress(Step("Connections"));
    progress(Detail("Waiting for active client calls"));
}

/// Start never rebuilds, pulls images, runs Helm, or creates replacement resources.
pub async fn run(
    home: &Path,
    start: bool,
    timeout_seconds: u32,
    progress: &dyn Fn(Report),
) -> Result<Value> {
    let (mut result, restore_gui) = transition(home, start, timeout_seconds, progress).await?;
    // The GUI takes the installation lock itself, so the transition ends first.
    if restore_gui {
        progress(Step("GUI"));
        match crate::gui::start_service(home, false, None, progress).await {
            Ok(gui) => {
                result["gui_running"] = json!(true);
                result["gui_url"] = gui["url"].clone();
                result["gui_busy_port"] = gui["busy_port"].clone();
            }
            // The runtime is up either way.
            Err(error) => {
                let error = format!("{error:#}");
                progress(Warning(&format!(
                    "The GUI didn't come back\n{error}\nFix: {} gui start",
                    crate::command_name()
                )));
                result["gui_error"] = json!(error);
            }
        }
    }
    Ok(result)
}

/// The record of a transition that is just beginning.
fn first_record(
    installation: &Installation,
    containers: &BTreeMap<String, String>,
) -> Result<Journal> {
    Ok(Journal {
        format_version: 1,
        installation_id: installation.id.clone(),
        phase: Phase::Stopping,
        controller: None,
        workloads: None,
        workloads_stopped: false,
        tools_running: containers
            .iter()
            .find(|(name, _)| name.ends_with("-tools"))
            .map(|(_, id)| running(&installation.home, id))
            .transpose()?
            .unwrap_or(false),
        addresses: BTreeMap::new(),
        gui: false,
    })
}

/// The runtime's part of a stop or start, and whether the GUI should come back.
async fn transition(
    home: &Path,
    start: bool,
    timeout_seconds: u32,
    progress: &dyn Fn(Report),
) -> Result<(Value, bool)> {
    let installation = Installation::load(home)?;
    let _installation = Installation::lock(&installation.home)?;
    let containers = teardown::preserved_runtime(&installation)?;
    let previous = read(home)?;
    // How long a transition may go without progress (PS-69), not a total limit.
    let window = Duration::from_secs(u64::from(timeout_seconds));
    if start
        && previous.is_none()
        && containers
            .iter()
            .filter(|(name, _)| !name.ends_with("-tools"))
            .map(|(_, id)| running(home, id))
            .collect::<Result<Vec<_>>>()?
            .iter()
            .all(|running| *running)
    {
        progress(Detail("Already running; checking readiness"));
        let unready = workloads::wait_ready(&installation, None, window)
            .await
            .with_context(|| {
                format!(
                    "runtime is running but not ready; retry {} start",
                    crate::command_name()
                )
            })?;
        let gui_running = crate::gui::status(home).await?["state"] == "running";
        return Ok((
            json!({"state":"running","ready":unready.is_empty(),"unready_workloads":unready,"already_running":true,"home":home,
            "installation_id":installation.id,"storage_preserved":true,"gui_running":gui_running}),
            // Docker may restart the runtime after a reboot, but not the GUI.
            !gui_running && crate::gui::wanted(home)?,
        ));
    }
    let mut journal = match previous {
        Some(journal) => journal,
        None => first_record(&installation, &containers)?,
    };
    if !start {
        ensure!(
            journal.phase != Phase::Starting,
            "start is incomplete; retry start before stopping again"
        );
    }
    journal.phase = if start {
        Phase::Starting
    } else {
        Phase::Stopping
    };
    // A retry finds the GUI already stopped, so it keeps what was recorded first.
    journal.gui |= crate::gui::wanted(home)?;
    save(home, &journal)?;
    begin(start, progress);
    // Existing connection processes observe the marker and close their tunnels.
    let _access = exclusive(home, Instant::now() + window).await?;
    progress(Detail("Stopping GUI"));
    crate::gui::shut_down(home).await?;
    let result = if start {
        resume(&installation, &mut journal, window, progress).await
    } else {
        suspend(&installation, &mut journal, window, progress)
            .await
            .map(|()| Vec::new())
    };
    let unready = result.with_context(|| {
        format!(
            "runtime {} incomplete; retry {} {} (saved storage is retained)",
            if start { "start" } else { "stop" },
            crate::command_name(),
            if start { "start" } else { "stop" }
        )
    })?;
    // Recheck exact ownership and all states before claiming completion.
    ensure!(
        containers == teardown::preserved_runtime(&installation)?,
        "runtime identity changed during transition"
    );
    for (name, id) in &containers {
        ensure!(
            running(home, id)? == (start && (!name.ends_with("-tools") || journal.tools_running)),
            "runtime container {name} did not reach the requested state"
        );
    }
    if start {
        fs::remove_file(home.join(JOURNAL))?;
        File::open(home)?.sync_all()?;
    } else {
        journal.phase = Phase::Stopped;
        save(home, &journal)?;
    }
    Ok((
        json!({"state":if start {"running"} else {"stopped"},"ready":start && unready.is_empty(),"unready_workloads":unready,
        "home":home,"installation_id":installation.id,"storage_preserved":true,
        "gui_running":false,"next":if start {"Run storm gui to open the GUI"} else {"Run storm start to resume"}}),
        start && journal.gui,
    ))
}

async fn suspend(
    installation: &Installation,
    journal: &mut Journal,
    window: Duration,
    progress: &dyn Fn(Report),
) -> Result<()> {
    if !journal.workloads_stopped {
        progress(Step("Operations"));
        progress(Detail("Waiting for active operations to finish"));
        if journal.controller.is_none() {
            workloads::drain(installation, window).await?;
            journal.controller =
                Some(workloads::controller(installation, Instant::now() + window).await?);
            save(&installation.home, journal)?;
        }
        let controller = journal
            .controller
            .as_ref()
            .context("controller snapshot missing")?;
        progress(Step("Controller"));
        progress(Detail("Stopping controller"));
        workloads::scale(installation, controller, 0, Instant::now() + window).await?;
        workloads::wait_stopped(installation, std::slice::from_ref(controller), window).await?;
        if journal.workloads.is_none() {
            // Recheck after the controller exits; no admitted action may be abandoned.
            workloads::drain(installation, window).await?;
            journal.workloads =
                Some(workloads::inventory(installation, Instant::now() + window).await?);
            save(&installation.home, journal)?;
        }
        progress(Step("Cell services"));
        progress(Detail("Shutting down cell services; preserving volumes"));
        let workloads = journal
            .workloads
            .as_ref()
            .context("workload snapshot missing")?;
        workloads::scale_all(installation, workloads, |_| 0, Instant::now() + window).await?;
        workloads::wait_stopped(installation, workloads, window).await?;
        journal.workloads_stopped = true;
        save(&installation.home, journal)?;
    }
    progress(Step("Containers"));
    progress(Detail("Stopping runtime containers and registry"));
    let containers = teardown::preserved_runtime(installation)?;
    let home = &installation.home;
    let network = installation.network_name();
    // A stopped container has no address to read, so a retried stop keeps the first record.
    for (name, id) in &containers {
        if !journal.addresses.contains_key(name)
            && running(home, id)?
            && let Some(address) = address(&|args| docker(home, args, 30), id, &network)?
        {
            journal.addresses.insert(name.clone(), address);
        }
    }
    save(home, journal)?;
    // Kubernetes workloads are already shut down. Keep the server and registry last.
    for name in start_order(installation)?.iter().rev() {
        if let Some(id) = containers.get(name)
            && running(home, id)?
        {
            docker(home, &["stop", "--time", "60", id], 75)?;
        }
    }
    pin_addresses(installation, journal, &containers, progress)
}

/// A running container's address on the runtime network.
fn address(
    run: &impl Fn(&[&str]) -> Result<String>,
    id: &str,
    network: &str,
) -> Result<Option<Ipv4Addr>> {
    let networks: Value = serde_json::from_str(&run(&[
        "inspect",
        "--type",
        "container",
        "--format",
        "{{json .NetworkSettings.Networks}}",
        id,
    ])?)?;
    match networks[network]["IPAddress"].as_str() {
        None | Some("") => Ok(None),
        Some(address) => Ok(Some(
            address
                .parse()
                .context("invalid runtime container address")?,
        )),
    }
}

/// Docker gives each starting container the lowest free address. Without a fixed
/// address, a different start order (as after a host reboot) hands k3s's node IP to
/// another container and k3s crash-loops. Pin a stopped container to its recorded
/// address; false means Docker refused and the container was reattached unpinned.
fn pin(
    run: &impl Fn(&[&str]) -> Result<String>,
    id: &str,
    network: &str,
    address: Ipv4Addr,
) -> Result<bool> {
    let networks: Value = serde_json::from_str(&run(&[
        "inspect",
        "--type",
        "container",
        "--format",
        "{{json .NetworkSettings.Networks}}",
        id,
    ])?)?;
    let endpoint = &networks[network];
    let address = address.to_string();
    if endpoint["IPAMConfig"]["IPv4Address"] == address.as_str() {
        return Ok(true);
    }
    // Detached here means an earlier attempt stopped between disconnect and connect.
    if !endpoint.is_null() {
        run(&["network", "disconnect", network, id])?;
    }
    if run(&["network", "connect", "--ip", &address, network, id]).is_ok() {
        return Ok(true);
    }
    // Older Docker refuses fixed addresses on networks without a configured subnet.
    run(&["network", "connect", network, id])?;
    Ok(false)
}

/// Pin only stopped containers: disconnecting a running k3s node breaks it.
fn pin_addresses(
    installation: &Installation,
    journal: &Journal,
    containers: &BTreeMap<String, String>,
    progress: &dyn Fn(Report),
) -> Result<()> {
    let home = &installation.home;
    let network = installation.network_name();
    let mut refused = Vec::new();
    for (name, address) in &journal.addresses {
        if let Some(id) = containers.get(name)
            && !running(home, id)?
            && !pin(&|args| docker(home, args, 30), id, &network, *address)?
        {
            refused.push(format!("{name} → {address}"));
        }
    }
    if !refused.is_empty() {
        progress(Warning(&format!(
            "Docker couldn't keep fixed addresses for {} container{}\n{}\nThey may get new addresses on the next start.\nFix: use Docker 29.0.4 or newer, or {} setup --recreate (deletes all cells)",
            refused.len(),
            if refused.len() == 1 { "" } else { "s" },
            refused.join("\n"),
            crate::command_name()
        )));
    }
    Ok(())
}

/// Runtime containers in start order: the registry, the server, every agent,
/// the load balancer, then k3d's tools node. Stop goes in reverse.
fn start_order(installation: &Installation) -> Result<Vec<String>> {
    let context = installation.context();
    let mut names = vec![installation.registry_name()];
    names.extend(super::cluster::nodes(installation)?);
    names.extend([format!("{context}-serverlb"), format!("{context}-tools")]);
    Ok(names)
}

async fn resume(
    installation: &Installation,
    journal: &mut Journal,
    window: Duration,
    progress: &dyn Fn(Report),
) -> Result<Vec<String>> {
    progress(Step("Containers"));
    progress(Detail("Starting saved runtime containers"));
    let containers = teardown::preserved_runtime(installation)?;
    // Repairs a stop that ended mid-pin; already pinned containers are untouched.
    pin_addresses(installation, journal, &containers, progress)?;
    for name in start_order(installation)? {
        if name.ends_with("-tools") && !journal.tools_running {
            continue;
        }
        if let Some(id) = containers.get(&name)
            && !running(&installation.home, id)?
        {
            docker(&installation.home, &["start", id], 30)?;
        }
    }
    progress(Step("Kubernetes"));
    progress(Detail("Waiting for Kubernetes"));
    workloads::wait_api(installation, window).await?;
    progress(Step("Cell services"));
    progress(Detail("Restoring saved cell services"));
    if let Some(workloads) = &journal.workloads {
        // A retry may have reached controller startup. Quiesce it before restoring placement.
        let controller = journal
            .controller
            .as_ref()
            .context("controller snapshot missing")?;
        workloads::scale(installation, controller, 0, Instant::now() + window).await?;
        workloads::wait_stopped(installation, std::slice::from_ref(controller), window).await?;
        let (persistent, stateless): (Vec<_>, Vec<_>) = workloads
            .iter()
            .cloned()
            .partition(|workload| workload.persistent);
        workloads::scale_all(installation, &stateless, |_| 0, Instant::now() + window).await?;
        workloads::wait_stopped(installation, &stateless, window).await?;
        // Volumes fix their pods' nodes, and a pod that mounts another component's
        // volume follows it. Start those first so placement settles before the rest.
        workloads::scale_all(
            installation,
            &persistent,
            |w| w.replicas,
            Instant::now() + window,
        )
        .await?;
        workloads::wait_scheduled(installation, &persistent, window).await?;
        workloads::scale_all(
            installation,
            &stateless,
            |w| w.replicas,
            Instant::now() + window,
        )
        .await?;
    }
    // The controller starts last so it never acts on a half-restored cell. Its
    // wait follows progress, however long restoring the cells took (PS-59, PS-69).
    if let Some(controller) = &journal.controller {
        workloads::scale(
            installation,
            controller,
            controller.replicas,
            Instant::now() + window,
        )
        .await?;
    }
    progress(Step("Readiness"));
    progress(Detail("Waiting for controller and cell services"));
    workloads::wait_ready(installation, journal.workloads.as_deref(), window).await
}
