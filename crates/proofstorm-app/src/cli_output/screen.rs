//! The terminal display while a command runs. It starts as one transient
//! spinner line; once the command reports steps it becomes a step list that
//! stays on screen, each finished step with its result and time. Piped output
//! gets plain lines: no color, animation or cursor movement.
use proofstorm_app::report::Report;
use std::{
    fmt::Write as _,
    io::Write,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

const SPINNER: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
/// Step names are padded to this width so step results line up.
const NAME_WIDTH: usize = 17;
/// Where a step's time starts on a terminal at least this wide.
const TIME_COLUMN: usize = 66;

/// Set once a step list was drawn, so an error that follows starts on a new line.
pub(super) static DREW_STEPS: AtomicBool = AtomicBool::new(false);

/// ANSI styling, or plain text when color is off.
#[derive(Clone, Copy)]
pub(super) struct Paint {
    pub(super) color: bool,
}

impl Paint {
    /// Color only on a terminal, and never when `NO_COLOR` is set.
    pub(super) fn for_terminal(terminal: bool) -> Self {
        Self {
            color: terminal && std::env::var_os("NO_COLOR").is_none_or(|value| value.is_empty()),
        }
    }

    fn sgr(self, code: &str, text: &str) -> String {
        if self.color && !text.is_empty() {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_owned()
        }
    }

    pub(super) fn bold(self, text: &str) -> String {
        self.sgr("1", text)
    }
    pub(super) fn dim(self, text: &str) -> String {
        self.sgr("2", text)
    }
    pub(super) fn red(self, text: &str) -> String {
        self.sgr("31", text)
    }
    pub(super) fn green(self, text: &str) -> String {
        self.sgr("32", text)
    }
    pub(super) fn yellow(self, text: &str) -> String {
        self.sgr("33", text)
    }
    pub(super) fn cyan(self, text: &str) -> String {
        self.sgr("36", text)
    }
}

/// A report the display thread owns.
pub(super) enum Event {
    Plan(Vec<String>),
    Step(String),
    Detail(String),
    Done(String),
    Warning(String),
}

impl From<Report<'_>> for Event {
    fn from(report: Report) -> Self {
        // Reports may quote command output; never let it move the cursor.
        let clean = |text: &str| text.chars().filter(|c| !c.is_control()).collect();
        match report {
            Report::Plan(steps) => Self::Plan(steps.iter().map(|step| clean(step)).collect()),
            Report::Step(text) => Self::Step(clean(text)),
            Report::Detail(text) => Self::Detail(clean(text)),
            Report::Done(text) => Self::Done(clean(text)),
            Report::Warning(text) => {
                Self::Warning(text.lines().map(clean).collect::<Vec<String>>().join("\n"))
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Pending,
    Running,
    Done,
    Failed,
}

struct Step {
    name: String,
    state: State,
    detail: String,
    summary: String,
    started: Option<Instant>,
    ended: Option<Instant>,
}

enum Row {
    Step(Step),
    Warning(String),
}

impl Row {
    /// A finished row never changes, so it is drawn once and left alone.
    fn is_final(&self) -> bool {
        match self {
            Self::Step(step) => matches!(step.state, State::Done | State::Failed),
            Self::Warning(_) => true,
        }
    }
}

pub(super) struct Screen<W: Write> {
    out: W,
    animated: bool,
    paint: Paint,
    columns: fn() -> usize,
    label: String,
    steps: bool,
    rows: Vec<Row>,
    /// Rows before this index are on screen for good.
    live: usize,
    /// Lines drawn for the live rows, which the next frame redraws.
    drawn: usize,
    frame: usize,
    warnings: usize,
    /// Piped warnings wait for their step's line, so they print under it.
    held: Vec<String>,
}

impl<W: Write> Screen<W> {
    pub(super) fn new(
        out: W,
        animated: bool,
        paint: Paint,
        columns: fn() -> usize,
        label: &str,
    ) -> Self {
        Self {
            out,
            animated,
            paint,
            columns,
            label: label.to_owned(),
            steps: false,
            rows: Vec::new(),
            live: 0,
            drawn: 0,
            frame: 0,
            warnings: 0,
            held: Vec::new(),
        }
    }

    /// The first frame, drawn before any slow work starts.
    pub(super) fn start(&mut self, now: Instant) {
        if self.animated {
            self.draw(now);
        } else {
            self.line(&format!("{}...", self.label));
        }
    }

    pub(super) fn tick(&mut self, now: Instant) {
        self.frame += 1;
        self.draw(now);
    }

    pub(super) fn apply(&mut self, event: Event, now: Instant) {
        match event {
            Event::Plan(names) => {
                self.enter_steps();
                for name in names {
                    if !self.has_step(&name) {
                        self.rows.push(Row::Step(Step::new(name)));
                    }
                }
            }
            Event::Step(name) => {
                self.enter_steps();
                self.end_running(State::Done, now);
                let planned = |row: &Row| matches!(row, Row::Step(step) if step.name == name && step.state == State::Pending);
                if let Some(at) = self.rows.iter().position(planned) {
                    // Pending steps listed before this one were skipped.
                    let mut index = 0;
                    self.rows.retain(|row| {
                        index += 1;
                        index > at
                            || !matches!(row, Row::Step(step) if step.state == State::Pending)
                    });
                } else {
                    let at = self.first_pending();
                    self.rows.insert(at, Row::Step(Step::new(name.clone())));
                }
                if let Some(Row::Step(step)) = self.rows.iter_mut().find(|row| planned(row)) {
                    step.state = State::Running;
                    step.started = Some(now);
                }
            }
            Event::Detail(text) => {
                if let Some(step) = self.running() {
                    step.detail = text;
                } else if !self.steps && text != self.label {
                    self.label = text;
                    if !self.animated {
                        self.line(&format!("{}...", self.label));
                    }
                }
            }
            Event::Done(text) => {
                if let Some(step) = self.running() {
                    step.summary = text;
                }
            }
            Event::Warning(text) => {
                self.warnings += 1;
                if !self.animated {
                    let lines = self.warning_lines(&text, None);
                    if self.running_index().is_some() {
                        self.held.extend(lines);
                    } else {
                        for line in lines {
                            self.line(&line);
                        }
                    }
                } else if self.steps {
                    let at = self.first_pending();
                    self.rows.insert(at, Row::Warning(text));
                } else {
                    // Above the spinner line, which the next frame redraws.
                    let lines = self.warning_lines(&text, Some((self.columns)()));
                    let _ = write!(self.out, "\r\x1b[2K");
                    for line in lines {
                        let _ = writeln!(self.out, "{line}");
                    }
                }
            }
        }
        self.draw(now);
    }

    /// Ends the display and returns how many warnings it showed.
    pub(super) fn finish(&mut self, ok: bool, now: Instant) -> usize {
        if self.steps {
            self.end_running(if ok { State::Done } else { State::Failed }, now);
            self.rows
                .retain(|row| !matches!(row, Row::Step(step) if step.state == State::Pending));
            self.draw(now);
        } else if self.animated {
            let _ = write!(self.out, "\r\x1b[2K");
        }
        let _ = self.out.flush();
        self.warnings
    }

    fn enter_steps(&mut self) {
        if !self.steps {
            self.steps = true;
            DREW_STEPS.store(true, Ordering::Relaxed);
            if self.animated {
                let _ = write!(self.out, "\r\x1b[2K");
            }
        }
    }

    fn has_step(&self, name: &str) -> bool {
        self.rows
            .iter()
            .any(|row| matches!(row, Row::Step(step) if step.name == name))
    }

    fn running_index(&self) -> Option<usize> {
        self.rows
            .iter()
            .position(|row| matches!(row, Row::Step(step) if step.state == State::Running))
    }

    fn running(&mut self) -> Option<&mut Step> {
        let index = self.running_index()?;
        match self.rows.get_mut(index) {
            Some(Row::Step(step)) => Some(step),
            _ => None,
        }
    }

    fn first_pending(&self) -> usize {
        self.rows
            .iter()
            .position(|row| matches!(row, Row::Step(step) if step.state == State::Pending))
            .unwrap_or(self.rows.len())
    }

    fn end_running(&mut self, state: State, now: Instant) {
        let Some(index) = self.running_index() else {
            return;
        };
        let Row::Step(step) = &mut self.rows[index] else {
            return;
        };
        step.state = state;
        step.ended = Some(now);
        if !self.animated
            && let Row::Step(step) = &self.rows[index]
        {
            let line = self.step_line(step, now, None);
            self.line(&line);
            for line in std::mem::take(&mut self.held) {
                self.line(&line);
            }
        }
    }

    fn line(&mut self, text: &str) {
        let _ = writeln!(self.out, "{text}");
        let _ = self.out.flush();
    }

    fn draw(&mut self, now: Instant) {
        if !self.animated {
            return;
        }
        let columns = (self.columns)().max(20);
        let mut frame = String::new();
        if self.steps {
            if self.drawn > 0 {
                let _ = write!(frame, "\x1b[{}A", self.drawn);
            }
            let rows: Vec<Vec<String>> = self.rows[self.live..]
                .iter()
                .map(|row| match row {
                    Row::Step(step) => vec![self.step_line(step, now, Some(columns))],
                    Row::Warning(text) => self.warning_lines(text, Some(columns)),
                })
                .collect();
            for line in rows.iter().flatten() {
                frame.push_str("\r\x1b[2K");
                frame.push_str(line);
                frame.push('\n');
            }
            frame.push_str("\x1b[J");
            self.drawn = rows.iter().map(Vec::len).sum();
            // Leading finished rows are now permanent; later frames start below them.
            for lines in &rows {
                if !self.rows[self.live].is_final() {
                    break;
                }
                self.drawn -= lines.len();
                self.live += 1;
            }
        } else {
            let label = fit(&self.label, columns.saturating_sub(5));
            frame = format!(
                "\r\x1b[2K  {} {}",
                self.paint
                    .cyan(&SPINNER[self.frame % SPINNER.len()].to_string()),
                self.paint.dim(&label)
            );
        }
        let _ = self.out.write_all(frame.as_bytes());
        let _ = self.out.flush();
    }

    /// "  ✓ Docker           16 CPUs · 31 GiB memory              0.2s".
    /// Without a width (piped output) nothing is cut.
    fn step_line(&self, step: &Step, now: Instant, columns: Option<usize>) -> String {
        let paint = self.paint;
        let (icon, name) = match step.state {
            State::Pending => (paint.dim("·"), paint.dim(&step.name)),
            State::Running => (
                paint.cyan(&SPINNER[self.frame % SPINNER.len()].to_string()),
                paint.bold(&step.name),
            ),
            State::Done => (paint.green("✓"), step.name.clone()),
            State::Failed => (paint.red("✗"), step.name.clone()),
        };
        let text = match step.state {
            State::Pending => "",
            State::Running | State::Failed => &step.detail,
            State::Done => &step.summary,
        };
        let time = match (step.started, step.ended) {
            (Some(started), None) => clock(now.saturating_duration_since(started)),
            (Some(started), Some(ended)) => span(ended.saturating_duration_since(started)),
            _ => String::new(),
        };
        let name_width = width(&step.name);
        let pad = if text.is_empty() && time.is_empty() {
            0
        } else {
            NAME_WIDTH.saturating_sub(name_width).max(1)
        };
        let left = 4 + name_width + pad;
        let limit = columns.map_or(usize::MAX, |columns| columns - 1);
        let time_column = TIME_COLUMN.min(limit.saturating_sub(width(&time)));
        let text = if columns.is_some() {
            fit(text, time_column.saturating_sub(left + 2))
        } else {
            text.to_owned()
        };
        let gap = if time.is_empty() {
            0
        } else {
            time_column.saturating_sub(left + width(&text)).max(2)
        };
        let text = if step.state == State::Done {
            text
        } else {
            paint.dim(&text)
        };
        format!(
            "  {icon} {name}{}{text}{}{}",
            " ".repeat(pad),
            " ".repeat(gap),
            paint.dim(&time)
        )
    }

    /// "    ! headline" and its explanation, wrapped to the terminal.
    fn warning_lines(&self, text: &str, columns: Option<usize>) -> Vec<String> {
        let room = columns.map(|columns| columns.saturating_sub(7).max(10));
        let mut lines = Vec::new();
        let mut parts = text.lines();
        for (index, part) in wrap(parts.next().unwrap_or_default(), room)
            .iter()
            .enumerate()
        {
            lines.push(if index == 0 {
                format!("    {} {}", self.paint.yellow("!"), self.paint.bold(part))
            } else {
                format!("      {}", self.paint.bold(part))
            });
        }
        for part in parts.flat_map(|line| wrap(line, room)) {
            lines.push(format!("      {part}"));
        }
        lines
    }
}

impl Step {
    fn new(name: String) -> Self {
        Self {
            name,
            state: State::Pending,
            detail: String::new(),
            summary: String::new(),
            started: None,
            ended: None,
        }
    }
}

fn width(text: &str) -> usize {
    text.chars().count()
}

/// Cuts text to `room` columns, marking the cut with an ellipsis.
pub(super) fn fit(text: &str, room: usize) -> String {
    if width(text) <= room {
        return text.to_owned();
    }
    if room == 0 {
        return String::new();
    }
    text.chars().take(room - 1).chain(['…']).collect()
}

/// Word-wraps one line; without a width it stays whole.
pub(super) fn wrap(text: &str, room: Option<usize>) -> Vec<String> {
    let Some(room) = room else {
        return vec![text.to_owned()];
    };
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split(' ') {
        let mut word = word.to_owned();
        while width(&word) > room {
            if !line.is_empty() {
                lines.push(std::mem::take(&mut line));
            }
            lines.push(word.chars().take(room).collect());
            word = word.chars().skip(room).collect();
        }
        if !line.is_empty() && width(&line) + 1 + width(&word) > room {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(&word);
    }
    lines.push(line);
    lines
}

/// A running step's timer: "0:07".
fn clock(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

/// A finished step's time: "0.4s", "12s" or "1m 05s".
pub(super) fn span(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs_f64();
    if seconds < 9.95 {
        format!("{seconds:.1}s")
    } else if seconds < 59.5 {
        format!("{seconds:.0}s")
    } else {
        let whole = elapsed.as_secs() + u64::from(elapsed.subsec_millis() >= 500);
        format!("{}m {:02}s", whole / 60, whole % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Replays terminal output the way a terminal shows it: carriage return,
    /// newline, cursor up, erase line and erase below. Colors are dropped.
    fn screen_text(bytes: &[u8]) -> String {
        let text = String::from_utf8(bytes.to_vec()).unwrap();
        let mut lines = vec![String::new()];
        let (mut row, mut col) = (0, 0);
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '\r' => col = 0,
                '\n' => {
                    row += 1;
                    col = 0;
                    if lines.len() <= row {
                        lines.push(String::new());
                    }
                }
                '\x1b' => {
                    assert_eq!(chars.next(), Some('['));
                    let mut arg = String::new();
                    let command = loop {
                        let c = chars.next().unwrap();
                        if c.is_ascii_digit() || c == ';' {
                            arg.push(c);
                        } else {
                            break c;
                        }
                    };
                    match command {
                        'A' => row -= arg.parse::<usize>().unwrap(),
                        'K' => lines[row].clear(),
                        'J' => {
                            lines[row].clear();
                            lines.truncate(row + 1);
                        }
                        'm' => {}
                        other => panic!("unexpected escape {other}"),
                    }
                }
                c => {
                    let line: Vec<char> = lines[row].chars().collect();
                    let mut line: Vec<char> = line
                        .into_iter()
                        .chain(std::iter::repeat(' '))
                        .take(col.max(lines[row].chars().count()))
                        .collect();
                    if col < line.len() {
                        line[col] = c;
                    } else {
                        line.push(c);
                    }
                    lines[row] = line.into_iter().collect();
                    col += 1;
                }
            }
        }
        lines
            .iter()
            .map(|line| line.trim_end().to_owned() + "\n")
            .collect::<String>()
            .trim_end()
            .to_owned()
    }

    fn at(start: Instant, millis: u64) -> Instant {
        start + Duration::from_millis(millis)
    }

    fn setup_run(screen: &mut Screen<Vec<u8>>, start: Instant) {
        screen.start(start);
        screen.apply(
            Event::Detail("Checking installation files".into()),
            at(start, 50),
        );
        screen.tick(at(start, 80));
        screen.apply(
            Event::Plan(vec![
                "Docker".into(),
                "Tools".into(),
                "Local runtime".into(),
                "Images".into(),
                "Health check".into(),
            ]),
            at(start, 100),
        );
        screen.apply(Event::Step("Docker".into()), at(start, 100));
        screen.apply(Event::Detail("Checking Docker".into()), at(start, 100));
        screen.tick(at(start, 180));
        screen.apply(
            Event::Done("16 CPUs · 31 GiB memory".into()),
            at(start, 300),
        );
        screen.apply(Event::Step("Tools".into()), at(start, 300));
        screen.apply(Event::Detail("Checking k3d".into()), at(start, 300));
        screen.tick(at(start, 380));
        screen.apply(Event::Warning("Docker couldn't keep fixed addresses for 1 container\nserver-0 → 172.19.0.3\nFix: use Docker 29.0.4 or newer".into()), at(start, 400));
        screen.tick(at(start, 460));
        // Images is skipped: Health check starts after Local runtime.
        screen.apply(Event::Step("Local runtime".into()), at(start, 1_400));
        screen.tick(at(start, 13_000));
        screen.apply(Event::Step("Health check".into()), at(start, 74_000));
        screen.tick(at(start, 74_080));
    }

    #[test]
    fn terminal_steps_stay_on_screen_with_results_times_and_warnings() {
        let start = Instant::now();
        let mut screen = Screen::new(
            Vec::new(),
            true,
            Paint { color: true },
            || 80,
            "Checking installation",
        );
        setup_run(&mut screen, start);
        // Mid-run: finished steps, the running one with its timer, then what's left.
        assert_eq!(
            screen_text(&screen.out),
            [
                "  ✓ Docker           16 CPUs · 31 GiB memory                      0.2s",
                "  ✓ Tools                                                         1.1s",
                "    ! Docker couldn't keep fixed addresses for 1 container",
                "      server-0 → 172.19.0.3",
                "      Fix: use Docker 29.0.4 or newer",
                "  ✓ Local runtime                                                 1m 13s",
                "  ⠦ Health check                                                  0:00",
            ]
            .join("\n")
        );
        assert_eq!(screen.finish(true, at(start, 75_000)), 1);
        assert!(
            screen_text(&screen.out).ends_with(
                "  ✓ Health check                                                  1.0s"
            )
        );
        assert!(String::from_utf8_lossy(&screen.out).contains("\x1b[32m✓\x1b[0m"));
    }

    #[test]
    fn a_failure_marks_the_running_step_and_drops_steps_never_reached() {
        let start = Instant::now();
        let mut screen = Screen::new(Vec::new(), true, Paint { color: false }, || 80, "Starting");
        screen.start(start);
        screen.apply(
            Event::Plan(vec![
                "Containers".into(),
                "Kubernetes".into(),
                "Readiness".into(),
            ]),
            start,
        );
        screen.apply(Event::Step("Containers".into()), start);
        screen.apply(Event::Step("Kubernetes".into()), at(start, 500));
        screen.apply(
            Event::Detail("Waiting for Kubernetes".into()),
            at(start, 500),
        );
        screen.finish(false, at(start, 2_500));
        assert_eq!(
            screen_text(&screen.out),
            [
                "  ✓ Containers                                                    0.5s",
                "  ✗ Kubernetes       Waiting for Kubernetes                       2.0s",
            ]
            .join("\n")
        );
    }

    #[test]
    fn narrow_terminals_cut_details_instead_of_wrapping() {
        let start = Instant::now();
        let mut screen = Screen::new(Vec::new(), true, Paint { color: false }, || 40, "Starting");
        screen.start(start);
        screen.apply(Event::Step("Readiness".into()), start);
        screen.apply(
            Event::Detail("Waiting for controller and cell services".into()),
            start,
        );
        let text = screen_text(&screen.out);
        assert_eq!(text, "  ⠋ Readiness        Waiting for…  0:00");
        assert!(text.chars().count() < 40);
    }

    #[test]
    fn piped_output_is_one_plain_line_per_finished_step() {
        let start = Instant::now();
        let mut screen = Screen::new(
            Vec::new(),
            false,
            Paint { color: false },
            || 80,
            "Checking installation",
        );
        setup_run(&mut screen, start);
        screen.finish(true, at(start, 75_000));
        assert_eq!(
            String::from_utf8(screen.out).unwrap(),
            [
                "Checking installation...",
                "Checking installation files...",
                "  ✓ Docker           16 CPUs · 31 GiB memory                      0.2s",
                "  ✓ Tools                                                         1.1s",
                "    ! Docker couldn't keep fixed addresses for 1 container",
                "      server-0 → 172.19.0.3",
                "      Fix: use Docker 29.0.4 or newer",
                "  ✓ Local runtime                                                 1m 13s",
                "  ✓ Health check                                                  1.0s",
                "",
            ]
            .join("\n")
        );
    }

    #[test]
    fn spinner_only_commands_clear_their_line() {
        let start = Instant::now();
        let mut screen = Screen::new(
            Vec::new(),
            true,
            Paint { color: false },
            || 80,
            "Reading cells",
        );
        screen.start(start);
        screen.tick(at(start, 80));
        assert_eq!(screen_text(&screen.out), "  ⠙ Reading cells");
        screen.finish(true, at(start, 100));
        assert_eq!(screen_text(&screen.out), "");
    }

    #[test]
    fn times_and_wrapping() {
        assert_eq!(span(Duration::from_millis(400)), "0.4s");
        assert_eq!(span(Duration::from_millis(12_400)), "12s");
        assert_eq!(span(Duration::from_millis(65_600)), "1m 06s");
        assert_eq!(clock(Duration::from_millis(67_900)), "1:07");
        assert_eq!(wrap("one two three", Some(7)), ["one two", "three"]);
        assert_eq!(wrap("abcdefghij", Some(4)), ["abcd", "efgh", "ij"]);
        assert_eq!(fit("Waiting for Kubernetes", 8), "Waiting…");
    }
}
