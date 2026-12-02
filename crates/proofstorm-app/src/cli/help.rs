//! The main help page: commands grouped by task, each with what it takes.
//! Names, arguments and descriptions come from the clap tree; only the
//! grouping and examples are written here. Per-command help stays clap's.
use std::fmt::Write as _;

/// Every visible command belongs to one group; a test keeps this complete.
pub(super) const GROUPS: &[(&str, &[&str])] = &[
    ("Get started", &["setup", "gui", "agent open"]),
    (
        "Cells",
        &[
            "up", "ls", "status", "connect", "exec", "ops", "export", "rm",
        ],
    ),
    (
        "Runtime",
        &["start", "stop", "doctor", "config", "update", "version"],
    ),
];

/// Clap strips the styling when help isn't printed to a color terminal.
fn sgr(code: &str, text: &str) -> String {
    format!("\x1b[{code}m{text}\x1b[0m")
}

pub(super) fn main_page(tree: &clap::Command, program: &str) -> String {
    let tagline = tree
        .get_about()
        .map(ToString::to_string)
        .unwrap_or_default();
    let tagline = tagline
        .split_once(" — ")
        .map_or(tagline.as_str(), |(_, rest)| rest);
    let version = tree.get_version().unwrap_or_default();
    let mut page = format!(
        "  {}  {tagline} {}\n",
        sgr("1", program),
        sgr("2", &format!("· {version}"))
    );
    let rows: Vec<Vec<Row>> = GROUPS
        .iter()
        .map(|(_, paths)| paths.iter().map(|path| Row::read(tree, path)).collect())
        .collect();
    let width = rows.iter().flatten().map(Row::width).max().unwrap_or(0) + 3;
    for ((group, _), rows) in GROUPS.iter().zip(rows) {
        let _ = writeln!(page, "\n  {}", sgr("1", group));
        for row in rows {
            let mut aliases = String::new();
            for alias in &row.aliases {
                let _ = write!(aliases, "{} {}", sgr("2", ","), sgr("36", alias));
            }
            let args = if row.args.is_empty() {
                String::new()
            } else {
                format!(" {}", sgr("2", &row.args))
            };
            let _ = writeln!(
                page,
                "    {}{aliases}{args}{}{}",
                sgr("36", &row.name),
                " ".repeat(width - row.width()),
                row.about
            );
        }
    }
    let _ = writeln!(page, "\n  {}", sgr("1", "Examples"));
    for example in [
        "setup && {} gui",
        "up cell.json --name demo",
        "connect demo mint --dir mint-conn",
    ] {
        let _ = writeln!(page, "    {program} {}", example.replace("{}", program));
    }
    let globals: Vec<String> = tree
        .get_arguments()
        .filter(|arg| arg.is_global_set() && !arg.is_hide_set())
        .filter_map(|arg| {
            let long = arg.get_long()?;
            Some(match arg.get_value_names() {
                Some([value, ..]) if arg.get_action().takes_values() => format!("--{long} {value}"),
                _ => format!("--{long}"),
            })
        })
        .collect();
    let _ = write!(
        page,
        "\n  {}\n  {}\n",
        sgr(
            "2",
            &format!(
                "{program} COMMAND --help for details · {program} help advanced for overrides"
            )
        ),
        sgr("2", &format!("Global flags: {}", globals.join(", ")))
    );
    page
}

/// One command on the page: "update, upgrade", or "connect CELL COMPONENT...".
struct Row {
    name: String,
    aliases: Vec<String>,
    args: String,
    about: String,
}

impl Row {
    fn read(tree: &clap::Command, path: &str) -> Self {
        let mut command = tree;
        for name in path.split(' ') {
            command = command
                .find_subcommand(name)
                .unwrap_or_else(|| panic!("help lists {path}, which is not a command"));
        }
        let args: Vec<String> = command
            .get_positionals()
            .filter(|arg| arg.is_required_set() && !arg.is_hide_set())
            .map(|arg| {
                let name = arg
                    .get_value_names()
                    .and_then(|names| names.first())
                    .map_or_else(|| arg.get_id().as_str().to_uppercase(), ToString::to_string);
                let many = arg
                    .get_num_args()
                    .is_some_and(|range| range.max_values() > 1);
                format!(
                    "{}{name}{}",
                    if arg.is_last_set() { "-- " } else { "" },
                    if many { "..." } else { "" }
                )
            })
            .collect();
        let about = command
            .get_about()
            .map(ToString::to_string)
            .unwrap_or_default();
        Self {
            name: path.to_owned(),
            aliases: command.get_visible_aliases().map(str::to_owned).collect(),
            args: args.join(" "),
            about: about.trim_end_matches('.').to_owned(),
        }
    }

    /// Columns before the description.
    fn width(&self) -> usize {
        let count = |text: &str| text.chars().count();
        count(&self.name)
            + self
                .aliases
                .iter()
                .map(|alias| count(alias) + 2)
                .sum::<usize>()
            + if self.args.is_empty() {
                0
            } else {
                count(&self.args) + 1
            }
    }
}
