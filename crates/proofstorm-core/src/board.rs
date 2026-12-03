//! A cell's board: posts agents share with chosen audiences. A post is the
//! request of a `board_post` action in the cell's activity, so every export and
//! history file holds it; its number is that action's sequence.
use crate::whisper::{MAX_SHARE_WITH, agent_name};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;

/// Largest post, its parts and fields encoded as JSON.
pub const MAX_POST_BYTES: usize = 64 * 1024;
pub const MAX_PARTS: usize = 16;
pub const MAX_TOPIC_BYTES: usize = 128;
pub const MAX_TOPIC_SEGMENTS: usize = 8;
pub const MAX_TITLE_CHARS: usize = 200;
const MAX_NAME_BYTES: usize = 64;
const MAX_LANG_BYTES: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PartKind {
    Text,
    Code,
    Json,
}

impl PartKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Code => "code",
            Self::Json => "json",
        }
    }
}

/// One named piece of a post: a `text` or `code` body is a string, a `json`
/// body any JSON value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BoardPart {
    pub name: String,
    pub kind: PartKind,
    /// Language of a `code` part, such as `sh` or `rust`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    pub body: Value,
}

impl BoardPart {
    /// The part as text: a string body as is, a `json` body pretty-printed.
    #[must_use]
    pub fn text(&self) -> String {
        match &self.body {
            Value::String(text) => text.clone(),
            other => serde_json::to_string_pretty(other).unwrap_or_default(),
        }
    }
}

/// A post as recorded: the request of its `board_post` action.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BoardPost {
    pub topic: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub share: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub share_with: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<u64>,
    pub parts: Vec<BoardPart>,
}

/// Who can read a post besides its author.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Audience {
    /// Only the author.
    OnlyAuthor,
    /// Every agent on the cell.
    Cell,
    /// The agents in `share_with`, and the author.
    Listed,
}

impl Audience {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OnlyAuthor => "only_author",
            Self::Cell => "cell",
            Self::Listed => "listed",
        }
    }
}

impl BoardPost {
    #[must_use]
    pub fn audience(&self) -> Audience {
        if self.share {
            Audience::Cell
        } else if self.share_with.is_empty() {
            Audience::OnlyAuthor
        } else {
            Audience::Listed
        }
    }

    /// # Errors
    /// Says which field breaks which rule.
    pub fn validate(&self) -> Result<(), String> {
        validate_topic(&self.topic, "topic")?;
        let title = self.title.trim();
        if title.is_empty()
            || title.len() != self.title.len()
            || self.title.chars().count() > MAX_TITLE_CHARS
            || self.title.chars().any(char::is_control)
        {
            return Err(format!(
                "title is one line of 1..={MAX_TITLE_CHARS} characters, without leading or trailing spaces"
            ));
        }
        if self.share && !self.share_with.is_empty() {
            return Err(
                "a post takes share (every agent on the cell) or share_with (named agents), not both"
                    .into(),
            );
        }
        if self.share_with.len() > MAX_SHARE_WITH {
            return Err(format!("share_with names at most {MAX_SHARE_WITH} agents"));
        }
        if !self.share_with.iter().all(|name| agent_name(name)) {
            return Err(
                "share_with names agents: 1..=128 letters, digits, dots, dashes or underscores"
                    .into(),
            );
        }
        if self.reply_to == Some(0) {
            return Err("reply_to is the number of an earlier post".into());
        }
        if !(1..=MAX_PARTS).contains(&self.parts.len()) {
            return Err(format!("a post has 1..={MAX_PARTS} parts"));
        }
        let mut names = BTreeSet::new();
        for part in &self.parts {
            if !plain(&part.name, MAX_NAME_BYTES) {
                return Err(format!(
                    "part names are 1..={MAX_NAME_BYTES} lowercase letters, digits, dots, dashes or underscores"
                ));
            }
            if !names.insert(part.name.as_str()) {
                return Err(format!("part name {} is used twice", part.name));
            }
            match part.kind {
                PartKind::Text | PartKind::Code if !part.body.is_string() => {
                    return Err(format!(
                        "part {} is {}, so its body is a string",
                        part.name,
                        part.kind.as_str()
                    ));
                }
                _ => {}
            }
            if let Some(lang) = &part.lang
                && (part.kind != PartKind::Code
                    || lang.is_empty()
                    || lang.len() > MAX_LANG_BYTES
                    || !lang
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"+#._-".contains(&c)))
            {
                return Err(format!(
                    "lang is only for code parts: 1..={MAX_LANG_BYTES} letters, digits or + # . _ -"
                ));
            }
        }
        let bytes = serde_json::to_vec(self).map_or(usize::MAX, |encoded| encoded.len());
        if bytes > MAX_POST_BYTES {
            return Err(format!(
                "post is {bytes} bytes encoded; the most is {MAX_POST_BYTES}"
            ));
        }
        Ok(())
    }

    /// Each part's name, kind and size, for listings.
    #[must_use]
    pub fn summaries(&self) -> Vec<PartSummary> {
        self.parts
            .iter()
            .map(|part| {
                let text = part.text();
                PartSummary {
                    name: part.name.clone(),
                    kind: part.kind,
                    lang: part.lang.clone(),
                    lines: u64::try_from(text.lines().count()).unwrap_or(u64::MAX),
                    chars: u64::try_from(text.chars().count()).unwrap_or(u64::MAX),
                }
            })
            .collect()
    }
}

/// Whether `topic` is a path of lowercase segments, for posts and filters.
///
/// # Errors
/// Says what a topic may hold.
pub fn validate_topic(topic: &str, field: &str) -> Result<(), String> {
    let segments: Vec<_> = topic.split('/').collect();
    if topic.len() > MAX_TOPIC_BYTES
        || segments.len() > MAX_TOPIC_SEGMENTS
        || !segments
            .iter()
            .all(|segment| plain(segment, MAX_TOPIC_BYTES))
    {
        return Err(format!(
            "{field} is a path like mint/restart-swap: 1..={MAX_TOPIC_SEGMENTS} segments of lowercase letters, digits, dots, dashes or underscores, at most {MAX_TOPIC_BYTES} bytes"
        ));
    }
    Ok(())
}

fn plain(text: &str, max: usize) -> bool {
    !text.is_empty()
        && text.len() <= max
        && text
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"._-".contains(&c))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PartSummary {
    pub name: String,
    pub kind: PartKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    pub lines: u64,
    pub chars: u64,
}

/// What listings show of a post, without its parts' bodies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BoardHeader {
    /// The post's number: its sequence in the cell's activity.
    pub post: u64,
    pub author: String,
    pub topic: String,
    pub title: String,
    pub audience: Audience,
    /// The agents a `listed` post is shared with, besides its author.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub share_with: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<u64>,
    /// The post that started this thread; the post itself when it replies to none.
    pub thread: u64,
    pub parts: Vec<PartSummary>,
    /// The post's size encoded as JSON.
    pub bytes: u64,
    /// SHA-256 of the post as recorded; pins exactly what was read.
    pub hash: String,
    pub posted_at_unix: i64,
}

/// Which posts a listing or search covers. Every field narrows it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BoardFilter {
    /// A topic or topic folder: `mint` matches `mint` and `mint/...`.
    pub topic: Option<String>,
    pub author: Option<String>,
    /// Only posts numbered above this.
    pub after: Option<u64>,
    /// Only the thread this post started.
    pub thread: Option<u64>,
    /// Only posts with a part of this kind.
    pub kind: Option<PartKind>,
    /// Only posts shared this way.
    pub audience: Option<Audience>,
}

/// Tools whose `board_read` records mean the agent read a post's parts, not
/// only its header or a search excerpt.
pub const PART_READS: [&str; 2] = ["board_read", "board_copy"];

/// The request and result a `board_read` action records: the tool and its
/// arguments, and the number and hash of each post it returned.
#[must_use]
pub fn read_record(
    tool: &str,
    arguments: &impl Serialize,
    posts: &[BoardHeader],
) -> (Value, Value) {
    (
        serde_json::json!({"tool": tool, "arguments": arguments}),
        serde_json::json!({"posts": posts
            .iter()
            .map(|header| serde_json::json!({"post": header.post, "hash": header.hash}))
            .collect::<Vec<_>>()}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn post() -> BoardPost {
        serde_json::from_value(json!({
            "topic": "mint/restart-swap", "title": "Swap accepted after restart",
            "share_with": ["bob", "carol"], "reply_to": 38,
            "parts": [
                {"name": "note", "kind": "text", "body": "one\ntwo"},
                {"name": "repro", "kind": "code", "lang": "sh", "body": "echo hi"},
                {"name": "receipt", "kind": "json", "body": {"amount": 700}}]}))
        .unwrap()
    }

    #[test]
    fn a_post_says_who_reads_it_and_what_its_parts_hold() {
        let mut post = post();
        post.validate().unwrap();
        assert_eq!(post.audience(), Audience::Listed);
        let summaries = post.summaries();
        assert_eq!((summaries[0].lines, summaries[0].chars), (2, 7));
        assert_eq!(post.parts[2].text(), "{\n  \"amount\": 700\n}");
        post.share_with.clear();
        assert_eq!(post.audience(), Audience::OnlyAuthor);
        post.share = true;
        assert_eq!(post.audience(), Audience::Cell);
    }

    type Change = Box<dyn Fn(&mut BoardPost)>;

    #[test]
    fn malformed_posts_are_refused_with_the_rule_they_break() {
        let cases: Vec<(&str, Change)> = vec![
            ("topic", Box::new(|p| p.topic = "Mint/x".into())),
            ("topic", Box::new(|p| p.topic = "mint//x".into())),
            ("topic", Box::new(|p| p.topic = "a/b/c/d/e/f/g/h/i".into())),
            ("title", Box::new(|p| p.title = "two\nlines".into())),
            ("title", Box::new(|p| p.title = " padded".into())),
            ("title", Box::new(|p| p.title = "x".repeat(201))),
            ("not both", Box::new(|p| p.share = true)),
            (
                "share_with",
                Box::new(|p| p.share_with = vec!["bad name".into()]),
            ),
            ("reply_to", Box::new(|p| p.reply_to = Some(0))),
            ("parts", Box::new(|p| p.parts.clear())),
            ("twice", Box::new(|p| p.parts[1].name = "note".into())),
            ("string", Box::new(|p| p.parts[0].body = json!({"a": 1}))),
            ("lang", Box::new(|p| p.parts[0].lang = Some("sh".into()))),
            (
                "bytes",
                Box::new(|p| p.parts[0].body = json!("x".repeat(MAX_POST_BYTES))),
            ),
        ];
        for (rule, change) in cases {
            let mut broken = post();
            change(&mut broken);
            let error = broken.validate().unwrap_err();
            assert!(error.contains(rule), "{rule}: {error}");
        }
        assert!(validate_topic("mint", "topic").is_ok());
    }
}
