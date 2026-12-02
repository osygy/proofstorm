//! The Etched logo: the tornado and wordmark as braille dots in the brand's
//! colors, shown by `storm version` and, with the Vortex intro, at the end of
//! the first setup. `logo-dots.txt` is exported from the logo SVGs by
//! dev/cli-studio (`BrandArt.asset()`): a palette line, then one character per
//! dot ("." for none), one line per dot row. Only terminals get art; with
//! `NO_COLOR` it is drawn in the terminal's own text color.
use std::{fmt::Write as _, time::Duration};

const DOTS: &str = include_str!("logo-dots.txt");
const KEYS: &str = "0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";

type Rgb = [u8; 3];

const STORM: Rgb = [0xff, 0x3b, 0x3b];
const DEEP: Rgb = [0xb9, 0x1c, 0x1c];
const RULE: Rgb = [0x7a, 0x0d, 0x14];
const PAPER: Rgb = [0xe5, 0xe7, 0xeb];
const MUTED: Rgb = [0x9c, 0xa3, 0xaf];

/// Art needs this many columns; narrower terminals get the plain line.
pub(super) const MIN_COLUMNS: usize = 80;

#[derive(Clone, Copy)]
pub(super) enum Depth {
    /// 24-bit color.
    True,
    /// The nearest of the 256 standard colors.
    Palette,
    /// No color (`NO_COLOR`): the same dots in the terminal's text color.
    Plain,
}

impl Depth {
    pub(super) fn detect() -> Self {
        if !super::screen::Paint::for_terminal(true).color {
            return Self::Plain;
        }
        match std::env::var("COLORTERM").as_deref() {
            Ok("truecolor" | "24bit") => Self::True,
            _ => Self::Palette,
        }
    }

    /// The escape that sets this color, or nothing without color.
    fn fg(self, [r, g, b]: Rgb) -> String {
        match self {
            Self::True => format!("\x1b[38;2;{r};{g};{b}m"),
            Self::Palette => format!("\x1b[38;5;{}m", nearest_256([r, g, b])),
            Self::Plain => String::new(),
        }
    }

    fn reset(self) -> &'static str {
        match self {
            Self::Plain => "",
            Self::True | Self::Palette => "\x1b[0m",
        }
    }
}

/// The closest xterm-256 color: from the 6×6×6 cube or the grey ramp.
fn nearest_256([r, g, b]: Rgb) -> u8 {
    let levels = [0u8, 95, 135, 175, 215, 255];
    let step = |v: u8| {
        (0..6u8)
            .min_by_key(|&i| (i32::from(levels[usize::from(i)]) - i32::from(v)).abs())
            .unwrap_or(0)
    };
    let (ri, gi, bi) = (step(r), step(g), step(b));
    let cube = [
        levels[usize::from(ri)],
        levels[usize::from(gi)],
        levels[usize::from(bi)],
    ];
    let grey_level = ((u32::from(r) + u32::from(g) + u32::from(b)) / 3).saturating_sub(8) / 10;
    let grey_index = u8::try_from(grey_level.min(23)).unwrap_or(23);
    let grey = 8 + 10 * grey_index;
    let distance = |c: Rgb| {
        [r, g, b]
            .iter()
            .zip(c)
            .map(|(a, b)| (i32::from(*a) - i32::from(b)).pow(2))
            .sum::<i32>()
    };
    if distance([grey, grey, grey]) < distance(cube) {
        232 + grey_index
    } else {
        16 + 36 * ri + 6 * gi + bi
    }
}

struct Dot {
    x: usize,
    y: usize,
    color: Rgb,
}

/// The logo's dots on a grid of `width` × `height` (2 × 4 dots per cell).
struct Logo {
    width: usize,
    height: usize,
    dots: Vec<Dot>,
}

fn logo() -> Logo {
    let mut lines = DOTS.lines();
    let palette: Vec<Rgb> = lines
        .next()
        .and_then(|line| line.strip_prefix("palette "))
        .unwrap_or_default()
        .split(' ')
        .map(|hex| {
            let channel =
                |i: usize| u8::from_str_radix(hex.get(i..i + 2).unwrap_or("00"), 16).unwrap_or(0);
            [channel(0), channel(2), channel(4)]
        })
        .collect();
    let rows: Vec<&str> = lines.collect();
    let mut dots = Vec::new();
    for (y, row) in rows.iter().enumerate() {
        for (x, key) in row.chars().enumerate() {
            if let Some(color) = KEYS.find(key).and_then(|index| palette.get(index)) {
                dots.push(Dot {
                    x,
                    y,
                    color: *color,
                });
            }
        }
    }
    let width = rows
        .iter()
        .map(|row| row.len())
        .max()
        .unwrap_or(0)
        .next_multiple_of(2);
    Logo {
        width,
        height: rows.len().next_multiple_of(4),
        dots,
    }
}

/// A grid of dot colors, drawn as braille cells colored by their dots' average.
fn braille(buf: &[Option<Rgb>], width: usize, height: usize, depth: Depth) -> Vec<String> {
    const BITS: [(usize, usize, u32); 8] = [
        (0, 0, 0x01),
        (0, 1, 0x02),
        (0, 2, 0x04),
        (1, 0, 0x08),
        (1, 1, 0x10),
        (1, 2, 0x20),
        (0, 3, 0x40),
        (1, 3, 0x80),
    ];
    let mut lines = Vec::new();
    for cy in 0..height / 4 {
        let mut line = String::new();
        let mut current: Option<Rgb> = None;
        for cx in 0..width / 2 {
            let mut bits = 0;
            let mut colors = Vec::new();
            for (dx, dy, bit) in BITS {
                if let Some(color) = buf[(cy * 4 + dy) * width + cx * 2 + dx] {
                    bits |= bit;
                    colors.push(color);
                }
            }
            if bits == 0 {
                line.push(' ');
                continue;
            }
            let color = average(&colors);
            if current != Some(color) {
                line.push_str(&depth.fg(color));
                current = Some(color);
            }
            line.push(char::from_u32(0x2800 + bits).unwrap_or(' '));
        }
        lines.push(format!("{}{}", line.trim_end(), depth.reset()));
    }
    lines
}

fn average(colors: &[Rgb]) -> Rgb {
    let mean = |k: usize| {
        let sum: u32 = colors.iter().map(|c| u32::from(c[k])).sum();
        let count = u32::try_from(colors.len()).unwrap_or(1).max(1);
        u8::try_from((sum + count / 2) / count).unwrap_or(u8::MAX)
    };
    [mean(0), mean(1), mean(2)]
}

/// Blends from `a` to `b`.
fn lerp(a: Rgb, b: Rgb, t: f64) -> Rgb {
    let t = t.clamp(0.0, 1.0);
    let mix = |k: usize| {
        let v = f64::from(a[k]) + (f64::from(b[k]) - f64::from(a[k])) * t;
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "clamped to a color channel"
        )]
        let v = v.round().clamp(0.0, 255.0) as u8;
        v
    };
    [mix(0), mix(1), mix(2)]
}

/// A run of styled text in the readout under the logo.
struct Span {
    text: String,
    color: Rgb,
    bold: bool,
}

fn span(text: impl Into<String>, color: Rgb, bold: bool) -> Span {
    Span {
        text: text.into(),
        color,
        bold,
    }
}

/// The first `cut` characters of a readout line.
fn readout(spans: &[Span], cut: usize, depth: Depth) -> String {
    let mut line = String::new();
    let mut left = cut;
    for span in spans {
        if left == 0 {
            break;
        }
        let text: String = span.text.chars().take(left).collect();
        left -= text.chars().count();
        let bold = if span.bold { "1;" } else { "" };
        if matches!(depth, Depth::Plain) {
            line.push_str(&text);
        } else {
            let _ = write!(line, "\x1b[0;{bold}m{}{text}", depth.fg(span.color));
        }
    }
    line + depth.reset()
}

fn length(spans: &[Span]) -> usize {
    spans.iter().map(|span| span.text.chars().count()).sum()
}

/// The rule and readout under the logo, at least as wide as the logo.
fn text_rows(logo: &Logo, lines: Vec<Vec<Span>>) -> Vec<Vec<Span>> {
    let width = lines
        .iter()
        .map(|line| length(line))
        .max()
        .unwrap_or(0)
        .max(logo.width / 2);
    let mut rows = vec![vec![span("━".repeat(width), RULE, false)]];
    rows.extend(lines);
    rows
}

fn indent(lines: &[String]) -> String {
    let mut text = String::new();
    for line in lines {
        let _ = writeln!(text, "  {line}");
    }
    text
}

/// `storm version`: the logo, a red rule, and the version readout.
pub(super) fn version_panel(version: &str, build: &str, depth: Depth) -> String {
    let logo = logo();
    let mut buf = vec![None; logo.width * logo.height];
    for dot in &logo.dots {
        buf[dot.y * logo.width + dot.x] = Some(dot.color);
    }
    let mut lines = braille(&buf, logo.width, logo.height, depth);
    let text = text_rows(
        &logo,
        vec![vec![
            span("VERSION  ", DEEP, false),
            span(version, PAPER, true),
            span("    BUILD  ", DEEP, false),
            span(build, PAPER, false),
        ]],
    );
    lines.extend(text.iter().map(|row| readout(row, usize::MAX, depth)));
    indent(&lines)
}

/// One frame of an intro and how long it stays.
pub(super) struct Frame {
    pub(super) lines: Vec<String>,
    pub(super) millis: u64,
}

/// The first setup's intro: dots spin up inside the tornado and are flung into
/// place left to right; then the rule draws across and the READY line types in.
pub(super) fn vortex(total: &str, version: &str, depth: Depth) -> Vec<Frame> {
    const FRAMES: u32 = 28;
    let logo = logo();
    let (width, height) = (logo.width, logo.height);
    let min_x = logo.dots.iter().map(|dot| dot.x).min().unwrap_or(0);
    let max_x = logo
        .dots
        .iter()
        .map(|dot| dot.x)
        .max()
        .unwrap_or(1)
        .max(min_x + 1);
    #[allow(clippy::cast_precision_loss, reason = "dot coordinates are small")]
    let (left, eye_x, eye_y, span_x) = (
        min_x as f64,
        (min_x + 9) as f64,
        height as f64 / 2.0,
        (max_x - min_x) as f64,
    );
    let text = text_rows(
        &logo,
        vec![vec![
            span("READY    ", DEEP, false),
            span("Proofstorm is set up", PAPER, true),
            span(
                format!(" in {total} · runtime ready · {version}"),
                MUTED,
                false,
            ),
        ]],
    );
    let blank: Vec<String> = text.iter().map(|_| String::new()).collect();
    let mut frames = Vec::new();
    for frame in 1..=FRAMES {
        let progress = f64::from(frame) / f64::from(FRAMES);
        let mut buf = vec![None; width * height];
        for dot in &logo.dots {
            #[allow(clippy::cast_precision_loss, reason = "dot coordinates are small")]
            let (x, y) = (dot.x as f64, dot.y as f64);
            let delay = (x - left) / span_x * 0.5;
            let t = ((progress - delay) / 0.5).clamp(0.0, 1.0);
            if t <= 0.0 {
                continue;
            }
            let eased = 1.0 - (1.0 - t).powi(3);
            let angle = (1.0 - eased) * 3.2;
            let (vx, vy) = (x - eye_x, y - eye_y);
            let px = eye_x + (vx * angle.cos() - vy * angle.sin()) * eased;
            let py = eye_y + (vx * angle.sin() + vy * angle.cos()) * eased;
            if let Some(at) = cell(px, py, width, height) {
                buf[at] = Some(if t < 1.0 {
                    lerp(STORM, dot.color, eased * eased)
                } else {
                    dot.color
                });
            }
        }
        let mut lines = braille(&buf, width, height, depth);
        lines.extend(blank.iter().cloned());
        frames.push(Frame { lines, millis: 50 });
    }
    let mut full = vec![None; width * height];
    for dot in &logo.dots {
        full[dot.y * width + dot.x] = Some(dot.color);
    }
    let art = braille(&full, width, height, depth);
    frames.push(Frame {
        lines: [art.clone(), blank.clone()].concat(),
        millis: 120,
    });
    // The rule draws across, then the readout types in, 16 characters a frame.
    for (index, row) in text.iter().enumerate() {
        let used = length(row);
        let steps = used.div_ceil(16).max(1);
        for step in 1..=steps {
            let cut = (step * used + steps / 2) / steps;
            let mut lines = art.clone();
            for (other, row) in text.iter().enumerate() {
                lines.push(match other.cmp(&index) {
                    std::cmp::Ordering::Less => readout(row, usize::MAX, depth),
                    std::cmp::Ordering::Equal => readout(row, cut, depth),
                    std::cmp::Ordering::Greater => String::new(),
                });
            }
            frames.push(Frame { lines, millis: 30 });
        }
    }
    frames
}

/// The grid index nearest to a point, if it is on the grid.
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "bounds are checked before the conversion"
)]
fn cell(x: f64, y: f64, width: usize, height: usize) -> Option<usize> {
    // Halves round up, as the studio's Math.round does.
    let (x, y) = ((x + 0.5).floor(), (y + 0.5).floor());
    (x >= 0.0 && y >= 0.0 && x < width as f64 && y < height as f64)
        .then(|| y as usize * width + x as usize)
}

/// Plays frames in place on the terminal, leaving the last one on screen.
pub(super) fn play(out: &mut impl std::io::Write, frames: &[Frame]) -> std::io::Result<()> {
    let mut drawn = 0;
    for frame in frames {
        let mut text = String::new();
        if drawn > 0 {
            let _ = write!(text, "\x1b[{drawn}A");
        }
        for line in &frame.lines {
            let _ = writeln!(text, "\r\x1b[2K  {line}");
        }
        out.write_all(text.as_bytes())?;
        out.flush()?;
        drawn = frame.lines.len();
        std::thread::sleep(Duration::from_millis(frame.millis));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strip(text: &str) -> String {
        let mut out = String::new();
        let mut chars = text.chars();
        while let Some(c) = chars.next() {
            if c == '\x1b' {
                for c in chars.by_ref() {
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
            } else {
                out.push(c);
            }
        }
        out
    }

    #[test]
    fn the_logo_is_six_rows_of_braille_that_fit_eighty_columns() {
        let logo = logo();
        assert_eq!((logo.width / 2, logo.height / 4), (72, 6));
        assert!(logo.dots.len() > 1_000);
        let panel = version_panel(
            "0.1.0-alpha.17",
            "aarch64-apple-darwin · debug",
            Depth::True,
        );
        let lines: Vec<String> = panel.lines().map(strip).collect();
        assert_eq!(lines.len(), 8);
        assert!(
            lines.iter().all(|line| line.chars().count() < MIN_COLUMNS),
            "{lines:#?}"
        );
        assert!(lines[..6].iter().all(|line| {
            line.trim()
                .chars()
                .all(|c| ('\u{2800}'..='\u{28ff}').contains(&c) || c == ' ')
        }));
        assert!(lines[6].trim_start().starts_with("━━━"));
        assert_eq!(
            lines[7],
            "  VERSION  0.1.0-alpha.17    BUILD  aarch64-apple-darwin · debug"
        );
        // Brand red on the tornado, in 24-bit color or the nearest of 256.
        let colors: Vec<Vec<u8>> = panel
            .split("38;2;")
            .skip(1)
            .map(|rest| {
                rest.split(['m', ';'])
                    .take(3)
                    .filter_map(|v| v.parse().ok())
                    .collect()
            })
            .collect();
        assert!(
            colors.iter().any(|c| c[0] > 190 && c[1] < 70),
            "a red tornado"
        );
        assert!(
            colors.iter().any(|c| c.iter().all(|v| *v > 220)),
            "a silver wordmark"
        );
        assert!(version_panel("v", "b", Depth::Palette).contains("38;5;"));
        // NO_COLOR: the same logo and readout, with no escapes at all.
        let plain = version_panel(
            "0.1.0-alpha.17",
            "aarch64-apple-darwin · debug",
            Depth::Plain,
        );
        assert!(!plain.contains('\x1b'));
        assert_eq!(plain.lines().collect::<Vec<_>>(), lines);
        let frames = vortex("2s", "v", Depth::Plain);
        assert!(
            frames
                .iter()
                .all(|frame| frame.lines.iter().all(|line| !line.contains('\x1b')))
        );
    }

    #[test]
    fn the_vortex_ends_on_the_logo_and_the_ready_line() {
        let frames = vortex("1m 12s", "0.1.0-alpha.17", Depth::True);
        let total: u64 = frames.iter().map(|frame| frame.millis).sum();
        assert!((1_500..2_500).contains(&total), "{total} ms");
        let last: Vec<String> = frames
            .last()
            .unwrap()
            .lines
            .iter()
            .map(|l| strip(l))
            .collect();
        let panel = version_panel("x", "y", Depth::True);
        let art: Vec<String> = panel
            .lines()
            .take(6)
            .map(|l| strip(l).strip_prefix("  ").unwrap_or_default().to_owned())
            .collect();
        assert_eq!(last[..6], art[..]);
        assert_eq!(
            last[7],
            "READY    Proofstorm is set up in 1m 12s · runtime ready · 0.1.0-alpha.17"
        );
        // The first frames show dots only near the tornado's eye.
        let first = strip(&frames[0].lines.join("\n"));
        assert!(
            first
                .chars()
                .filter(|c| ('\u{2801}'..='\u{28ff}').contains(c))
                .count()
                < 40
        );
    }

    #[test]
    fn the_256_color_fallback_keeps_brand_red() {
        assert_eq!(nearest_256(STORM), 203);
        assert_eq!(nearest_256(PAPER), 254);
    }
}
