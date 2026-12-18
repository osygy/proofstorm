//! What an action ran, in words for the activity list.
//!
//! Environment views carry nothing from a command's arguments: they can hold
//! secrets, such as a Cashu token or a password, and the GUI may be viewed
//! from other machines. A summary names the program and, for the node and
//! wallet CLIs, its subcommand; workspace calls become words.
use proofstorm_core::native::OutputMode;
use proofstorm_core::workspace::{FileRequest, TaskRequest, WorkspaceRequest};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One exec's command. The GUI shows `program` dimmed before `summary`;
/// workspace calls have no program and read as words.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CommandSummary {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    /// The subcommand, or a workspace call in words; empty when none can be
    /// told without showing an argument.
    pub summary: String,
    /// The command's output is private to the agent that ran it.
    #[serde(default)]
    pub private_output: bool,
}

/// CLIs whose first plain argument is a subcommand, with the global flags
/// each takes a separate value for, which are skipped to find it.
const SUBCOMMANDS: &[(&str, &[&str])] = &[
    ("bitcoin-cli", &[]),
    (
        "lncli",
        &[
            "--network",
            "--lnddir",
            "--rpcserver",
            "--tlscertpath",
            "--macaroonpath",
            "--chain",
            "--profile",
            "--macaroontimeout",
            "--macaroonip",
        ],
    ),
    (
        "cdk-cli",
        &["--work-dir", "--unit", "--engine", "--log-level", "--proxy"],
    ),
];

/// Flag names whose values are secret.
const SECRET_WORDS: &[&str] = &["password", "passphrase", "secret", "token", "rpcauth"];

fn secret_flag(name: &str) -> bool {
    let name = name.trim_start_matches('-').to_ascii_lowercase();
    SECRET_WORDS.iter().any(|word| name.contains(word))
}

/// The command an action's request ran, if it ran one.
#[must_use]
pub fn command_summary(request: &Value) -> Option<CommandSummary> {
    let argv = request["argv"]
        .as_array()
        .map(|argv| argv.iter().filter_map(Value::as_str).collect::<Vec<_>>())
        .unwrap_or_default();
    let (program, summary) =
        if let Some(request) = proofstorm_core::workspace::wire::from_argv(&argv) {
            (None, workspace_words(request))
        } else if let Some(first) = argv.first() {
            let program = first.rsplit('/').next().unwrap_or(first);
            let summary = SUBCOMMANDS
                .iter()
                .find(|(name, _)| *name == program)
                .and_then(|(_, valued)| subcommand(&argv[1..], valued))
                .unwrap_or_default();
            (Some(program.to_owned()), summary)
        } else if request["script"]
            .as_str()
            .is_some_and(|script| !script.trim().is_empty())
        {
            (None, "Run script".to_owned())
        } else {
            return None;
        };
    Some(CommandSummary {
        program,
        summary,
        private_output: OutputMode::deserialize(&request["output"]["mode"]).unwrap_or_default()
            == OutputMode::Private,
    })
}

/// The first argument that is neither a flag nor a flag's value, if it is a
/// plain lowercase word like `getblockcount`; anything else may be data.
fn subcommand(args: &[&str], valued: &[&str]) -> Option<String> {
    let mut args = args.iter();
    while let Some(&arg) = args.next() {
        if arg.starts_with('-') {
            if !arg.contains('=') && (valued.contains(&arg) || secret_flag(arg)) {
                args.next();
            }
            continue;
        }
        let plain = arg.len() <= 40
            && arg.starts_with(|c: char| c.is_ascii_lowercase())
            && arg
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_'));
        return plain.then(|| arg.to_owned());
    }
    None
}

/// An argument with a password-like flag's value shown as `••••`.
#[must_use]
pub fn mask_secret(arg: &str) -> String {
    match arg.split_once('=') {
        Some((name, _)) if name.starts_with('-') && secret_flag(name) => format!("{name}=••••"),
        _ => arg.to_owned(),
    }
}

/// A workspace call in words: `Upload src/demo.tar · 288 KiB`.
fn workspace_words(request: WorkspaceRequest) -> String {
    match request {
        WorkspaceRequest::Upload(upload) => {
            format!("Upload {} · {}", upload.path, size(upload.bytes))
        }
        WorkspaceRequest::Task(TaskRequest::Start(start)) => {
            format!("Start task {}", start.task_id)
        }
        WorkspaceRequest::Task(TaskRequest::Status { task_id }) => format!("Task status {task_id}"),
        WorkspaceRequest::Task(TaskRequest::Stop { task_id }) => format!("Stop task {task_id}"),
        WorkspaceRequest::Task(TaskRequest::List { .. }) => "List tasks".into(),
        WorkspaceRequest::Task(TaskRequest::Logs { task_id, stream }) => {
            format!("Task logs {task_id} · {}", stream.name())
        }
        WorkspaceRequest::File(FileRequest::Write { path, .. }) => format!("Write {path}"),
        WorkspaceRequest::File(FileRequest::Read { path, .. }) => format!("Read {path}"),
        WorkspaceRequest::File(FileRequest::List { path, .. }) if path.is_empty() => {
            "List files".into()
        }
        WorkspaceRequest::File(FileRequest::List { path, .. }) => format!("List files in {path}"),
        WorkspaceRequest::File(FileRequest::Remove { path }) => format!("Remove {path}"),
        WorkspaceRequest::Ping => "Check workspace".into(),
        WorkspaceRequest::Capture(_) => "Capture evidence".into(),
        WorkspaceRequest::ReleaseCapture { .. } => "Release evidence capture".into(),
    }
}

#[allow(
    clippy::cast_precision_loss,
    reason = "a displayed file size needs one decimal at most"
)]
fn size(bytes: u64) -> String {
    const KIB: u64 = 1024;
    if bytes < KIB {
        format!("{bytes} B")
    } else if bytes < KIB * KIB {
        format!("{:.0} KiB", bytes as f64 / KIB as f64)
    } else {
        format!("{:.1} MiB", bytes as f64 / (KIB * KIB) as f64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn summary(argv: &[&str]) -> CommandSummary {
        command_summary(&json!({"argv": argv, "script": "", "output": {"mode": "public"}})).unwrap()
    }

    #[test]
    fn summaries_name_the_subcommand_and_no_argument() {
        let command = summary(&[
            "bitcoin-cli",
            "-regtest",
            "-rpcconnect=127.0.0.1",
            "-rpcport=18443",
            "-rpcuser=proofstorm",
            "-rpcpassword=proofstorm-regtest-only",
            "addnode",
            "chain:18444",
            "onetry",
        ]);
        assert_eq!(command.program.as_deref(), Some("bitcoin-cli"));
        assert_eq!(command.summary, "addnode");
        assert!(!command.private_output);
        let lnd = summary(&[
            "lncli",
            "--network",
            "regtest",
            "--lnddir=/home/lnd/.lnd",
            "sendcoins",
            "--addr",
            "bcrt1zq3lc",
        ]);
        assert_eq!(lnd.summary, "sendcoins");
        let cdk = summary(&[
            "cdk-cli",
            "--work-dir",
            "/wallet/cdk",
            "--unit",
            "sat",
            "--non-interactive",
            "receive",
            "cashuBo2FteBtodHRwOi8vbWludDozMzM4",
        ]);
        assert_eq!(cdk.summary, "receive");
        // Data where a subcommand would be, or any other program, shows no argument.
        assert_eq!(
            summary(&["cdk-cli", "--password", "hunter", "Secret-Word"]).summary,
            ""
        );
        assert_eq!(summary(&["sh", "-c", "bitcoind -version"]).summary, "");
        let script = command_summary(&json!({"argv": [], "script": "echo secret"})).unwrap();
        assert_eq!(script.summary, "Run script");
        // Output is private unless the request says otherwise.
        assert!(script.private_output);
    }

    #[test]
    fn secret_values_are_masked() {
        assert_eq!(mask_secret("-torpassword=hunter2"), "-torpassword=••••");
        assert_eq!(
            mask_secret("-testactivationheight=p2mr@1"),
            "-testactivationheight=p2mr@1"
        );
    }

    #[test]
    fn workspace_calls_read_as_words() {
        let hex = "a".repeat(64);
        let call = |message: Value| {
            command_summary(&json!({
                "argv": [proofstorm_core::workspace::WORKSPACE_RUNNER, "workspace", "request", message.to_string()],
                "script": "",
                "output": {"mode": "public"}
            }))
            .unwrap()
        };
        let upload = call(
            json!({"kind":"upload","request":{"upload_id":hex,"path":"src/shrincs-demo.tar","bytes":294_400,"sha256":hex,"executable":false}}),
        );
        assert_eq!(upload.summary, "Upload src/shrincs-demo.tar · 288 KiB");
        assert_eq!(upload.program, None);
        assert_eq!(
            call(json!({"kind":"task","request":{"action":"start","task_id":"p2mr-demo","source":"src","argv":["sh"]}})).summary,
            "Start task p2mr-demo"
        );
        assert_eq!(
            call(json!({"kind":"task","request":{"action":"logs","task_id":"p2mr-demo","stream":"stderr"}})).summary,
            "Task logs p2mr-demo · stderr"
        );
    }

    #[test]
    fn requests_without_a_command_have_no_summary() {
        assert_eq!(command_summary(&json!({"component": "mint"})), None);
    }
}
