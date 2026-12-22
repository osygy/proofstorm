use nix::{
    errno::Errno,
    fcntl::{Flock, FlockArg},
    sys::{
        prctl::set_child_subreaper,
        signal::{SigSet, SigmaskHow, Signal, kill, pthread_sigmask},
        wait::{WaitPidFlag, WaitStatus, waitpid},
    },
    unistd::Pid,
};
use proofstorm_core::native::{
    NativeCommand, OutputMode, cap_public_streams, project_invoice, project_receipt,
};
use proofstorm_core::whisper::{
    MAX_PER_COMMAND, MAX_WHISPER_BYTES, Placement, WhisperFrom, WhisperMiss, WhisperShape,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::{BufRead, BufReader, Read, Write},
    os::unix::{
        fs::{FileExt, OpenOptionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
/// Whisper names and values, for output redaction.
type Values = Vec<(String, Vec<u8>)>;
const CAPTURE_LIMIT: usize = 16 * 1024;

fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

fn finish(directory: &Path, receipt: &Value) -> Result<()> {
    write_private(
        &directory.join("receipt.tmp"),
        &serde_json::to_vec(receipt)?,
    )?;
    fs::rename(
        directory.join("receipt.tmp"),
        directory.join("receipt.json"),
    )?;
    Ok(())
}

fn spec(directory: &Path) -> Result<NativeCommand> {
    let command: NativeCommand =
        serde_json::from_slice(&bounded_file(&directory.join("request.json"), 65536)?)?;
    command.validate()?;
    Ok(command)
}

pub fn entry() -> Result<()> {
    let mut arguments = std::env::args().skip(1);
    let mode = arguments.next().ok_or("mode missing")?;
    let directory = PathBuf::from(arguments.next().ok_or("directory missing")?);
    match mode.as_str() {
        "start" => start(&directory)?,
        "run" => {
            if supervise(&directory, None).is_err() {
                finish(
                    &directory,
                    &json!({"runner_error":"native_runner_failed", "cleanup_verified":false}),
                )?;
            }
        }
        "child" | "workspace-child" => {
            let task = (mode == "workspace-child")
                .then(|| workspace_spec(&directory))
                .transpose()?;
            let command = if let Some(task) = &task {
                workspace_command(task)
            } else {
                spec(&directory)?
            };
            pthread_sigmask(SigmaskHow::SIG_SETMASK, Some(&SigSet::empty()), None)?;
            let values = whisper_values(&directory, &command)?;
            // Workspace requests and task commands carry no whispers: their text,
            // escapes included, reaches the workspace byte for byte.
            let literal = task.is_some()
                || proofstorm_core::whisper::internal_workspace_request(&command.argv);
            let argv: Vec<String> = if command.argv.is_empty() {
                let script = whisper_text(&command.script, &values, Placement::Script, literal)?;
                vec!["/bin/sh".into(), "-c".into(), script]
            } else {
                command
                    .argv
                    .iter()
                    .map(|arg| whisper_text(arg, &values, Placement::Argument, literal))
                    .collect::<Result<_>>()?
            };
            let mut process = Command::new(&argv[0]);
            process.args(&argv[1..]);
            if let Some(task) = task {
                process.current_dir(directory.join("source")).envs(task.env);
            }
            return exec_failed(&directory, &argv[0], process.exec());
        }
        "status" => match fs::read(directory.join("receipt.json")) {
            Ok(bytes) => std::io::stdout().write_all(&bytes)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                println!("{{\"running\":true}}");
            }
            Err(error) => return Err(error.into()),
        },
        "whispers" => emit_whispers(&directory)?,
        "retire" => retire(&directory)?,
        "cancel" => {
            match write_private(&directory.join("cancel"), b"cancel") {
                Ok(()) => (),
                Err(_) if directory.join("cancel").is_file() => (),
                Err(error) => return Err(error),
            }
            println!("{{\"cancel_requested\":true}}");
        }
        _ => return Err("unknown mode".into()),
    }
    Ok(())
}

/// One JSON line, then the bytes of each resolved whisper in order.
fn start(directory: &Path) -> Result<()> {
    let mut stdin = BufReader::new(std::io::stdin().lock());
    let mut bytes = Vec::new();
    stdin.by_ref().take(65537).read_until(b'\n', &mut bytes)?;
    if bytes.last() == Some(&b'\n') {
        bytes.pop();
    }
    if bytes.len() > 65536 {
        return Err("request too large".into());
    }
    let command: NativeCommand = serde_json::from_slice(&bytes)?;
    command.validate()?;
    let inputs = read_inputs(&mut stdin, &command)?;
    if !inputs.is_empty() {
        write_private(&directory.join("whispers-in"), &inputs)?;
    }
    // create_new is an additional local replay fence.
    write_private(&directory.join("request.json"), &bytes)?;
    Command::new(std::env::current_exe()?)
        .arg("run")
        .arg(directory)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()?;
    println!("{{\"started\":true}}");
    Ok(())
}

/// `exec` returns only on failure. A program missing from the image is the
/// command's fault, not the runner's: say so in its own stderr, with the shell's
/// exit codes (PS-51).
/// The supervisor also puts the reason in the receipt as `command_error`, so an
/// agent sees it in private output mode too, where stderr stays hidden.
fn exec_failed(directory: &Path, program: &str, error: std::io::Error) -> Result<()> {
    let (code, runner_error) = match error.kind() {
        std::io::ErrorKind::NotFound => (127, "command_not_found"),
        std::io::ErrorKind::PermissionDenied => (126, "command_not_executable"),
        _ => return Err(error.into()),
    };
    eprintln!(
        "{}",
        json!({"runner_error": runner_error, "command": program})
    );
    let note = json!({"code": runner_error, "command": program}).to_string();
    let _ = write_private(&directory.join("command-error.json"), note.as_bytes());
    std::process::exit(code);
}

fn bounded_file(path: &Path, maximum: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(maximum as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > maximum {
        return Err("private file bounds".into());
    }
    Ok(bytes)
}
/// Read the resolved whisper bytes that follow the start request, checking each.
fn read_inputs(stdin: &mut impl Read, command: &NativeCommand) -> Result<Vec<u8>> {
    let total: usize = command
        .whisper_inputs
        .iter()
        .map(|input| input.bytes as usize)
        .sum();
    if total > MAX_PER_COMMAND * MAX_WHISPER_BYTES {
        return Err("whisper inputs too large".into());
    }
    let mut bytes = Vec::with_capacity(total);
    stdin.take(total as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() != total {
        return Err("whisper input integrity".into());
    }
    let mut from = 0;
    for input in &command.whisper_inputs {
        let to = from + input.bytes as usize;
        if format!("{:x}", Sha256::digest(&bytes[from..to])) != input.sha256 {
            return Err("whisper input integrity".into());
        }
        from = to;
    }
    Ok(bytes)
}

/// The resolved whispers this command uses, by name.
fn whisper_values(directory: &Path, command: &NativeCommand) -> Result<BTreeMap<String, Vec<u8>>> {
    if command.whisper_inputs.is_empty() {
        return Ok(BTreeMap::new());
    }
    let bytes = read_inputs(&mut fs::File::open(directory.join("whispers-in"))?, command)?;
    let mut values = BTreeMap::new();
    let mut from = 0;
    for input in &command.whisper_inputs {
        let to = from + input.bytes as usize;
        values.insert(input.name.clone(), bytes[from..to].to_vec());
        from = to;
    }
    Ok(values)
}

fn whisper_text(
    text: &str,
    values: &BTreeMap<String, Vec<u8>>,
    placement: Placement,
    literal: bool,
) -> Result<String> {
    // A `\{{` escape still needs filling when the command uses no whisper (PS-63).
    if literal || (values.is_empty() && !proofstorm_core::whisper::has_escape(text)) {
        return Ok(text.to_owned());
    }
    let filled = proofstorm_core::whisper::fill(text, values, placement)?;
    Ok(String::from_utf8(filled)?)
}

/// Saved whisper bytes in name order, as the receipt lists them; never in the receipt.
fn emit_whispers(directory: &Path) -> Result<()> {
    let receipt: Value =
        serde_json::from_slice(&bounded_file(&directory.join("receipt.json"), 65536)?)?;
    let saved: BTreeMap<String, WhisperShape> =
        serde_json::from_value(receipt["whispers"]["saved"].clone())?;
    let total: usize = saved.values().map(|shape| shape.bytes as usize).sum();
    let bytes = bounded_file(&directory.join("whispers-out"), total)?;
    let mut from = 0;
    for shape in saved.values() {
        let to = from + shape.bytes as usize;
        if bytes.len() < to || format!("{:x}", Sha256::digest(&bytes[from..to])) != shape.sha256 {
            return Err("whisper integrity".into());
        }
        from = to;
    }
    if from != bytes.len() {
        return Err("whisper integrity".into());
    }
    std::io::stdout().write_all(&bytes)?;
    Ok(())
}

/// Take each requested whisper from a finished command. Values go to a private
/// file in name order; the receipt gets their shapes, or why each was missed.
fn save_whispers(
    directory: &Path,
    command: &NativeCommand,
    out: &[u8],
    complete: bool,
    succeeded: bool,
) -> Result<(Value, Values)> {
    let mut saved = BTreeMap::new();
    let mut missed = BTreeMap::new();
    let mut values = Vec::new();
    let mut body = Vec::new();
    for (name, save) in &command.whisper {
        let value = if !succeeded {
            Err(WhisperMiss::code("whisper_command_unsuccessful"))
        } else if save.from == WhisperFrom::File {
            read_whisper_file(save.path.as_deref().unwrap_or_default())
        } else if !complete {
            Err(WhisperMiss::output_incomplete())
        } else {
            proofstorm_core::whisper::extract(save, out)
        };
        match value {
            Ok(value) => {
                saved.insert(name.clone(), WhisperShape::of(&value, save));
                body.extend_from_slice(&value);
                values.push((name.clone(), value));
            }
            Err(miss) => {
                missed.insert(name.clone(), miss);
            }
        }
    }
    if !body.is_empty() {
        write_private(&directory.join("whispers-out"), &body)?;
    }
    Ok((json!({"saved": saved, "missed": missed}), values))
}

fn read_whisper_file(path: &str) -> std::result::Result<Vec<u8>, WhisperMiss> {
    let miss = WhisperMiss::code;
    let mut bytes = Vec::new();
    fs::File::open(path)
        .map_err(|_| miss("whisper_file_missing"))?
        .take(MAX_WHISPER_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| miss("whisper_file_unreadable"))?;
    proofstorm_core::whisper::bounded(bytes)
}

/// Replace whisper values in the receipt's public output with `{{name}}`.
fn redact_receipt(receipt: &mut Value, values: &Values) {
    if values.is_empty() {
        return;
    }
    for key in ["stdout", "stderr", "selected_output", "command_error"] {
        if let Some(field) = receipt.get_mut(key) {
            redact_value(field, values);
        }
    }
}

fn redact_value(value: &mut Value, values: &[(String, Vec<u8>)]) {
    match value {
        Value::String(text) => *text = proofstorm_core::whisper::redact(text, values),
        Value::Array(items) => items.iter_mut().for_each(|item| redact_value(item, values)),
        Value::Object(fields) => fields
            .values_mut()
            .for_each(|item| redact_value(item, values)),
        _ => (),
    }
}

fn retire(directory: &Path) -> Result<()> {
    let receipt: Value =
        serde_json::from_slice(&bounded_file(&directory.join("receipt.json"), 65536)?)?;
    if receipt["cleanup_verified"] != json!(true) {
        return Err("cleanup unverified".into());
    }
    for name in [
        "stdout",
        "stderr",
        "stdin-in",
        "whispers-in",
        "whispers-out",
    ] {
        match fs::remove_file(directory.join(name)) {
            Ok(()) => (),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
    }
    println!("{{\"private_files_retired\":true}}");
    Ok(())
}

fn capture(
    mut reader: impl Read + Send + 'static,
    path: PathBuf,
    limit: usize,
    rotating_log: bool,
) -> mpsc::Receiver<(Vec<u8>, usize)> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let result = (|| -> Result<_> {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)?;
            let mut retained = Vec::new();
            let mut total = 0_usize;
            let mut buffer = [0; 4096];
            let mut log = rotating_log.then(|| RotatingLog::new(&path)).transpose()?;
            loop {
                let count = reader.read(&mut buffer)?;
                if count == 0 {
                    break;
                }
                total = total.saturating_add(count);
                if let Some(log) = &mut log {
                    log.write(&buffer[..count])?;
                }
                let keep = count.min(limit.saturating_sub(retained.len()));
                file.write_all(&buffer[..keep])?;
                retained.extend_from_slice(&buffer[..keep]);
            }
            file.sync_all()?;
            Ok((retained, total))
        })();
        if let Ok(value) = result {
            let _ = sender.send(value);
        }
    });
    receiver
}

struct RotatingLog {
    path: PathBuf,
    file: fs::File,
    bytes: usize,
    /// Bytes already in segments that were rotated out of `path`.
    rotated: usize,
    /// Offset of the oldest retained segment. Readers lock it to see the
    /// segments and their offsets agree.
    start: fs::File,
}

impl RotatingLog {
    fn new(path: &Path) -> Result<Self> {
        let path = path.with_extension("log");
        let create = |path: &Path| {
            OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(path)
        };
        let start = create(&path.with_extension(crate::workspace::LOG_START))?;
        start.write_all_at(b"0", 0)?;
        let file = create(&path)?;
        Ok(Self {
            path,
            file,
            bytes: 0,
            rotated: 0,
            start,
        })
    }

    fn write(&mut self, mut bytes: &[u8]) -> Result<()> {
        let limit = proofstorm_core::workspace::LOG_SEGMENT_BYTES;
        while !bytes.is_empty() {
            if self.bytes == limit {
                self.file.sync_all()?;
                let _lock = Flock::lock(self.start.try_clone()?, FlockArg::LockExclusive)
                    .map_err(|(_, error)| error)?;
                // The segment before this one is dropped by the rename. Offsets
                // only grow, so each covers the digits of the last.
                self.start
                    .write_all_at(self.rotated.to_string().as_bytes(), 0)?;
                self.rotated += limit;
                fs::rename(&self.path, self.path.with_extension("log.previous"))?;
                self.file = OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .mode(0o600)
                    .open(&self.path)?;
                self.bytes = 0;
            }
            let count = bytes.len().min(limit - self.bytes);
            self.file.write_all(&bytes[..count])?;
            self.bytes += count;
            bytes = &bytes[count..];
        }
        Ok(())
    }
}

fn workspace_spec(directory: &Path) -> Result<proofstorm_core::workspace::TaskStart> {
    let task: proofstorm_core::workspace::TaskStart =
        serde_json::from_slice(&bounded_file(&directory.join("task.json"), 16384)?)?;
    task.validate()?;
    Ok(task)
}

fn workspace_command(task: &proofstorm_core::workspace::TaskStart) -> NativeCommand {
    NativeCommand {
        script: task.script.clone(),
        argv: task.argv.clone(),
        timeout_seconds: 300,
        output: proofstorm_core::native::NativeOutput::default(),
        ..Default::default()
    }
}

pub(super) fn run_workspace(directory: &Path) -> Result<()> {
    let task = workspace_spec(directory)?;
    if supervise(directory, Some(&task)).is_err() {
        finish(
            directory,
            &json!({"runner_error":"workspace_runner_failed","cleanup_verified":false}),
        )?;
    }
    Ok(())
}

// Only signal our direct children: they cannot be PID-reused until we reap them.
// Subreaping adopts descendants even when they use nohup, double-fork or setsid.
fn signal_children(signal: Signal) -> Result<()> {
    let pid = std::process::id();
    let children = fs::read_to_string(format!("/proc/self/task/{pid}/children"))?;
    for pid in children.split_whitespace() {
        match kill(Pid::from_raw(pid.parse()?), signal) {
            Ok(()) | Err(Errno::ESRCH) => (),
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

#[allow(
    clippy::too_many_lines,
    reason = "supervision keeps process ownership, cleanup and receipt construction together"
)]
fn supervise(directory: &Path, task: Option<&proofstorm_core::workspace::TaskStart>) -> Result<()> {
    let command = if let Some(task) = task {
        workspace_command(task)
    } else {
        spec(directory)?
    };
    let deadline = task.map_or(Some(command.timeout_seconds), |task| task.timeout_seconds);
    set_child_subreaper(true)?;
    let mut signals = SigSet::empty();
    signals.add(Signal::SIGTERM);
    signals.add(Signal::SIGINT);
    pthread_sigmask(SigmaskHow::SIG_BLOCK, Some(&signals), None)?;
    let interrupted = Arc::new(AtomicBool::new(false));
    let signal_flag = interrupted.clone();
    thread::spawn(move || {
        if signals.wait().is_ok() {
            signal_flag.store(true, Ordering::SeqCst);
        }
    });
    let started = Instant::now();
    let inputs = whisper_values(directory, &command)?;
    let input = if let Some(text) = &command.stdin {
        let bytes = proofstorm_core::whisper::fill(text, &inputs, Placement::Stdin)?;
        write_private(&directory.join("stdin-in"), &bytes)?;
        Stdio::from(fs::File::open(directory.join("stdin-in"))?)
    } else {
        Stdio::null()
    };
    // Whispers taken from stdout need the whole of it, up to one whisper's size.
    let capture_limit = if command
        .whisper
        .values()
        .any(|save| save.from != WhisperFrom::File)
    {
        MAX_WHISPER_BYTES + CAPTURE_LIMIT
    } else {
        CAPTURE_LIMIT
    };
    let mut child = Command::new(std::env::current_exe()?)
        .arg(if task.is_some() {
            "workspace-child"
        } else {
            "child"
        })
        .arg(directory)
        .stdin(input)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()?;
    let main_pid = Pid::from_raw(i32::try_from(child.id())?);
    let stdout = capture(
        child.stdout.take().ok_or("stdout unavailable")?,
        directory.join("stdout"),
        capture_limit,
        task.is_some(),
    );
    let stderr = capture(
        child.stderr.take().ok_or("stderr unavailable")?,
        directory.join("stderr"),
        CAPTURE_LIMIT,
        task.is_some(),
    );
    let mut exit_code = None;
    let mut exit_signal = None;
    let mut main_finished = false;
    let mut cleanup_started = None;
    let mut timed_out = false;
    let mut cancelled = false;
    let mut cleanup_verified = false;
    let mut children_reaped = 0;
    loop {
        loop {
            match waitpid(Pid::from_raw(-1), Some(WaitPidFlag::WNOHANG)) {
                Ok(WaitStatus::Exited(pid, code)) => {
                    children_reaped += 1;
                    if pid == main_pid {
                        exit_code = Some(code);
                        main_finished = true;
                    }
                }
                Ok(WaitStatus::Signaled(pid, signal, _)) => {
                    children_reaped += 1;
                    if pid == main_pid {
                        exit_signal = Some(signal as i32);
                        main_finished = true;
                    }
                }
                Err(Errno::ECHILD) => {
                    cleanup_verified = true;
                    break;
                }
                Ok(WaitStatus::StillAlive) => break,
                Err(Errno::EINTR) | Ok(_) => (),
                Err(error) => return Err(error.into()),
            }
        }
        if cleanup_verified {
            break;
        }
        if cleanup_started.is_none() {
            cancelled = directory.join("cancel").exists() || interrupted.load(Ordering::SeqCst);
            timed_out = deadline.is_some_and(|seconds| {
                started.elapsed() >= Duration::from_secs(u64::from(seconds))
            });
            if main_finished || cancelled || timed_out {
                cleanup_started = Some(Instant::now());
            }
        }
        if let Some(cleanup) = cleanup_started {
            let elapsed = cleanup.elapsed();
            signal_children(if elapsed < Duration::from_millis(200) {
                Signal::SIGTERM
            } else {
                Signal::SIGKILL
            })?;
            if elapsed > Duration::from_secs(3) {
                break;
            }
        }
        thread::sleep(Duration::from_millis(10));
    }
    let stdout = stdout.recv_timeout(Duration::from_secs(1)).ok();
    let stderr = stderr.recv_timeout(Duration::from_secs(1)).ok();
    let streams_complete = stdout.is_some() && stderr.is_some();
    let (out, out_bytes) = stdout.unwrap_or_default();
    let (err, err_bytes) = stderr.unwrap_or_default();
    let truncated = out_bytes > out.len() || err_bytes > err.len() || !streams_complete;
    let mut receipt = json!({
        "supervisor_version":"proofstorm-exec/v1", "exit_code":exit_code, "exit_signal":exit_signal,
        "exit_scope":if command.argv.is_empty() { "shell" } else { "command" },
        "timed_out":timed_out,"cancelled":cancelled,"cleanup_verified":cleanup_verified,
        "children_reaped":children_reaped,"streams_complete":streams_complete,
        "output_mode":command.output.mode,"output_truncated":truncated,
        "stdout":"","stderr":"", "private_output":{
            "stdout":{"bytes_observed":out_bytes,"retained_bytes":out.len(),"sha256":format!("{:x}",Sha256::digest(&out))},
            "stderr":{"bytes_observed":err_bytes,"retained_bytes":err.len(),"sha256":format!("{:x}",Sha256::digest(&err))}
        }
    });
    match command.output.mode {
        OutputMode::Public if streams_complete => {
            receipt["stdout"] = json!(String::from_utf8_lossy(&out));
            receipt["stderr"] = json!(String::from_utf8_lossy(&err));
        }
        OutputMode::JsonFields | OutputMode::Bolt11 | OutputMode::LndInvoice => {
            let selected = if truncated {
                Err("output_capture_incomplete")
            } else if command.output.mode != OutputMode::JsonFields
                && (exit_code != Some(0) || timed_out || cancelled || !cleanup_verified)
            {
                Err("invoice_producer_unsuccessful")
            } else if command.output.mode != OutputMode::JsonFields {
                project_invoice(&out, command.output.mode)
            } else {
                project_receipt(&out, &command.output.fields)
            };
            match selected {
                Ok(value) => {
                    receipt["selected_output"] = value;
                    receipt["projection_succeeded"] = json!(true);
                }
                Err(error) => {
                    receipt["projection_succeeded"] = json!(false);
                    receipt["projection_error"] = json!(error);
                    // No invoice was extracted, so say why, bounded as public output is
                    // (PS-51). An LND response can carry secrets beside the invoice, so
                    // only a lone BOLT11 producer's stdout is shown.
                    if command.output.mode != OutputMode::JsonFields && streams_complete {
                        receipt["stderr"] = json!(String::from_utf8_lossy(&err));
                        if command.output.mode == OutputMode::Bolt11 {
                            receipt["stdout"] = json!(String::from_utf8_lossy(&out));
                        }
                    }
                }
            }
        }
        _ => (),
    }
    if let Ok(bytes) = bounded_file(&directory.join("command-error.json"), 8192)
        && let Ok(note) = serde_json::from_slice::<Value>(&bytes)
    {
        receipt["command_error"] = note;
    }
    let mut values: Values = inputs.into_iter().collect();
    if !command.whisper.is_empty() {
        let succeeded = exit_code == Some(0) && !timed_out && !cancelled && cleanup_verified;
        let (whispers, saved) = save_whispers(
            directory,
            &command,
            &out,
            out_bytes == out.len() && streams_complete,
            succeeded,
        )?;
        receipt["whispers"] = whispers;
        values.extend(saved);
    }
    redact_receipt(&mut receipt, &values);
    // Bound encoded streams before status transport; control bytes can expand sixfold in JSON.
    finish(directory, &cap_public_streams(receipt))
}
