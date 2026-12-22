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

/// A CLI whose first plain argument is a subcommand, with the global flags that
/// may come before it, named without dashes.
struct Cli {
    name: &'static str,
    /// Flags that stand alone.
    switches: &'static [&'static str],
    /// Flags whose value may be the next argument.
    valued: &'static [&'static str],
}

/// After a flag that is not listed, the next word could be its value, so the
/// summary shows no subcommand. A missing flag hides a subcommand; it never
/// shows a secret.
const CLIS: &[Cli] = &[
    Cli {
        name: "bitcoin-cli",
        switches: &[
            "regtest",
            "signet",
            "testnet",
            "testnet4",
            "named",
            "rpcwait",
            "stdin",
            "stdinrpcpass",
            "stdinwalletpassphrase",
        ],
        // It takes values only as `-flag=value`.
        valued: &[],
    },
    Cli {
        name: "lncli",
        switches: &["no-macaroons"],
        valued: &[
            "network",
            "n",
            "lnddir",
            "rpcserver",
            "socksproxy",
            "tlscertpath",
            "chain",
            "c",
            "macaroonpath",
            "macaroontimeout",
            "macaroonip",
            "macfromjar",
            "metadata",
            "profile",
            "p",
        ],
    },
    Cli {
        name: "cdk-cli",
        switches: &["non-interactive"],
        valued: &["work-dir", "unit", "engine", "log-level", "proxy"],
    },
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
            if plain_program(program) {
                let summary = CLIS
                    .iter()
                    .find(|cli| cli.name == program)
                    .and_then(|cli| subcommand(&argv[1..], cli))
                    .unwrap_or_default();
                (Some(program.to_owned()), summary)
            } else {
                (None, "Run command".to_owned())
            }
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

/// Whether `program` can only be a program's name. Nothing checks it before the
/// command runs, so it may hold a whole command line or `PASSWORD=…`.
fn plain_program(program: &str) -> bool {
    (1..=32).contains(&program.len())
        && program
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-'))
}

/// The first argument after the known global flags, if it is a plain lowercase
/// word like `getblockcount`; anything else may be data.
fn subcommand(args: &[&str], cli: &Cli) -> Option<String> {
    let mut args = args.iter();
    while let Some(&arg) = args.next() {
        if arg.starts_with('-') {
            let flag = arg.trim_start_matches('-');
            if flag.contains('=') || cli.switches.contains(&flag) {
                continue;
            }
            if !cli.valued.contains(&flag) {
                return None;
            }
            args.next();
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
        WorkspaceRequest::Task(TaskRequest::Logs {
            task_id, stream, ..
        }) => {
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
    fn nothing_that_could_be_a_secret_reads_as_a_program_or_subcommand() {
        for argv in [
            &["cdk-cli receive cashuBo2FteBtSECRET"][..],
            &["RPC_PASSWORD=hunter2", "bitcoin-cli", "getinfo"],
            &["cashuBo2FteBtodHRwOi8vbWludDozMzM4YXVjc2F0"],
            &[""],
        ] {
            let command = summary(argv);
            assert_eq!(command.program, None);
            assert_eq!(command.summary, "Run command");
        }
        // The passphrase comes from stdin, so the next word is the subcommand.
        let change = summary(&[
            "bitcoin-cli",
            "-stdinwalletpassphrase",
            "walletpassphrasechange",
            "hunter2",
        ]);
        assert_eq!(change.summary, "walletpassphrasechange");
        // A flag that is not known may take the next word as its value.
        for argv in [
            ["bitcoin-cli", "-rpcpassword", "hunter2", "getinfo"],
            ["lncli", "--unknown", "hunter2", "getinfo"],
            ["cdk-cli", "--password", "hunter2", "balance"],
        ] {
            assert_eq!(summary(&argv).summary, "");
        }
        assert_eq!(
            summary(&["lncli", "-n", "regtest", "getinfo"]).summary,
            "getinfo"
        );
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
