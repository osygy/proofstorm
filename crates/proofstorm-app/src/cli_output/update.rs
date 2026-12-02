//! `storm update`: one line for where the installation stands, then the
//! follow-up steps in order, each with the command to run.
use super::{Finish, errors, screen::Paint};
use serde_json::Value;
use std::{fmt::Write as _, path::Path};

pub(super) fn summary(value: &Value, finish: &Finish) -> String {
    let paint = finish.paint;
    let bin = proofstorm_app::command_name();
    let installed = value["installed_version"].as_str().unwrap_or("unknown");
    let available = value["available_version"].as_str().unwrap_or("unknown");
    let mut out = match value["status"].as_str().unwrap_or("failed") {
        "update_available" => {
            let headline = format!("Proofstorm {available} is available");
            format!(
                "  {} {} {}\n",
                paint.yellow("!"),
                paint.bold(&headline),
                paint.dim(&format!("· installed {installed}"))
            ) + &finish.next(&[(format!("{bin} update"), "install it")])
        }
        "up_to_date" => format!(
            "  {} {}\n",
            paint.green("✓"),
            paint.bold(&format!("Proofstorm {installed} is up to date"))
        ),
        "installed_newer" => format!(
            "  {} {} {}\n",
            paint.green("✓"),
            paint.bold(&format!("Proofstorm {installed} is installed")),
            paint.dim(&format!("· newer than the latest release, {available}"))
        ),
        "updated" => finish
            .success(&format!("Updated to Proofstorm {installed}"), "took")
            .trim_start_matches('\n')
            .to_owned(),
        _ => failure(value, paint),
    };
    out.push_str(&steps(value, paint));
    out
}

/// The update stopped: what happened, and which version is active now.
fn failure(value: &Value, paint: Paint) -> String {
    let error = value["error"]["message"]
        .as_str()
        .unwrap_or("the update did not complete");
    let advice = errors::Message::from_chain(std::iter::once(error.to_owned())).advice;
    let cause = error.split_once("; ").map_or(error, |(cause, _)| cause);
    let versions: Vec<String> = [
        value["installed_version"]
            .as_str()
            .map(|v| format!("installed {v}")),
        value["available_version"]
            .as_str()
            .map(|v| format!("latest {v}")),
    ]
    .into_iter()
    .flatten()
    .collect();
    let mut causes = vec![cause.to_owned()];
    if !versions.is_empty() {
        causes.push(versions.join(" · "));
    }
    errors::Message {
        headline: "Update didn't complete".into(),
        causes,
        advice,
        next: Vec::new(),
    }
    .render(paint, 80)
}

/// The follow-up steps, numbered because their order matters.
fn steps(value: &Value, paint: Paint) -> String {
    let actions = value["required_actions"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if actions.is_empty() {
        return String::new();
    }
    // Launchers set PROOFSTORM_HOME for the home this shell uses.
    let current =
        std::env::var_os("PROOFSTORM_HOME").and_then(|home| Path::new(&home).canonicalize().ok());
    let mut out = String::from("\n");
    for (index, action) in actions.iter().enumerate() {
        let lead = if index == 0 {
            format!("  {}  ", paint.dim("Next"))
        } else {
            " ".repeat(8)
        };
        let message = action["message"].as_str().unwrap_or_default();
        // Wrapped to 80 columns, continuing under the step's text.
        for (line, part) in super::screen::wrap(message, Some(69)).iter().enumerate() {
            if line == 0 {
                let _ = writeln!(out, "{lead}{}. {part}", index + 1);
            } else {
                let _ = writeln!(out, "           {part}");
            }
        }
        if let Some(command) = action["command"].as_array() {
            let command: Vec<&str> = command.iter().filter_map(Value::as_str).collect();
            let _ = writeln!(
                out,
                "           {}",
                paint.cyan(&shown(&command, current.as_deref()))
            );
        }
    }
    out
}

/// "storm setup" when the command targets the home this shell already uses;
/// otherwise the full command, quoted where needed.
fn shown(command: &[&str], current: Option<&Path>) -> String {
    if let [_, "--home", home, rest @ ..] = command
        && current.is_some_and(|current| {
            Path::new(home)
                .canonicalize()
                .is_ok_and(|home| home == current)
        })
    {
        return format!("{} {}", proofstorm_app::command_name(), rest.join(" "));
    }
    command
        .iter()
        .map(|arg| {
            if !arg.is_empty()
                && arg
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_./:=@".contains(c))
            {
                (*arg).to_owned()
            } else {
                format!("'{}'", arg.replace('\'', r"'\''"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::PathBuf;

    fn render(value: &Value) -> String {
        summary(value, &Finish::default())
    }

    #[test]
    fn each_status_is_one_line() {
        assert_eq!(
            render(
                &json!({"status":"update_available","installed_version":"0.1.0-alpha.17","available_version":"0.1.0-alpha.18"})
            ),
            "  ! Proofstorm 0.1.0-alpha.18 is available · installed 0.1.0-alpha.17\n\n  Next  proofstorm update   install it\n"
        );
        assert_eq!(
            render(&json!({"status":"up_to_date","installed_version":"0.1.0-alpha.17"})),
            "  ✓ Proofstorm 0.1.0-alpha.17 is up to date\n"
        );
        assert!(
            render(&json!({"status":"updated","installed_version":"0.1.0-alpha.18"}))
                .starts_with("  ✓ Updated to Proofstorm 0.1.0-alpha.18 · took")
        );
        let failed = render(
            &json!({"status":"failed","installed_version":"0.1.0-alpha.17",
            "error":{"code":"update_unavailable","message":"release feed unreachable; check your connection"}}),
        );
        assert_eq!(
            failed,
            "  ✗ Update didn't complete\n    release feed unreachable\n    installed 0.1.0-alpha.17\n    Check your connection.\n"
        );
    }

    #[test]
    fn follow_up_steps_are_numbered_with_their_commands() {
        let text = render(
            &json!({"status":"updated","installed_version":"0.1.0-alpha.18","required_actions":[
                {"message":"Disconnect existing Proofstorm MCP sessions before refreshing the runtime; reconnect them afterwards.","command":null},
                {"message":"Refresh the controller and tools.","command":["/opt/ps/bin/proofstorm","--home","/nowhere/home","setup"]},
            ]}),
        );
        assert!(text.contains(
            "\n  Next  1. Disconnect existing Proofstorm MCP sessions before refreshing the\n           runtime; reconnect them afterwards.\n        2. Refresh the controller and tools.\n           /opt/ps/bin/proofstorm --home /nowhere/home setup\n"
        ), "{text}");
        // The home this shell uses shortens to the plain command.
        let home = tempfile::tempdir().unwrap();
        let path = home.path().to_str().unwrap();
        let current: PathBuf = home.path().canonicalize().unwrap();
        assert_eq!(
            shown(
                &["/opt/ps/bin/proofstorm", "--home", path, "start"],
                Some(&current)
            ),
            format!("{} start", proofstorm_app::command_name())
        );
        assert_eq!(
            shown(
                &["/opt/ps/bin/proofstorm", "--home", "/elsewhere", "start"],
                Some(&current)
            ),
            "/opt/ps/bin/proofstorm --home /elsewhere start"
        );
        assert_eq!(
            shown(&["/a b/proofstorm", "setup"], None),
            "'/a b/proofstorm' setup"
        );
    }
}
