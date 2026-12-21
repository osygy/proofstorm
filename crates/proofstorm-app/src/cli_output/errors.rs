//! Errors on a terminal: a red ✗ headline, why it happened, then what to run.
//! Messages follow the codebase's "what happened; what to do" form, so the
//! part before the first "; " is the headline and the rest is the advice.
//! Commands named in the advice are shown in cyan. Piped output stays plain.
use super::screen::{self, Paint};
use std::{fmt::Write as _, io::Write as _};

/// Marks the start and end of a command inside text being wrapped. Never shown.
const START: char = '\u{e000}';
const END: char = '\u{e001}';

/// An error laid out for a terminal.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Message {
    pub(super) headline: String,
    /// Why it happened: the error's causes.
    pub(super) causes: Vec<String>,
    /// What to do, in a sentence.
    pub(super) advice: Option<String>,
    /// Commands to run: (command, what it does).
    pub(super) next: Vec<(String, String)>,
}

impl Message {
    /// Splits "what happened; what to do" and keeps the causes beneath it.
    pub(super) fn from_chain(mut messages: impl Iterator<Item = String>) -> Self {
        let first = messages.next().unwrap_or_default();
        let (headline, advice) = match first.split_once("; ") {
            Some((headline, advice)) => (headline, Some(sentence(advice))),
            None => (first.as_str(), None),
        };
        Self {
            headline: capitalize(headline),
            causes: messages.collect(),
            advice,
            next: Vec::new(),
        }
    }

    pub(super) fn render(&self, paint: Paint, columns: usize) -> String {
        let room = Some(columns.saturating_sub(5).max(20));
        let mut text = String::new();
        for (index, line) in screen::wrap(&self.headline, room).iter().enumerate() {
            let lead = if index == 0 {
                paint.red("✗")
            } else {
                " ".into()
            };
            let _ = writeln!(text, "  {lead} {}", paint.bold(line));
        }
        for line in self
            .causes
            .iter()
            .flat_map(|cause| screen::wrap(cause, room))
        {
            let _ = writeln!(text, "    {}", paint.dim(&line));
        }
        if let Some(advice) = &self.advice {
            for line in screen::wrap(&mark_commands(advice), room) {
                let _ = writeln!(text, "    {}", show_commands(&line, paint));
            }
        }
        if !self.next.is_empty() {
            let width = self
                .next
                .iter()
                .map(|(command, _)| command.chars().count())
                .max()
                .unwrap_or(0);
            text.push('\n');
            for (index, (command, why)) in self.next.iter().enumerate() {
                let lead = if index == 0 {
                    format!("  {}  ", paint.dim("Next"))
                } else {
                    " ".repeat(8)
                };
                let pad = " ".repeat(width - command.chars().count() + 3);
                let line = format!("{lead}{}{pad}{}", paint.cyan(command), paint.dim(why));
                let _ = writeln!(text, "{}", line.trim_end());
            }
        }
        text
    }
}

/// A failure the command's summary already showed. A terminal gets no second
/// message; piped output still gets the line, and the exit status is 1.
#[derive(Debug)]
pub struct Shown(pub String);

impl std::fmt::Display for Shown {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Shown {}

/// Prints a command's error. Piped output keeps the conventional "Error:"
/// prefix for logs.
pub fn print_error(error: &anyhow::Error) {
    if error.downcast_ref::<Shown>().is_some() && super::terminal() {
        return;
    }
    let messages = error.chain().map(ToString::to_string);
    let text = if super::terminal() {
        let mut text = String::new();
        if screen::DREW_STEPS.load(std::sync::atomic::Ordering::Relaxed) {
            text.push('\n');
        }
        text + &for_terminal(error).render(Paint::for_terminal(true), super::columns())
    } else {
        let mut messages = messages;
        let mut text = format!("Error: {}\n", messages.next().unwrap_or_default());
        for message in messages {
            let _ = writeln!(text, "  {message}");
        }
        text
    };
    let _ = std::io::stderr().lock().write_all(text.as_bytes());
}

/// The error as a terminal shows it. A missing cell or operation gets the
/// command that lists them; shared messages stay free of CLI advice.
pub(super) fn for_terminal(error: &anyhow::Error) -> Message {
    let mut message = Message::from_chain(error.chain().map(ToString::to_string));
    if message.advice.is_none() {
        let bin = proofstorm_app::command_name();
        message.advice = match missing(error) {
            Some("cell" | "instance") => Some(format!("Run {bin} ls to see your cells.")),
            Some("operation") => Some(format!("Run {bin} ops ls CELL to see a cell's operations.")),
            _ => None,
        };
    }
    message
}

/// What kind of record wasn't found, such as "cell".
fn missing(error: &anyhow::Error) -> Option<&str> {
    error.chain().find_map(|cause| {
        if let Some(proofstorm_store::StoreError::NotFound { resource, .. }) = cause.downcast_ref()
        {
            return Some(*resource);
        }
        // The app error keeps the store's message: `cell "demo" was not found`.
        let app = cause.downcast_ref::<proofstorm_app::Error>()?;
        (app.kind == proofstorm_app::ErrorKind::Missing)
            .then(|| app.message.split_once(" \"").map(|(resource, _)| resource))
            .flatten()
    })
}

/// Prints an argument error in the same shape as other errors, then exits.
/// Help pages (also shown for a bare command group such as `storm ops`),
/// version requests and piped output keep clap's own rendering.
pub fn exit_usage_error(error: &clap::Error, args: &[String]) -> ! {
    let help = error.kind() == clap::error::ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand;
    if help || !error.use_stderr() || !super::terminal() {
        error.exit();
    }
    let message = usage_message(error, args, proofstorm_app::command_name());
    let text = message.render(Paint::for_terminal(true), super::columns());
    let _ = std::io::stderr().lock().write_all(text.as_bytes());
    std::process::exit(error.exit_code());
}

/// Rebuilds clap's error from its context. `args` are the words after the program.
pub(super) fn usage_message(error: &clap::Error, args: &[String], bin: &str) -> Message {
    use clap::error::{ContextKind, ErrorKind};
    let text = |kind| context_text(error, kind);
    let list = |kind| context_list(error, kind);
    let usage = text(ContextKind::Usage).map(|usage| clean_usage(&usage, bin));
    let path = command_path(args, bin);
    let help = (format!("{path} --help"), "see what it takes".to_owned());
    let argument = text(ContextKind::InvalidArg).map(|arg| placeholder(&arg));
    let mut message = Message::default();
    match error.kind() {
        ErrorKind::InvalidSubcommand if text(ContextKind::InvalidSubcommand).is_some() => {
            let typed = text(ContextKind::InvalidSubcommand).unwrap_or_default();
            // Clap lists its closest match last.
            let best = list(ContextKind::SuggestedSubcommand).pop();
            message = unknown_command(&typed, best.as_deref(), args, bin);
        }
        ErrorKind::UnknownArgument => {
            message.headline = format!(
                "{path} doesn't take {}",
                argument.unwrap_or_else(|| "that argument".into())
            );
            if let Some(best) = list(ContextKind::SuggestedArg).pop() {
                message.causes.push(format!("Did you mean {best}?"));
            }
            message.next.push(help);
        }
        ErrorKind::MissingRequiredArgument => {
            let missing: Vec<String> = list(ContextKind::InvalidArg)
                .iter()
                .map(|arg| placeholder(arg))
                .collect();
            message.headline = format!("{path} needs {}", missing.join(" and "));
            if let Some(usage) = &usage {
                message.causes.push(format!("Usage: {usage}"));
            }
            message.next.push(help);
        }
        ErrorKind::InvalidValue | ErrorKind::ValueValidation => {
            let value = text(ContextKind::InvalidValue).unwrap_or_default();
            message.headline = format!(
                "{value:?} isn't a valid {}",
                argument.unwrap_or_else(|| "value".into())
            );
            if let Some(cause) = std::error::Error::source(error) {
                message.causes.push(cause.to_string());
            }
            let valid = list(ContextKind::ValidValue);
            if !valid.is_empty() {
                message.causes.push(format!("Use {}.", or_list(&valid)));
            }
            message.next.push(help);
        }
        ErrorKind::ArgumentConflict => {
            let prior = list(ContextKind::PriorArg)
                .first()
                .map_or_else(|| "another argument".into(), |arg| placeholder(arg));
            message.headline = format!(
                "{} can't be used with {prior}",
                argument.unwrap_or_else(|| "that argument".into())
            );
            message.next.push(help);
        }
        _ => {
            // Messages built by the CLI itself, such as an unknown help topic.
            let rendered = error.render().to_string();
            let first = rendered
                .lines()
                .next()
                .unwrap_or_default()
                .trim_start_matches("error: ");
            message = Message::from_chain(std::iter::once(first.to_owned()));
            if usage.is_some() {
                message.next.push(help);
            }
        }
    }
    message
}

/// The command the arguments name, such as "storm agent open". Flags are skipped.
fn command_path(args: &[String], bin: &str) -> String {
    let mut command = crate::cli::command_tree();
    let mut path = vec![bin.to_owned()];
    for arg in args.iter().filter(|arg| !arg.starts_with('-')) {
        let Some(sub) = command.find_subcommand(arg).cloned() else {
            break;
        };
        path.push(sub.get_name().to_owned());
        command = sub;
    }
    path.join(" ")
}

fn context_text(error: &clap::Error, kind: clap::error::ContextKind) -> Option<String> {
    match error.get(kind) {
        Some(clap::error::ContextValue::String(text)) => Some(text.clone()),
        Some(clap::error::ContextValue::StyledStr(text)) => Some(text.to_string()),
        _ => None,
    }
}

fn context_list(error: &clap::Error, kind: clap::error::ContextKind) -> Vec<String> {
    match error.get(kind) {
        Some(clap::error::ContextValue::Strings(items)) => items.clone(),
        Some(clap::error::ContextValue::String(item)) => vec![item.clone()],
        _ => Vec::new(),
    }
}

/// "Did you mean status?", with the corrected command to run.
fn unknown_command(typed: &str, best: Option<&str>, args: &[String], bin: &str) -> Message {
    let mut message = Message {
        headline: format!("Unknown command {typed}"),
        ..Message::default()
    };
    if let Some(best) = best {
        message.causes.push(format!("Did you mean {best}?"));
        let fixed: Vec<&str> = args
            .iter()
            .map(|arg| if arg == typed { best } else { arg.as_str() })
            .collect();
        message
            .next
            .push((format!("{bin} {}", fixed.join(" ")), String::new()));
    } else {
        message
            .next
            .push((format!("{bin} help"), "list the commands".into()));
    }
    message
}

/// "Usage: storm status --home <HOME> <CELL>" becomes "storm status CELL":
/// launchers supply --home, and angle brackets are noise.
fn clean_usage(usage: &str, bin: &str) -> String {
    let usage = usage.trim().trim_start_matches("Usage:").trim();
    let mut words: Vec<String> = Vec::new();
    let mut tokens = usage.split_whitespace().peekable();
    while let Some(token) = tokens.next() {
        if token == "--home" {
            tokens.next();
            continue;
        }
        if token == "[OPTIONS]" {
            continue;
        }
        words.push(placeholder(token));
    }
    if let Some(first) = words.first_mut() {
        bin.clone_into(first);
    }
    words.join(" ")
}

/// "<CELL>" → "CELL", "--wait <WAIT>" → "--wait", "<COMMAND>..." → "COMMAND...".
fn placeholder(arg: &str) -> String {
    let arg = arg.split(' ').next().unwrap_or(arg);
    arg.replace(['<', '>'], "")
}

/// "a, b or c".
fn or_list(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [only] => only.clone(),
        [rest @ .., last] => format!("{} or {last}", rest.join(", ")),
    }
}

/// Upper-cases a plain first word; names, paths and flags keep their case.
fn capitalize(text: &str) -> String {
    let first = text.split(' ').next().unwrap_or_default();
    let names = [proofstorm_app::command_name(), "storm", "proofstorm"];
    if first.is_empty() || !first.chars().all(|c| c.is_ascii_lowercase()) || names.contains(&first)
    {
        return text.to_owned();
    }
    let mut chars = text.chars();
    chars
        .next()
        .map(|c| c.to_ascii_uppercase())
        .into_iter()
        .chain(chars)
        .collect()
}

/// Advice reads as a sentence: capitalized, with a full stop.
fn sentence(text: &str) -> String {
    let mut text = capitalize(text.trim());
    if !text.ends_with(['.', '!', '?']) {
        text.push('.');
    }
    text
}

/// Marks each "storm COMMAND [--flag] [PLACEHOLDER]" so wrapping keeps it on one
/// line and painting can color it. Words must name real commands.
pub(super) fn mark_commands(text: &str) -> String {
    let tree = crate::cli::command_tree();
    let names = [proofstorm_app::command_name(), "storm", "proofstorm"];
    let words: Vec<&str> = text.split(' ').collect();
    let mut out: Vec<String> = Vec::new();
    let mut index = 0;
    while index < words.len() {
        let word = words[index];
        if !names.contains(&word) {
            out.push(word.to_owned());
            index += 1;
            continue;
        }
        // Extend over subcommands, then flags and PLACEHOLDERS, stopping at punctuation.
        let mut command = tree.clone();
        let mut end = index + 1;
        let mut tail = String::new();
        let mut subcommands = 0;
        while end < words.len() {
            let raw = words[end];
            let bare = raw.trim_end_matches([',', '.', ';', ':', ')']);
            // "storm help up": help takes command names as its topic.
            let scope = if command.get_name() == "help" {
                &tree
            } else {
                &command
            };
            let known = scope
                .get_subcommands()
                .find(|sub| sub.get_name() == bare)
                .cloned();
            let fits = if let Some(sub) = known {
                command = sub;
                subcommands += 1;
                true
            } else {
                (bare.starts_with("--") && bare.len() > 2)
                    || (bare.len() > 1 && bare.chars().all(|c| c.is_ascii_uppercase() || c == '_'))
            };
            if !fits {
                break;
            }
            end += 1;
            if bare.len() < raw.len() {
                raw[bare.len()..].clone_into(&mut tail);
                break;
            }
        }
        if subcommands == 0 {
            out.push(word.to_owned());
            index += 1;
            continue;
        }
        let mut joined = words[index..end].join("\u{a0}");
        joined.truncate(joined.len() - tail.len());
        out.push(format!("{START}{joined}{END}{tail}"));
        index = end;
    }
    out.join(" ")
}

/// Paints marked commands cyan and restores their spaces.
pub(super) fn show_commands(line: &str, paint: Paint) -> String {
    let mut text = String::new();
    let mut rest = line;
    while let Some(start) = rest.find(START) {
        text.push_str(&rest[..start]);
        let after = &rest[start + START.len_utf8()..];
        let end = after.find(END).unwrap_or(after.len());
        text.push_str(&paint.cyan(&after[..end].replace('\u{a0}', " ")));
        rest = after.get(end + END.len_utf8()..).unwrap_or_default();
    }
    text.push_str(rest);
    text.replace('\u{a0}', " ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(args: &[&str]) -> Message {
        let input = std::iter::once("storm")
            .chain(args.iter().copied())
            .map(Into::into);
        let error = crate::cli::try_parse_from(input, "storm")
            .err()
            .expect("arguments should be refused");
        let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        usage_message(&error, &args, "storm")
    }

    fn message(headline: &str, causes: &[&str], next: &[(&str, &str)]) -> Message {
        Message {
            headline: headline.into(),
            causes: causes.iter().map(|cause| (*cause).into()).collect(),
            advice: None,
            next: next
                .iter()
                .map(|(command, why)| ((*command).into(), (*why).into()))
                .collect(),
        }
    }

    #[test]
    fn argument_errors_say_what_was_wrong_and_what_to_run() {
        let help = |path: &str| (format!("{path} --help"), "see what it takes".to_owned());
        assert_eq!(
            usage(&["stauts", "demo"]),
            message(
                "Unknown command stauts",
                &["Did you mean status?"],
                &[("storm status demo", "")]
            )
        );
        assert_eq!(
            usage(&["launch"]),
            message(
                "Unknown command launch",
                &[],
                &[("storm help", "list the commands")]
            )
        );
        let mut missing = message(
            "storm status needs CELL",
            &["Usage: storm status CELL [COMPONENT]"],
            &[],
        );
        missing.next.push(help("storm status"));
        assert_eq!(usage(&["status"]), missing);
        assert_eq!(
            usage(&["exec", "demo", "node"]).causes,
            ["Usage: storm exec CELL COMPONENT -- COMMAND..."]
        );
        assert_eq!(
            usage(&["setup", "--yes"]).headline,
            "storm setup needs --recreate"
        );
        let agent = usage(&["agent", "open", "cursor"]);
        assert_eq!(agent.headline, "\"cursor\" isn't a valid AGENT");
        assert_eq!(agent.next, [help("storm agent open")]);
        assert_eq!(agent.causes, ["Use codex, opencode or claude."]);
        let wait = usage(&["up", "cell.json", "--wait", "500"]);
        assert_eq!(wait.headline, "\"500\" isn't a valid --wait");
        assert_eq!(wait.causes, ["500 is not in 0..=120"]);
        assert_eq!(
            usage(&["ls", "--all"]).headline,
            "storm ls doesn't take --all"
        );
        assert_eq!(
            usage(&["setup", "--prepare-only", "--prefetch-all"]).headline,
            "--prepare-only can't be used with --prefetch-all"
        );
        let topic = usage(&["help", "frobnicate"]);
        assert_eq!(topic.headline, "Unknown command \"frobnicate\"");
        assert_eq!(topic.advice.as_deref(), Some("Run storm help."));
    }

    #[test]
    fn errors_split_what_happened_from_what_to_do() {
        let error = anyhow::anyhow!("port 6550 is in use by another process")
            .context("runtime start incomplete; retry storm start (saved storage is retained)");
        let message = Message::from_chain(error.chain().map(ToString::to_string));
        assert_eq!(message.headline, "Runtime start incomplete");
        assert_eq!(message.causes, ["port 6550 is in use by another process"]);
        assert_eq!(
            message.advice.as_deref(),
            Some("Retry storm start (saved storage is retained).")
        );
        assert_eq!(
            message.render(Paint { color: false }, 80),
            "  ✗ Runtime start incomplete\n    port 6550 is in use by another process\n    Retry storm start (saved storage is retained).\n"
        );
        let colored = message.render(Paint { color: true }, 80);
        assert!(
            colored.contains("\x1b[31m✗\x1b[0m") && colored.contains("\x1b[36mstorm start\x1b[0m")
        );
        // Names, paths and flags keep their case.
        assert_eq!(capitalize("cell.json isn't valid"), "cell.json isn't valid");
        assert_eq!(
            capitalize("--home must be absolute"),
            "--home must be absolute"
        );
        assert_eq!(capitalize("storm setup refused"), "storm setup refused");
    }

    #[test]
    fn a_missing_cell_or_operation_says_how_to_list_them() {
        let bin = proofstorm_app::command_name();
        let cell = anyhow::Error::from(proofstorm_app::Error::missing(
            "cell \"demo\" was not found",
            None,
        ));
        let message = for_terminal(&cell);
        assert_eq!(message.headline, "Cell \"demo\" was not found");
        assert_eq!(
            message.advice,
            Some(format!("Run {bin} ls to see your cells."))
        );
        let operation = anyhow::Error::from(proofstorm_store::StoreError::NotFound {
            resource: "operation",
            id: "exec-1".into(),
        });
        assert!(
            for_terminal(&operation)
                .advice
                .unwrap()
                .contains("ops ls CELL")
        );
        // Advice in the message itself wins.
        let advised = anyhow::anyhow!("cell \"demo\" was not found; check the name");
        assert_eq!(
            for_terminal(&advised).advice.as_deref(),
            Some("Check the name.")
        );
    }

    #[test]
    fn only_real_commands_are_marked_and_wrapping_keeps_them_whole() {
        let shown = |text: &str| show_commands(&mark_commands(text), Paint { color: true });
        assert_eq!(
            shown("Run storm start to resume, or storm stop to finish shutdown."),
            "Run \x1b[36mstorm start\x1b[0m to resume, or \x1b[36mstorm stop\x1b[0m to finish shutdown."
        );
        assert_eq!(
            shown("Run storm setup --recreate to replace the runtime"),
            "Run \x1b[36mstorm setup --recreate\x1b[0m to replace the runtime"
        );
        assert_eq!(
            shown("See storm help up for the format."),
            "See \x1b[36mstorm help up\x1b[0m for the format."
        );
        assert_eq!(
            shown("Run storm agent open without --desktop"),
            "Run \x1b[36mstorm agent open\x1b[0m without --desktop"
        );
        assert_eq!(shown("a storm is coming"), "a storm is coming");
        let advice = Message {
            headline: "Runtime is stopping".into(),
            advice: Some("Run storm start to resume, or storm stop to finish shutdown.".into()),
            ..Message::default()
        };
        assert_eq!(
            advice.render(Paint { color: false }, 40),
            "  ✗ Runtime is stopping\n    Run storm start to resume, or\n    storm stop to finish shutdown.\n"
        );
    }
}
