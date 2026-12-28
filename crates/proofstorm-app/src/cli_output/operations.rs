//! Recorded operations for people: `exec` and `ops show` lead with the outcome
//! and the command's own output; `ops ls` is a table. The receipt's internals
//! (digests, pod, supervisor) stay in `--json`.
use super::{Finish, cells::ago, screen::Paint};
use serde_json::Value;
use std::fmt::Write as _;

/// Room for a command in `ops ls`; workspace calls name whole paths.
const COMMAND_WIDTH: usize = 40;

/// How an operation ended, as people read it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mark {
    Ok,
    Failed,
    Warning,
    Waiting,
}

impl Mark {
    fn icon(self, paint: Paint) -> String {
        match self {
            Self::Ok => paint.green("✓"),
            Self::Failed => paint.red("✗"),
            Self::Warning => paint.yellow("!"),
            Self::Waiting => paint.yellow("◌"),
        }
    }
}

/// The outcome from the receipt, never from the command's output. A
/// cancelled operation is never a success just because an exit was recorded.
/// `ops ls` reads the compact Activity projection instead of the receipt.
pub(super) fn outcome(value: &Value) -> (Mark, String) {
    let phase = value["phase"].as_str().unwrap_or("unknown");
    if value["kind"] != "component_exec_live" {
        let mark = match phase {
            "succeeded" => Mark::Ok,
            "failed" => Mark::Failed,
            "pending" | "running" => Mark::Waiting,
            _ => Mark::Warning,
        };
        return (mark, phase.into());
    }
    if matches!(phase, "pending" | "running") {
        return (Mark::Waiting, phase.into());
    }
    let receipt = &value["artifact"]["content"];
    let exit = receipt["exit_code"]
        .as_i64()
        .or_else(|| value["native_exit_code"].as_i64());
    let signal = receipt["exit_signal"].as_i64();
    let timed_out = receipt["timed_out"]
        .as_bool()
        .or_else(|| value["native_timed_out"].as_bool());
    let cleanup = receipt["cleanup_verified"]
        .as_bool()
        .or_else(|| value["cleanup_verified"].as_bool());
    let unverified = if cleanup == Some(true) {
        ""
    } else {
        "; cleanup unverified"
    };
    if receipt["cancelled"] == true || phase == "cancelled" {
        (Mark::Warning, "cancelled".into())
    } else if timed_out == Some(true) {
        (Mark::Failed, format!("timed out{unverified}"))
    } else if let Some(signal) = signal {
        (
            Mark::Failed,
            format!("terminated (signal {signal}){unverified}"),
        )
    } else if let Some(exit) = exit.filter(|exit| *exit != 0) {
        (Mark::Failed, format!("failed (exit {exit}){unverified}"))
    } else if phase == "failed" {
        (Mark::Failed, "execution failed".into())
    } else if exit == Some(0) && cleanup == Some(true) {
        (Mark::Ok, "succeeded".into())
    } else if exit == Some(0) {
        (Mark::Warning, "exited 0; cleanup unverified".into())
    } else {
        (Mark::Warning, "outcome unknown".into())
    }
}

/// `exec` and `ops show`.
pub(super) fn result(value: &Value, finish: &Finish) -> String {
    let paint = finish.paint;
    let receipt = &value["artifact"]["content"];
    let (mark, phrase) = outcome(value);
    let subject = text(&receipt["component"])
        .or_else(|| text(&value["request"]["component"]))
        .or_else(|| value["components"][0].as_str().map(str::to_owned))
        .unwrap_or_else(|| field(value, "kind").replace('_', " "));
    let mut out = format!(
        "  {} {}  {}\n",
        mark.icon(paint),
        paint.bold(&subject),
        phrase
    );
    if let Some(command) = command_line(&value["request"]) {
        let _ = writeln!(out, "    {}", paint.dim(&command));
    }
    if let Some(reason) = refusal(value, receipt, paint) {
        out.push_str(&reason);
    } else if value["kind"] == "component_exec_live" && !receipt.is_null() {
        out.push_str(&output(receipt, paint));
    } else if !receipt.is_null() {
        let mut details = String::new();
        super::describe(&mut details, "", receipt, 4);
        out.push('\n');
        out.push_str(&paint.dim(details.trim_end()));
        out.push('\n');
    }
    let when = value["completed_at_unix"]
        .as_i64()
        .or_else(|| value["accepted_at_unix"].as_i64())
        .map(|at| format!(" · {}", ago(finish.now, at)))
        .unwrap_or_default();
    let _ = writeln!(
        out,
        "\n  {}",
        paint.dim(&format!("{}{when}", field(value, "id")))
    );
    out
}

/// Why a command was turned away before it ran, such as an unknown whisper.
/// The controller records `{code, message}` in place of a receipt, so there is
/// no output to show and the reason is the whole story.
fn refusal(value: &Value, receipt: &Value, paint: Paint) -> Option<String> {
    let message = receipt["message"].as_str()?;
    if value["phase"] != "failed" || !receipt["exit_code"].is_null() {
        return None;
    }
    let mut out = format!("\n    {}\n", clean(message));
    if let Some(code) = receipt["code"].as_str() {
        let _ = writeln!(out, "    {}", paint.dim(code));
    }
    Some(out)
}

/// The command's own output, or why it isn't shown.
fn output(receipt: &Value, paint: Paint) -> String {
    let mut out = String::new();
    if receipt["output_mode"] == "private" {
        let bytes = |stream: &str| {
            receipt["private_output"][stream]["bytes_observed"]
                .as_u64()
                .unwrap_or(0)
        };
        let _ = writeln!(
            out,
            "    {}",
            paint.dim(&format!(
                "Output kept private: {} bytes of stdout, {} of stderr. Add --public-output to record it.",
                bytes("stdout"),
                bytes("stderr")
            ))
        );
        return out;
    }
    let stdout = clean(receipt["stdout"].as_str().unwrap_or_default());
    let stderr = clean(receipt["stderr"].as_str().unwrap_or_default());
    out.push('\n');
    if stdout.trim().is_empty() && stderr.trim().is_empty() {
        let _ = writeln!(out, "    {}", paint.dim("(no output)"));
    }
    for line in stdout
        .trim_end()
        .lines()
        .filter(|_| !stdout.trim().is_empty())
    {
        let _ = writeln!(out, "    {line}");
    }
    if !stderr.trim().is_empty() {
        let _ = writeln!(out, "    {}", paint.dim("stderr"));
        for line in stderr.trim_end().lines() {
            let _ = writeln!(out, "    {line}");
        }
    }
    if receipt["output_truncated"] == true {
        let _ = writeln!(out, "    {}", paint.dim("(output truncated)"));
    }
    out
}

/// One `ops ls` row.
struct Row {
    id: String,
    components: String,
    command: String,
    mark: Mark,
    result: String,
    when: String,
}

impl Row {
    fn read(item: &Value, now: i64) -> Self {
        let (mark, result) = outcome(item);
        let components: Vec<&str> = item["components"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        Self {
            id: field(item, "id"),
            components: components.join(", "),
            command: ran(item),
            mark,
            result,
            when: item["completed_at_unix"]
                .as_i64()
                .or_else(|| item["accepted_at_unix"].as_i64())
                .map_or_else(|| "—".into(), |at| ago(now, at)),
        }
    }
}

/// The program and subcommand an operation ran, never its arguments, or the
/// kind of operation. `ops show` has the whole command.
fn ran(item: &Value) -> String {
    let command = &item["command"];
    let words: Vec<String> = ["program", "summary"]
        .iter()
        .filter_map(|part| text(&command[*part]))
        .collect();
    if words.is_empty() {
        return field(item, "kind").replace('_', " ");
    }
    let words = clean(&words.join(" "))
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if words.chars().count() <= COMMAND_WIDTH {
        return words;
    }
    words.chars().take(COMMAND_WIDTH - 1).collect::<String>() + "…"
}

/// `ops ls`.
pub(super) fn list(value: &Value, finish: &Finish) -> String {
    let paint = finish.paint;
    let bin = proofstorm_app::command_name();
    let items = value["items"].as_array().cloned().unwrap_or_default();
    if items.is_empty() {
        return format!("  {}\n", paint.bold("No recorded operations"));
    }
    let rows: Vec<Row> = items
        .iter()
        .map(|item| Row::read(item, finish.now))
        .collect();
    let width = |pick: fn(&Row) -> &str, title: &str| {
        rows.iter()
            .map(|row| pick(row).chars().count())
            .max()
            .unwrap_or(0)
            .max(title.len())
    };
    let id_width = width(|row| &row.id, "OPERATION");
    let component_width = width(|row| &row.components, "COMPONENT");
    let command_width = width(|row| &row.command, "COMMAND");
    let result_width = width(|row| &row.result, "RESULT") + 2;
    let mut out = format!(
        "  {}\n",
        paint.dim(&format!(
            "{:id_width$}   {:component_width$}   {:command_width$}   {:result_width$}   WHEN",
            "OPERATION", "COMPONENT", "COMMAND", "RESULT"
        ))
    );
    for row in &rows {
        let pad = " ".repeat(result_width - 2 - row.result.chars().count());
        let _ = writeln!(
            out,
            "  {:id_width$}   {:component_width$}   {:command_width$}   {} {}{pad}   {}",
            row.id,
            row.components,
            row.command,
            row.mark.icon(paint),
            row.result,
            if row.when == "—" {
                paint.dim(&row.when)
            } else {
                row.when.clone()
            }
        );
    }
    let mut next = vec![(format!("{bin} ops show OPERATION"), "see its output")];
    if let Some(cursor) = value["next_cursor"].as_str() {
        next.push((
            format!("{bin} ops ls CELL --cursor {cursor}"),
            "older operations",
        ));
    }
    out + &finish.next(&next)
}

/// The command as typed: arguments that need it are quoted.
fn command_line(request: &Value) -> Option<String> {
    let argv: Vec<String> = request["argv"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|arg| {
            if !arg.is_empty()
                && arg
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_./:=@,+%".contains(c))
            {
                arg.to_owned()
            } else {
                format!("'{}'", arg.replace('\'', r"'\''"))
            }
        })
        .collect();
    if !argv.is_empty() {
        return Some(clean(&argv.join(" ")));
    }
    let script = request["script"]
        .as_str()
        .filter(|script| !script.trim().is_empty())?;
    let mut lines = script.trim().lines();
    let first = clean(lines.next().unwrap_or_default());
    Some(if lines.next().is_some() {
        format!("{first} …")
    } else {
        first
    })
}

/// Command output may hold terminal controls; keep only text, newlines and tabs.
fn clean(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect()
}

fn text(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn field(value: &Value, name: &str) -> String {
    value[name].as_str().unwrap_or("unknown").to_owned()
}
