//! One bounded slice of raw text inside a control reply.
use super::{Result, json};
use proofstorm_core::workspace::MAX_READ_BYTES;
use serde_json::Value;
use std::{
    fs,
    io::{Read, Seek, SeekFrom},
};

/// Encoded size a page's whole reply stays under. An agent receives the reply
/// twice, as structured content and again as escaped text where quotes double,
/// and both copies must fit one 32 KiB response. `proofstorm-mcp` tests that a
/// full page does.
const PAGE_BUDGET: usize = 8_700;

/// A file holding the bytes from `start` to `end` of a longer stream.
pub(super) struct Span {
    pub(super) file: fs::File,
    pub(super) start: u64,
    pub(super) end: u64,
}

impl Span {
    pub(super) fn new(file: fs::File, start: u64) -> Result<Self> {
        let end = start.saturating_add(file.metadata()?.len());
        Ok(Self { file, start, end })
    }
}

/// Add `offset`, `bytes` and `content` to `reply`: up to `max_bytes` of the
/// stream from `from`, or of its end when `from` is omitted. A page is shorter
/// when its text needs a lot of escaping. Returns where the page ends.
pub(super) fn fill(
    reply: &mut Value,
    spans: &mut [Span],
    from: Option<u64>,
    max_bytes: Option<u32>,
) -> Result<u64> {
    let first = spans.first().map_or(0, |span| span.start);
    let end = spans.last().map_or(0, |span| span.end);
    let size = u64::from(max_bytes.unwrap_or(MAX_READ_BYTES).min(MAX_READ_BYTES));
    let mut offset = from.map_or_else(|| end.saturating_sub(size), |from| from.min(end));
    offset = offset.max(first);
    let mut bytes = read(spans, offset, size)?;
    reply["offset"] = json!(end);
    reply["bytes"] = json!(MAX_READ_BYTES);
    reply["next_offset"] = json!(end);
    reply["content"] = json!("");
    let budget = PAGE_BUDGET.saturating_sub(encoded_len(reply)?);
    if from.is_some() {
        // Leave a character cut by the page's end for the next page.
        if let Err(error) = std::str::from_utf8(&bytes)
            && error.error_len().is_none()
            && error.valid_up_to() > 0
            && offset + (bytes.len() as u64) < end
        {
            bytes.truncate(error.valid_up_to());
        }
        bytes.truncate(fitting(units(&bytes).into_iter(), budget));
    } else {
        // The page may start inside a character.
        let cut = if offset > first {
            bytes
                .iter()
                .take(3)
                .take_while(|byte| *byte & 0xc0 == 0x80)
                .count()
        } else {
            0
        };
        let keep = fitting(units(&bytes[cut..]).into_iter().rev(), budget);
        let dropped = bytes.len() - keep;
        bytes.drain(..dropped);
        offset += dropped as u64;
    }
    reply["offset"] = json!(offset);
    reply["bytes"] = json!(bytes.len());
    reply["content"] = json!(String::from_utf8_lossy(&bytes));
    Ok(offset + bytes.len() as u64)
}

fn read(spans: &mut [Span], offset: u64, size: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    for span in spans {
        let at = offset + bytes.len() as u64;
        let left = size - bytes.len() as u64;
        if left == 0 || at >= span.end {
            continue;
        }
        span.file.seek(SeekFrom::Start(at - span.start))?;
        (&mut span.file)
            .take(left.min(span.end - at))
            .read_to_end(&mut bytes)?;
    }
    Ok(bytes)
}

/// Size of a reply inside the JSON string that carries a command's stdout.
fn encoded_len(reply: &Value) -> Result<usize> {
    Ok(serde_json::to_vec(&serde_json::to_string(reply)?)?.len())
}

/// Each character's size as read and as encoded, twice, for the reply. An
/// invalid sequence becomes one replacement character.
fn units(bytes: &[u8]) -> Vec<(usize, usize)> {
    let mut units = Vec::new();
    for chunk in bytes.utf8_chunks() {
        units.extend(chunk.valid().chars().map(|character| {
            let size = character.len_utf8();
            let cost = match character {
                '"' | '\\' => 4,
                '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 3,
                '\u{0}'..='\u{1f}' => 7,
                character if proofstorm_core::apply_json::escapes(character) => 6,
                _ => size,
            };
            (size, cost)
        }));
        if !chunk.invalid().is_empty() {
            units.push((
                chunk.invalid().len(),
                char::REPLACEMENT_CHARACTER.len_utf8(),
            ));
        }
    }
    units
}

/// Bytes taken by the leading units that fit `budget`.
fn fitting(units: impl Iterator<Item = (usize, usize)>, budget: usize) -> usize {
    let mut spent = 0;
    units
        .take_while(|(_, cost)| {
            spent += cost;
            spent <= budget
        })
        .map(|(size, _)| size)
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Page through `parts` as one stream whose first byte is `start`.
    fn page(parts: &[&[u8]], start: u64, from: Option<u64>, max: Option<u32>) -> (Value, u64) {
        let directory = tempfile::tempdir().unwrap();
        let mut at = start;
        let mut spans = Vec::new();
        for (index, part) in parts.iter().enumerate() {
            let path = directory.path().join(index.to_string());
            fs::write(&path, part).unwrap();
            spans.push(Span::new(fs::File::open(path).unwrap(), at).unwrap());
            at += part.len() as u64;
        }
        let mut reply = json!({"task_id":"demo"});
        let next = fill(&mut reply, &mut spans, from, max).unwrap();
        (reply, next)
    }

    #[test]
    fn pages_cover_every_file_of_a_stream_once_and_in_order() {
        let text = "héllo 界 wörld\n".repeat(900);
        let (left, right) = text.as_bytes().split_at(7_001);
        let mut read = String::new();
        let mut from = 0;
        let end = 500 + text.len() as u64;
        // An offset before the oldest byte kept starts there.
        while from < end {
            let (reply, next) = page(&[left, right], 500, Some(from), None);
            assert_eq!(reply["offset"], from.max(500));
            read.push_str(reply["content"].as_str().unwrap());
            assert!(next > from);
            from = next;
        }
        assert_eq!(read, text);
        // Nothing new yet, and an offset past the end, are both empty pages at the end.
        for from in [end, end + 90] {
            let (reply, next) = page(&[left, right], 500, Some(from), None);
            assert_eq!((&reply["bytes"], next), (&json!(0), end));
        }
    }

    #[test]
    fn the_end_is_returned_without_an_offset() {
        let (reply, next) = page(&[b"one\ntwo\n"], 0, None, None);
        assert_eq!(reply["content"], "one\ntwo\n");
        assert_eq!((&reply["offset"], next), (&json!(0), 8));
        let (reply, next) = page(&["aé界".as_bytes()], 0, None, Some(4));
        assert_eq!(reply["content"], "界");
        assert_eq!((&reply["offset"], next), (&json!(3), 6));
        assert_eq!(page(&[], 0, None, None).0["content"], "");
    }

    #[test]
    fn pages_fit_the_reply_whatever_the_text_needs_escaped() {
        for text in ["x", "\"", "\\", "\n", "\0", "\u{85}", "界"] {
            let text = text.repeat(20_000);
            for from in [None, Some(0)] {
                let (reply, _) = page(&[text.as_bytes()], 0, from, None);
                let content = reply["content"].as_str().unwrap();
                assert!(content.len() > 1024, "{} bytes", content.len());
                assert!(!content.contains(char::REPLACEMENT_CHARACTER));
                assert!(encoded_len(&reply).unwrap() <= PAGE_BUDGET);
            }
        }
        let (reply, _) = page(&[&vec![0xff; 20_000]], 0, None, None);
        assert!(encoded_len(&reply).unwrap() <= PAGE_BUDGET);
    }
}
