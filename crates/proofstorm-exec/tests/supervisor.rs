//! Real Linux process lifecycle contracts; no component runtimes or live funds.
#![cfg(all(target_os = "linux", feature = "contract-tests"))]
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Seek, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn fixture(args: &[&str]) -> Value {
    json!(
        std::iter::once(env!("CARGO_BIN_EXE_proofstorm-exec-fixture"))
            .chain(args.iter().copied())
            .collect::<Vec<_>>()
    )
}
struct Reply {
    status: ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}
fn invoke(args: &[&str], input: &[u8]) -> Reply {
    let mut stdin = tempfile::tempfile().unwrap();
    stdin.write_all(input).unwrap();
    stdin.rewind().unwrap();
    let mut stdout = tempfile::tempfile().unwrap();
    let mut stderr = tempfile::tempfile().unwrap();
    let runner = std::env::var_os("PROOFSTORM_NATIVE_RUNNER")
        .unwrap_or_else(|| env!("CARGO_BIN_EXE_proofstorm-exec").into());
    let mut child = Command::new(runner)
        .args(args)
        .stdin(Stdio::from(stdin))
        .stdout(stdout.try_clone().unwrap())
        .stderr(stderr.try_clone().unwrap())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("supervisor control call exceeded deadline");
        }
        sleep(Duration::from_millis(10));
    };
    stdout.rewind().unwrap();
    stderr.rewind().unwrap();
    let mut out = Vec::new();
    let mut err = Vec::new();
    stdout.read_to_end(&mut out).unwrap();
    stderr.read_to_end(&mut err).unwrap();
    Reply {
        status,
        stdout: out,
        stderr: err,
    }
}
struct Harness {
    root: tempfile::TempDir,
    handles: Vec<PathBuf>,
}
impl Harness {
    fn new() -> Self {
        Self {
            root: tempfile::tempdir().unwrap(),
            handles: Vec::new(),
        }
    }
    fn start(&mut self, argv: Value, config: Value) -> PathBuf {
        self.start_with(argv, config, b"")
    }
    /// Start with resolved whisper bytes after the request line, as the controller sends them.
    fn start_with(&mut self, argv: Value, mut config: Value, whispers: &[u8]) -> PathBuf {
        let directory = self.root.path().join(self.handles.len().to_string());
        fs::create_dir(&directory).unwrap();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
        self.handles.push(directory.clone());
        config["argv"] = argv;
        if config.get("script").is_none() {
            config["script"] = json!("");
        }
        if config.get("timeout_seconds").is_none() {
            config["timeout_seconds"] = json!(2);
        }
        if config.get("output").is_none() {
            config["output"] = json!({"mode":"private"});
        }
        let mut request = serde_json::to_vec(&config).unwrap();
        if !whispers.is_empty() {
            request.push(b'\n');
            request.extend_from_slice(whispers);
        }
        let reply = invoke(&["start", directory.to_str().unwrap()], &request);
        assert!(reply.status.success());
        assert_eq!(
            serde_json::from_slice::<Value>(&reply.stdout).unwrap(),
            json!({"started":true})
        );
        directory
    }
    fn status(directory: &Path) -> Value {
        let reply = invoke(&["status", directory.to_str().unwrap()], b"");
        assert!(reply.status.success());
        serde_json::from_slice(&reply.stdout).unwrap()
    }
    fn receipt(directory: &Path) -> Value {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let value = Self::status(directory);
            if value["running"] != true {
                assert_eq!(value["cleanup_verified"], true, "{value}");
                return value;
            }
            assert!(Instant::now() < deadline, "cleanup receipt deadline");
            sleep(Duration::from_millis(30));
        }
    }
    fn cancel(directory: &Path) {
        assert!(
            invoke(&["cancel", directory.to_str().unwrap()], b"")
                .status
                .success()
        );
    }
}
impl Drop for Harness {
    fn drop(&mut self) {
        for path in &self.handles {
            let _ = invoke(&["cancel", path.to_str().unwrap()], b"");
            // On a failing assertion still allow the owned supervisor to clean up.
            let deadline = Instant::now() + Duration::from_secs(10);
            while Instant::now() < deadline {
                let reply = invoke(&["status", path.to_str().unwrap()], b"");
                if serde_json::from_slice::<Value>(&reply.stdout)
                    .is_ok_and(|value| value["running"] != true)
                {
                    break;
                }
                sleep(Duration::from_millis(30));
            }
        }
    }
}

#[test]
fn private_output_and_allowlisted_projection() {
    let mut h = Harness::new();
    let body = json!({"status":"SUCCEEDED","value_sat":"700","payment_preimage":"private-preimage-canary"}).to_string();
    let path = h.start(fixture(&["emit", &body, "", "0", "0"]), json!({}));
    let receipt = Harness::receipt(&path);
    assert!(!receipt.to_string().contains("private-preimage-canary"));
    assert_eq!(receipt["stdout"], "");
    assert!(
        fs::read_to_string(path.join("stdout"))
            .unwrap()
            .contains("private-preimage-canary")
    );
    assert_eq!(
        fs::metadata(path.join("stdout"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    let output = json!({"mode":"json_fields","fields":["status","value_sat"]});
    let path = h.start(
        fixture(&["emit", &body, "", "0", "0"]),
        json!({"output":output}),
    );
    let receipt = Harness::receipt(&path);
    assert_eq!(
        receipt["selected_output"],
        json!({"status":"SUCCEEDED","value_sat":"700"})
    );
    assert!(!receipt.to_string().contains("private-preimage-canary"));
    let path = h.start(
        json!(["printf", "PREIMAGE private-preimage-canary"]),
        json!({"output":output}),
    );
    let receipt = Harness::receipt(&path);
    assert_eq!(receipt["projection_succeeded"], false);
    assert!(!receipt.to_string().contains("private-preimage-canary"));
}

#[test]
fn invoice_relay_preserves_raw_privacy_and_failure() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../proofstorm-core/tests/fixtures/invoice-relay.json"
    ))
    .unwrap();
    let request = fixture["payment_request"].as_str().unwrap();
    let response = json!({"payment_request":request,"r_hash":fixture["r_hash"],"payment_preimage":"invoice-private-canary"}).to_string();
    let mut h = Harness::new();
    let path = h.start(
        crate::fixture(&["emit", &response, "stderr-private-canary", "0", "0"]),
        json!({"output":{"mode":"lnd_invoice"}}),
    );
    let receipt = Harness::receipt(&path);
    assert_eq!(receipt["projection_succeeded"], true);
    assert_eq!(receipt["selected_output"]["payment_request"], request);
    assert_eq!(
        receipt["selected_output"]["payment_hash"],
        fixture["r_hash"]
    );
    assert_eq!(receipt["selected_output"]["amount_msat"], 700_000);
    assert_eq!(receipt["stdout"], "");
    assert_eq!(receipt["stderr"], "");
    assert!(!receipt.to_string().contains("private-canary"));
    assert!(
        fs::read_to_string(path.join("stdout"))
            .unwrap()
            .contains("invoice-private-canary")
    );
    assert_eq!(
        fs::metadata(path.join("stdout"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    // PS-51: with no invoice extracted, the receipt says why. Stderr shows in both
    // invoice modes; stdout only for bolt11, as an LND response can carry secrets.
    for (body, mode, code, padding) in [
        (request.into(), "bolt11", 3, 0),
        ("no invoice here".into(), "bolt11", 0, 0),
        (response.repeat(2), "lnd_invoice", 0, 0),
        (
            json!([request, fixture["r_hash"]]).to_string(),
            "lnd_invoice",
            0,
            0,
        ),
        (request.into(), "bolt11", 0, 20_000),
    ] {
        let path = h.start(
            crate::fixture(&[
                "emit",
                &body,
                "usage: invoice AMOUNT",
                &code.to_string(),
                "0",
                &padding.to_string(),
            ]),
            json!({"output":{"mode":mode}}),
        );
        let receipt = Harness::receipt(&path);
        assert_eq!(receipt["exit_code"], code);
        assert_eq!(receipt["projection_succeeded"], false);
        assert!(receipt.get("selected_output").is_none());
        assert_eq!(receipt["stderr"], "usage: invoice AMOUNT");
        if mode == "bolt11" {
            assert!(receipt["stdout"].as_str().unwrap().starts_with(&body));
        } else {
            assert_eq!(receipt["stdout"], "");
            assert!(!receipt.to_string().contains("private-canary"));
        }
    }
    for cancel in [false, true] {
        let path = h.start(
            crate::fixture(&["emit", request, "", "0", "10000"]),
            json!({"timeout_seconds":1,"output":{"mode":"bolt11"}}),
        );
        if cancel {
            sleep(Duration::from_millis(100));
            Harness::cancel(&path);
        }
        let receipt = Harness::receipt(&path);
        assert_eq!(
            receipt[if cancel { "cancelled" } else { "timed_out" }],
            true
        );
        assert_eq!(receipt["exit_signal"], 15);
        assert_eq!(receipt["projection_succeeded"], false);
        assert!(receipt.get("selected_output").is_none());
        // The invoice a stopped producer printed stays readable (PS-51).
        assert_eq!(receipt["stdout"], request);
    }
}

#[test]
fn a_missing_program_is_named_instead_of_a_runner_failure() {
    // PS-51: running a program the image lacks reported native_runner_failed.
    let scratch = tempfile::tempdir().unwrap();
    let unexecutable = scratch.path().join("tool");
    fs::write(&unexecutable, "#!/bin/sh\n").unwrap();
    fs::set_permissions(&unexecutable, fs::Permissions::from_mode(0o644)).unwrap();
    let unexecutable = unexecutable.to_str().unwrap();
    let mut h = Harness::new();
    for (program, code, error) in [
        ("curl-not-in-this-image", 127, "command_not_found"),
        ("/opt/missing/curl", 127, "command_not_found"),
        (unexecutable, 126, "command_not_executable"),
    ] {
        let path = h.start(json!([program, "-sS"]), json!({"output":{"mode":"public"}}));
        let receipt = Harness::receipt(&path);
        assert_eq!(receipt["exit_code"], code);
        assert_eq!(
            serde_json::from_str::<Value>(receipt["stderr"].as_str().unwrap()).unwrap(),
            json!({"runner_error": error, "command": program})
        );
        // Private output hides stderr; the receipt still says why (QA 2026-11-27).
        let private = h.start(json!([program, "-sS"]), json!({}));
        let receipt = Harness::receipt(&private);
        assert_eq!(receipt["stderr"], "");
        assert_eq!(
            receipt["command_error"],
            json!({"code": error, "command": program})
        );
    }
}

#[test]
fn timeout_reaps_descendants_that_escape_the_session() {
    let mut h = Harness::new();
    let pidfile = h.root.path().join("escaped-pid");
    let path = h.start(
        fixture(&["parent", pidfile.to_str().unwrap()]),
        json!({"timeout_seconds":1}),
    );
    let receipt = Harness::receipt(&path);
    assert_eq!(receipt["timed_out"], true);
    assert!(receipt["children_reaped"].as_u64().unwrap() >= 2);
    let pid = nix::unistd::Pid::from_raw(fs::read_to_string(pidfile).unwrap().parse().unwrap());
    assert_eq!(
        nix::sys::signal::kill(pid, None),
        Err(nix::errno::Errno::ESRCH)
    );
}

#[test]
fn cancellation_is_scoped_and_background_children_are_reaped() {
    let mut h = Harness::new();
    let one = h.start(json!(["sleep", "120"]), json!({"timeout_seconds":10}));
    let two = h.start(json!(["sleep", "120"]), json!({"timeout_seconds":10}));
    sleep(Duration::from_millis(150));
    Harness::cancel(&one);
    assert_eq!(Harness::receipt(&one)["cancelled"], true);
    assert_eq!(Harness::status(&two), json!({"running":true}));
    Harness::cancel(&two);
    assert_eq!(Harness::receipt(&two)["cancelled"], true);
    let path = h.start(json!(["sh", "-c", "exit 7"]), json!({}));
    let receipt = Harness::receipt(&path);
    assert_eq!(receipt["exit_code"], 7);
    assert_eq!(receipt["exit_scope"], "command");
    let path = h.start(json!([]), json!({"script":"false | true"}));
    let receipt = Harness::receipt(&path);
    assert_eq!(receipt["exit_code"], 0);
    assert_eq!(receipt["exit_scope"], "shell");
    let path = h.start(json!([]), json!({"script":"sleep 120 & exit 0"}));
    let receipt = Harness::receipt(&path);
    assert_eq!(receipt["exit_code"], 0);
    assert!(receipt["children_reaped"].as_u64().unwrap() >= 2);
}

#[test]
fn streams_are_drained_with_bounded_retention() {
    let mut h = Harness::new();
    let path = h.start(
        fixture(&["repeat", "x", "100000", "y", "100000"]),
        json!({}),
    );
    let receipt = Harness::receipt(&path);
    assert_eq!(receipt["output_truncated"], true);
    assert_eq!(receipt["streams_complete"], true);
    for stream in ["stdout", "stderr"] {
        assert_eq!(receipt["private_output"][stream]["bytes_observed"], 100_000);
        assert_eq!(receipt["private_output"][stream]["retained_bytes"], 16_384);
    }
}

#[test]
fn escaped_public_streams_fit_the_supervisor_status_transport() {
    let mut harness = Harness::new();
    let directory = harness.start(
        fixture(&["binary", "40000"]),
        json!({"output":{"mode":"public"}}),
    );
    let receipt = Harness::receipt(&directory);
    assert_eq!(receipt["exit_code"], 0);
    assert_eq!(receipt["cleanup_verified"], true);
    assert_eq!(receipt["streams_complete"], true);
    assert_eq!(receipt["output_truncated"], true);
    for stream in ["stdout", "stderr"] {
        assert_eq!(receipt["private_output"][stream]["bytes_observed"], 40000);
        assert_eq!(receipt["private_output"][stream]["retained_bytes"], 16384);
        let text = receipt[stream].as_str().unwrap();
        assert!(!text.is_empty() && text.bytes().all(|byte| byte == 0));
    }
    assert!(fs::metadata(directory.join("receipt.json")).unwrap().len() < 32 * 1024);
}

const TOKEN: &str = "cashuBo2FteBtodHRwOi8vbWludDozMzM4YXVjc2F0YXSBomFpSAD0-canary";

fn inputs(values: &[(&str, &[u8])]) -> (Value, Vec<u8>) {
    let mut bytes = Vec::new();
    let mut list = Vec::new();
    for (name, value) in values {
        list.push(json!({"name":name,"bytes":value.len(),"sha256":digest(value)}));
        bytes.extend_from_slice(value);
    }
    (json!(list), bytes)
}

#[test]
fn whispers_are_saved_by_shape_and_redacted_from_output() {
    let mut h = Harness::new();
    let file = h.root.path().join("written");
    let out =
        format!("Recovered saga\nToken: {TOKEN}\n{{\"invoice\":{{\"id\":\"inv-canary-123\"}}}}\n");
    let directory = h.start(
        json!([
            "/bin/sh",
            "-c",
            format!(
                "printf %s \"$0\"; printf %s file-canary-value > {}",
                file.display()
            ),
            out
        ]),
        json!({"output":{"mode":"public"},"whisper":{
            "tok":{"from":"match","pattern":"cashu_token"},
            "inv":{"from":"json_field","field":"invoice.id","share":true},
            "kept":{"from":"file","path":file.to_str().unwrap()},
            "gone":{"from":"prefix","prefix":"zzz"}
        }}),
    );
    let receipt = Harness::receipt(&directory);
    assert_eq!(receipt["exit_code"], 0, "{receipt}");
    let saved = &receipt["whispers"]["saved"];
    assert_eq!(saved["tok"]["kind"], "cashu_token");
    assert_eq!(saved["tok"]["sha256"], digest(TOKEN.as_bytes()));
    assert_eq!(
        saved["inv"],
        json!({"kind":"text","bytes":14,"sha256":digest(b"inv-canary-123"),"share":true})
    );
    assert_eq!(saved["kept"]["bytes"], 17);
    assert_eq!(
        receipt["whispers"]["missed"]["gone"]["code"],
        "whisper_not_found"
    );
    let text = receipt.to_string();
    for canary in ["SAD0-canary", "inv-canary-123"] {
        assert!(!text.contains(canary), "{canary} leaked: {text}");
    }
    assert!(
        receipt["stdout"]
            .as_str()
            .unwrap()
            .contains("Token: {{tok}}")
    );
    assert!(receipt["stdout"].as_str().unwrap().contains("{{inv}}"));
    // Name order: inv, kept, tok.
    let body = [
        b"inv-canary-123".as_slice(),
        b"file-canary-value",
        TOKEN.as_bytes(),
    ]
    .concat();
    assert_eq!(
        invoke(&["whispers", directory.to_str().unwrap()], b"").stdout,
        body
    );
    assert!(
        invoke(&["retire", directory.to_str().unwrap()], b"")
            .status
            .success()
    );
    assert!(!directory.join("whispers-out").exists());
}

#[test]
fn whispers_go_into_argv_script_and_stdin_and_stay_out_of_output() {
    let mut h = Harness::new();
    let (list, bytes) = inputs(&[("tok", TOKEN.as_bytes())]);
    let argv = h.start_with(
        fixture(&["argv", "--token={{tok}}", &format!("--token={TOKEN}")]),
        json!({"whisper_inputs":list}),
        &bytes,
    );
    assert_eq!(Harness::receipt(&argv)["exit_code"], 0);
    let quoted: &[u8] = b"it's a 'quoted' value";
    let (list, bytes) = inputs(&[("q", quoted)]);
    let script = h.start_with(
        json!([]),
        json!({"script":"[ {{q}} = \"it's a 'quoted' value\" ] && printf %s {{q}}","whisper_inputs":list,"output":{"mode":"public"}}),
        &bytes,
    );
    let receipt = Harness::receipt(&script);
    assert_eq!(receipt["exit_code"], 0, "{receipt}");
    assert_eq!(receipt["stdout"], "{{q}}");
    let (list, bytes) = inputs(&[("abc", b"abcabcab")]);
    let stdin = h.start_with(
        fixture(&["stdin", "abcabcab", "3"]),
        json!({"stdin":"{{abc}}{{abc}}{{abc}}","whisper_inputs":list}),
        &bytes,
    );
    assert_eq!(Harness::receipt(&stdin)["exit_code"], 0);
    assert!(
        invoke(&["retire", stdin.to_str().unwrap()], b"")
            .status
            .success()
    );
    for name in ["whispers-in", "stdin-in"] {
        assert!(!stdin.join(name).exists(), "{name}");
    }
}

#[test]
fn tampered_whisper_input_refuses_the_start_and_failures_save_nothing() {
    let mut h = Harness::new();
    let directory = h.root.path().join("tampered");
    fs::create_dir(&directory).unwrap();
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
    let (list, mut bytes) = inputs(&[("tok", TOKEN.as_bytes())]);
    bytes[0] ^= 1;
    let mut request = serde_json::to_vec(&json!({"argv":fixture(&["argv","{{tok}}",TOKEN]),"script":"","timeout_seconds":2,"whisper_inputs":list})).unwrap();
    request.push(b'\n');
    request.extend_from_slice(&bytes);
    let refused = invoke(&["start", directory.to_str().unwrap()], &request);
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("native_runner_failed"),
        "a refused start reports a runner failure, never the value"
    );
    assert!(!directory.join("request.json").exists());
    let failed = h.start(
        fixture(&["emit", TOKEN, "", "1", "0"]),
        json!({"output":{"mode":"public"},"whisper":{"tok":{"from":"stdout"}}}),
    );
    let receipt = Harness::receipt(&failed);
    assert_eq!(receipt["exit_code"], 1);
    assert_eq!(
        receipt["whispers"]["missed"]["tok"]["code"],
        "whisper_command_unsuccessful"
    );
    assert_eq!(receipt["whispers"]["saved"], json!({}));
    assert!(!failed.join("whispers-out").exists());
}
