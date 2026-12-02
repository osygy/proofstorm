//! Cells for people: `ls` as an aligned table, and `status` (also the end of
//! `up` and `sync`) as one summary line, then only what needs attention.
use super::{Finish, screen::Paint};
use proofstorm_core::ComponentConditionReason;
use serde_json::Value;
use std::fmt::Write as _;

/// Component kinds as people say them, in the order a payment stack reads.
const KINDS: &[(&str, &str)] = &[
    ("bitcoin", "Bitcoin"),
    ("lightning", "Lightning"),
    ("ark_server", "Ark"),
    ("spark_server", "Spark"),
    ("payment_processor", "Payments"),
    ("mint", "Mints"),
    ("wallet", "Wallets"),
    ("oracle", "Oracles"),
    ("proxy", "Proxies"),
    ("database", "Databases"),
    ("identity_provider", "Identity"),
    ("workspace", "Workspace"),
];

/// Room for component names on one line of a status summary.
const NAMES_WIDTH: usize = 56;

/// One `ls` row, read from a cell's environment entry.
struct Row {
    name: String,
    phase: String,
    components: String,
    activity: String,
    problems: Vec<String>,
}

impl Row {
    fn read(cell: &Value, now: i64) -> Self {
        let runtime = &cell["runtime"];
        let count = cell["components"]["items"].as_array().map_or(0, Vec::len);
        // ls pages each cell's components; a cursor means there are more.
        let paged = cell["components"]["next_cursor"].is_string();
        Self {
            name: text(&cell["handle"]["name"]).unwrap_or_else(|| field(cell, "id")),
            phase: phase(runtime, &cell["handle"]),
            components: format!("{count}{}", if paged { "+" } else { "" }),
            activity: cell["last_recorded_activity_at_unix"]
                .as_i64()
                .map_or_else(|| "—".into(), |at| ago(now, at)),
            problems: ["error", "message"]
                .iter()
                .filter_map(|key| text(&runtime[*key]))
                .chain(text(&cell["read_error"]))
                .collect(),
        }
    }
}

/// `storm ls`.
pub(super) fn list(value: &Value, finish: &Finish) -> String {
    let paint = finish.paint;
    let bin = proofstorm_app::command_name();
    let rows: Vec<Row> = value["cells"]["items"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|cell| Row::read(cell, finish.now))
        .collect();
    let more = value["cells"]["next_cursor"].as_str();
    if rows.is_empty() && more.is_none() {
        return format!("  {}\n", paint.bold("No cells yet"))
            + &finish.next(&[(format!("{bin} up FILE"), "create a cell from a JSON spec")]);
    }
    let widest =
        |part: fn(&Row) -> &str| rows.iter().map(|row| width(part(row))).max().unwrap_or(0);
    let name_width = widest(|row| &row.name).max(4);
    let phase_width = widest(|row| &row.phase).max(3) + 2;
    let mut out = format!(
        "  {}\n",
        paint.dim(&format!(
            "{:name_width$}  {:phase_width$}  COMPONENTS   LAST ACTIVITY",
            "CELL", "STATE"
        ))
    );
    for row in &rows {
        let pad = " ".repeat(phase_width - 2 - width(&row.phase));
        let activity = if row.activity == "—" {
            paint.dim("—")
        } else {
            row.activity.clone()
        };
        let _ = writeln!(
            out,
            "  {:name_width$}  {} {}{pad}  {:>10}   {activity}",
            row.name,
            dot(paint, &row.phase),
            row.phase,
            row.components,
        );
        for problem in &row.problems {
            let _ = writeln!(out, "  {}", paint.dim(&format!("  {problem}")));
        }
    }
    out.push_str(&tally(&rows, paint));
    let mut next = vec![(format!("{bin} status CELL"), "see a cell's components")];
    if let Some(cursor) = more {
        next.push((format!("{bin} ls --cursor {cursor}"), "more cells"));
    }
    out + &finish.next(&next)
}

/// "11 cells · all ready" or "3 cells · 1 ready, 2 need attention".
fn tally(rows: &[Row], paint: Paint) -> String {
    let ready = rows.iter().filter(|row| row.phase == "ready").count();
    let count = format!(
        "{} cell{}",
        rows.len(),
        if rows.len() == 1 { "" } else { "s" }
    );
    let state = if ready == rows.len() {
        "all ready".to_owned()
    } else {
        let waiting = rows.len() - ready;
        format!(
            "{ready} ready, {waiting} need{} attention",
            if waiting == 1 { "s" } else { "" }
        )
    };
    format!(
        "\n  {} {}\n",
        paint.bold(&count),
        paint.dim(&format!("· {state}"))
    )
}

/// `storm status CELL`, and the end of `up` and `sync`.
pub(super) fn status(value: &Value, finish: &Finish) -> String {
    let paint = finish.paint;
    let bin = proofstorm_app::command_name();
    let runtime = &value["runtime"];
    let name = text(&value["cell"]["name"]).unwrap_or_else(|| "cell".into());
    let phase = runtime["phase"]
        .as_str()
        .or_else(|| value["cell"]["phase"].as_str())
        .unwrap_or("unknown")
        .replace('_', " ");
    let components = runtime["components"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let waiting: Vec<&Value> = components.iter().filter(|c| c["ready"] != true).collect();
    let mut out = format!("  {}  {} {phase}", paint.bold(&name), dot(paint, &phase));
    if !components.is_empty() {
        let total = components.len();
        let summary = if waiting.is_empty() {
            format!(
                "{total} component{}, all ready",
                if total == 1 { "" } else { "s" }
            )
        } else {
            format!(
                "{} of {total} component{} need{} attention",
                waiting.len(),
                if total == 1 { "" } else { "s" },
                if waiting.len() == 1 { "s" } else { "" }
            )
        };
        let _ = write!(out, " {}", paint.dim(&format!("· {summary}")));
    }
    out.push('\n');
    for key in ["message", "error"] {
        if let Some(message) = text(&runtime[key]) {
            let _ = writeln!(out, "  {}", paint.dim(&message));
        }
    }
    if let Some(error) = text(&value["reconciliation_error"]) {
        let _ = writeln!(out, "  {} {}", paint.yellow("!"), error);
    }
    if waiting.is_empty() {
        out.push_str(&groups(&components, paint));
    } else {
        out.push_str(&attention(&components, &waiting, paint));
    }
    if let Some(storage) = runtime["retained_storage"]
        .as_object()
        .filter(|s| !s.is_empty())
    {
        let names: Vec<&str> = storage.keys().map(String::as_str).collect();
        let _ = writeln!(
            out,
            "\n  {}",
            paint.dim(&format!("Retained storage: {}", names.join(", ")))
        );
    }
    if phase == "ready" && waiting.is_empty() {
        out + &finish.next(&[
            (
                format!("{bin} connect {name} COMPONENT --dir DIR"),
                "open components to outside tools",
            ),
            (format!("{bin} ops ls {name}"), "recent operations"),
        ])
    } else if phase == "closed" {
        out
    } else {
        out + &finish.next(&[(format!("{bin} status {name}"), "check again")])
    }
}

/// Every component ready: one line per kind.
fn groups(components: &[Value], paint: Paint) -> String {
    let mut out = String::new();
    let mut kinds: Vec<(String, Vec<String>)> = Vec::new();
    for component in components {
        let kind = field(component, "kind");
        let label = KINDS.iter().find(|(key, _)| *key == kind).map_or_else(
            || capitalize(&kind.replace('_', " ")),
            |(_, label)| (*label).to_owned(),
        );
        let id = field(component, "id");
        match kinds.iter_mut().find(|(existing, _)| *existing == label) {
            Some((_, ids)) => ids.push(id),
            None => kinds.push((label, vec![id])),
        }
    }
    let order = |label: &str| {
        KINDS
            .iter()
            .position(|(_, l)| *l == label)
            .unwrap_or(KINDS.len())
    };
    kinds.sort_by_key(|(label, _)| order(label));
    if !kinds.is_empty() {
        out.push('\n');
    }
    for (label, ids) in kinds {
        let _ = writeln!(
            out,
            "  {label:<12}{}   {}",
            paint.dim(&format!("{:>3}", ids.len())),
            names(&ids, paint)
        );
    }
    out
}

/// Something isn't ready: each such component with why, then the rest.
fn attention(components: &[Value], waiting: &[&Value], paint: Paint) -> String {
    let id_width = components
        .iter()
        .map(|c| width(&field(c, "id")))
        .max()
        .unwrap_or(0)
        .min(24)
        + 2;
    let mut out = String::from("\n");
    for component in waiting {
        let id = field(component, "id");
        let (failing, why, detail) = reason(component);
        let icon = if failing {
            paint.red("✗")
        } else {
            paint.yellow("◌")
        };
        let _ = writeln!(out, "  {icon} {id:<id_width$}{why}");
        if let Some(detail) = detail.filter(|detail| *detail != why) {
            let _ = writeln!(out, "    {}{}", " ".repeat(id_width), paint.dim(&detail));
        }
    }
    let ready: Vec<String> = components
        .iter()
        .filter(|c| c["ready"] == true)
        .map(|c| field(c, "id"))
        .collect();
    if ready.len() <= 3 {
        for id in &ready {
            let _ = writeln!(
                out,
                "  {} {id:<id_width$}{}",
                paint.green("✓"),
                paint.dim("ready")
            );
        }
    } else {
        let label = format!("{} ready", ready.len());
        let width = id_width.max(width(&label) + 2);
        let _ = writeln!(
            out,
            "  {} {label:<width$}{}",
            paint.green("✓"),
            names(&ready, paint)
        );
    }
    out
}

/// Why a component isn't ready: whether it is failing (not just waiting), a
/// short phrase, and the condition's own message.
fn reason(component: &Value) -> (bool, String, Option<String>) {
    let conditions: Vec<&Value> = component["conditions"]
        .as_array()
        .map(|conditions| conditions.iter().filter(|c| c["state"] != "true").collect())
        .unwrap_or_default();
    let parsed = |condition: &Value| {
        serde_json::from_value::<ComponentConditionReason>(condition["reason"].clone()).ok()
    };
    // A failing condition explains more than the aggregate "not ready".
    let chosen = conditions
        .iter()
        .find(|c| parsed(c).is_some_and(ComponentConditionReason::blocks_startup))
        .or_else(|| {
            conditions
                .iter()
                .find(|c| c["condition_type"] != "component_ready")
        })
        .or_else(|| conditions.first());
    let Some(condition) = chosen else {
        return (false, "not ready".into(), None);
    };
    let reason = parsed(condition);
    let failing = reason.is_some_and(ComponentConditionReason::blocks_startup);
    let why = reason.map_or_else(
        || field(condition, "reason").replace('_', " "),
        |reason| phrase(reason).to_owned(),
    );
    let why = if why == "unknown" {
        "not ready".into()
    } else {
        why
    };
    let message = text(&condition["message"]);
    // "Waiting for mint" says it better than a general phrase.
    if reason == Some(ComponentConditionReason::DependenciesUnsatisfied)
        && let Some(message) = message
    {
        return (false, lowercase_first(&message), None);
    }
    (failing, why, message)
}

fn phrase(reason: ComponentConditionReason) -> &'static str {
    use ComponentConditionReason as R;
    match reason {
        R::ImagePullFailed | R::ImagePullBackoff => "can't pull its image",
        R::InvalidImageName => "has an invalid image name",
        R::ContainerConfigError => "has a container config error",
        R::ContainerCrashLoop => "keeps crashing",
        R::ContainerStartError => "can't start its container",
        R::ContainerExited => "exited",
        R::PodUnschedulable => "can't be scheduled",
        R::StoragePending => "waiting for storage",
        R::CredentialsMissing => "waiting for credentials",
        R::EndpointsMissing => "waiting for its service",
        R::ProtocolProbePending => "waiting to answer",
        R::ProtocolProbeFailed => "doesn't answer",
        R::DependenciesUnsatisfied => "waiting for what it depends on",
        R::WorkloadUnavailable => "starting",
        R::StaleRevision => "updating",
        R::IntentionallyStopped => "stopped",
        R::ControlUnavailable => "control unavailable",
        R::NotObserved => "not observed yet",
        _ => "not ready",
    }
}

/// "chain, chain-30, chain-31" or "cln-cdk, cln-hub +7 more", within one line.
fn names(ids: &[String], paint: Paint) -> String {
    let mut shown: Vec<&str> = Vec::new();
    let mut used = 0;
    for (index, id) in ids.iter().enumerate() {
        let left = ids.len() - index - 1;
        let reserve = if left > 0 { 10 } else { 0 };
        let cost = width(id) + if shown.is_empty() { 0 } else { 2 };
        if used + cost + reserve > NAMES_WIDTH && !shown.is_empty() {
            break;
        }
        shown.push(id);
        used += cost;
    }
    let hidden = ids.len() - shown.len();
    let mut out = shown.join(", ");
    if hidden > 0 {
        let _ = write!(out, " {}", paint.dim(&format!("+{hidden} more")));
    }
    out
}

/// A colored dot for a phase: green ready, red blocked, dim closed, yellow otherwise.
fn dot(paint: Paint, phase: &str) -> String {
    match phase {
        "ready" => paint.green("●"),
        "blocked" | "cleanup blocked" => paint.red("●"),
        "closed" | "not started" | "unknown" => paint.dim("●"),
        _ => paint.yellow("●"),
    }
}

/// A cell's phase, or why there is none.
fn phase(runtime: &Value, handle: &Value) -> String {
    if let Some(phase) = runtime["phase"].as_str() {
        return phase.replace('_', " ");
    }
    match runtime["state"].as_str() {
        Some("not_materialized") if handle["phase"] == "closed" => "closed".into(),
        Some("not_materialized") => "not started".into(),
        _ => "unknown".into(),
    }
}

/// "just now", "5 minutes ago", "3 hours ago", "15 days ago", "4 months ago".
pub(super) fn ago(now: i64, at: i64) -> String {
    let seconds = (now - at).max(0);
    let (count, unit) = match seconds {
        0..60 => return "just now".into(),
        60..3_600 => (seconds / 60, "minute"),
        3_600..86_400 => (seconds / 3_600, "hour"),
        86_400..5_184_000 => (seconds / 86_400, "day"),
        _ => (seconds / 2_592_000, "month"),
    };
    format!("{count} {unit}{} ago", if count == 1 { "" } else { "s" })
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

fn width(text: &str) -> usize {
    text.chars().count()
}

fn lowercase_first(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map(|c| c.to_ascii_lowercase())
        .into_iter()
        .chain(chars)
        .collect()
}

fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map(|c| c.to_ascii_uppercase())
        .into_iter()
        .chain(chars)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn plain() -> Finish {
        Finish {
            now: 1_796_166_800,
            ..Finish::default()
        }
    }

    fn cell(
        name: &str,
        phase: &str,
        components: usize,
        more: bool,
        activity: Option<i64>,
    ) -> Value {
        let items: Vec<Value> = (0..components)
            .map(|i| json!({"id": format!("c{i}")}))
            .collect();
        json!({"id": format!("cell-{name}"), "handle": {"name": name, "phase": "open"},
            "runtime": {"phase": phase, "state": "available"},
            "components": {"items": items, "next_cursor": if more { json!("c19") } else { Value::Null }},
            "last_recorded_activity_at_unix": activity})
    }

    #[test]
    fn ls_is_an_aligned_table_with_a_count_and_what_to_run_next() {
        let value = json!({"cells": {"items": [
            cell("qa", "ready", 20, true, Some(1_796_166_800 - 15 * 86_400)),
            cell("cdk-pr-3004", "blocked", 6, false, Some(1_796_166_800 - 3 * 3_600)),
            cell("fresh", "pending", 1, false, None),
        ], "next_cursor": null}});
        assert_eq!(
            list(&value, &plain()),
            [
                "  CELL         STATE      COMPONENTS   LAST ACTIVITY",
                "  qa           ● ready           20+   15 days ago",
                "  cdk-pr-3004  ● blocked           6   3 hours ago",
                "  fresh        ● pending           1   —",
                "",
                "  3 cells · 1 ready, 2 need attention",
                "",
                "  Next  proofstorm status CELL   see a cell's components",
                "",
            ]
            .join("\n")
        );
        let empty = list(
            &json!({"cells": {"items": [], "next_cursor": null}}),
            &plain(),
        );
        assert!(empty.starts_with("  No cells yet\n") && empty.contains("proofstorm up FILE"));
    }

    #[test]
    fn a_ready_cell_is_one_line_per_kind() {
        let value = json!({"cell": {"name": "qa"}, "runtime": {"phase": "ready", "components": [
            {"id": "chain", "kind": "bitcoin", "ready": true},
            {"id": "pg", "kind": "database", "ready": true},
            {"id": "mint-a", "kind": "mint", "ready": true},
            {"id": "lab", "kind": "something_new", "ready": true},
        ]}});
        let text = status(&value, &plain());
        assert!(
            text.starts_with("  qa  ● ready · 4 components, all ready\n\n"),
            "{text}"
        );
        // Known kinds in their reading order, then new kinds as they are named.
        assert!(
            text.contains(
                "  Bitcoin       1   chain\n  Mints         1   mint-a\n  Databases     1   pg\n  Something new  1   lab\n"
            ),
            "{text}"
        );
        assert!(text.contains("proofstorm connect qa COMPONENT --dir DIR"));
    }

    #[test]
    fn a_blocked_cell_shows_only_what_needs_attention() {
        let value = json!({"cell": {"name": "demo"}, "runtime": {"phase": "blocked",
            "message": "A component image could not be pulled", "components": [
            {"id": "chain", "kind": "bitcoin", "ready": true, "conditions": []},
            {"id": "mint", "kind": "mint", "ready": false, "conditions": [
                {"condition_type": "component_ready", "state": "false", "reason": "component_not_operational", "message": "not operational"},
                {"condition_type": "workload_ready", "state": "false", "reason": "image_pull_backoff", "message": "Back-off pulling image"}]},
            {"id": "wallet", "kind": "wallet", "ready": false, "conditions": [
                {"condition_type": "dependencies_ready", "state": "false", "reason": "dependencies_unsatisfied", "message": "Waiting for mint"}]},
        ]}});
        assert_eq!(
            status(&value, &plain()),
            [
                "  demo  ● blocked · 2 of 3 components need attention",
                "  A component image could not be pulled",
                "",
                "  ✗ mint    can't pull its image",
                "            Back-off pulling image",
                "  ◌ wallet  waiting for mint",
                "  ✓ chain   ready",
                "",
                "  Next  proofstorm status demo   check again",
                "",
            ]
            .join("\n")
        );
    }

    #[test]
    fn long_name_lists_end_with_a_count() {
        let ids: Vec<String> = (1..=12).map(|i| format!("wallet-cdk-{i}")).collect();
        let shown = names(&ids, Paint { color: false });
        assert!(
            shown.ends_with(" more") && shown.chars().count() <= NAMES_WIDTH + 2,
            "{shown}"
        );
        assert_eq!(ago(100, 100), "just now");
        assert_eq!(ago(3_700, 0), "1 hour ago");
        assert_eq!(ago(90 * 86_400, 0), "3 months ago");
    }
}
