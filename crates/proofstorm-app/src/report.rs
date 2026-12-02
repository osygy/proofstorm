//! What a long operation tells its caller while it works. The CLI draws a step
//! list from these reports; other callers log them as lines or ignore them.
//! Reports never change what the operation does.
use std::fmt;

/// One progress report. Operations take a `&dyn Fn(Report)` callback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Report<'a> {
    /// The steps this operation will take, in order, before the first starts.
    Plan(&'a [&'a str]),
    /// The named step starts; the step before it is done.
    Step(&'a str),
    /// What the current step is doing now.
    Detail(&'a str),
    /// The current step's result, shown once it is done.
    Done(&'a str),
    /// Something the user must see, kept on screen after the operation ends.
    /// The first line is the headline; later lines explain it.
    Warning(&'a str),
}

impl fmt::Display for Report<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Plan(steps) => f.write_str(&steps.join(", ")),
            Self::Step(text) | Self::Detail(text) | Self::Done(text) | Self::Warning(text) => {
                f.write_str(text)
            }
        }
    }
}

/// Line logging for callers without a terminal display, such as gates.
pub fn log(report: Report) {
    match report {
        Report::Plan(_) | Report::Done(_) => {}
        Report::Step(text) | Report::Detail(text) => eprintln!("{text}..."),
        Report::Warning(text) => eprintln!("Warning: {text}"),
    }
}
