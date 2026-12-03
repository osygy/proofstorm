//! Pure presentation helpers for the board, also checked by native tests.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
use proofstorm_core::board::{Audience, BoardHeader, BoardPart, PartKind};
use proofstorm_view::BoardTopic;
use std::collections::BTreeMap;

/// Lines a long part shows until asked for all of it.
pub const PREVIEW_LINES: usize = 40;

/// One row of the topic tree: a topic, or a folder of topics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopicNode {
    /// What a filter on this row asks for: the topic, or the folder's prefix.
    pub path: String,
    pub label: String,
    pub depth: usize,
    /// Posts under this row: the topic's own and every topic below it.
    pub posts: u64,
}

/// The topics as a tree, a folder before what it holds.
pub fn topic_tree(topics: &[BoardTopic]) -> Vec<TopicNode> {
    let mut nodes: BTreeMap<Vec<&str>, (u64, bool)> = BTreeMap::new();
    for topic in topics {
        let segments: Vec<&str> = topic.topic.split('/').collect();
        for depth in 1..=segments.len() {
            let node = nodes.entry(segments[..depth].to_vec()).or_default();
            node.0 += topic.posts;
            node.1 |= depth < segments.len();
        }
    }
    nodes
        .into_iter()
        .map(|(segments, (posts, folder))| TopicNode {
            path: segments.join("/"),
            label: format!(
                "{}{}",
                segments.last().copied().unwrap_or_default(),
                if folder { "/" } else { "" }
            ),
            depth: segments.len() - 1,
            posts,
        })
        .collect()
}

/// Who can read a post, in a row's few words.
pub fn audience_chip(header: &BoardHeader) -> String {
    match header.audience {
        Audience::Cell => "Whole cell".into(),
        Audience::Listed => format!("→ {}", header.share_with.join(", ")),
        Audience::OnlyAuthor => format!("Only {}", header.author),
    }
}

/// Who can read a post, in full.
pub fn audience_sentence(header: &BoardHeader) -> String {
    match header.audience {
        Audience::Cell => "Shared with the whole cell".into(),
        Audience::Listed => format!(
            "Shared with {} and {}",
            header.share_with.join(", "),
            header.author
        ),
        Audience::OnlyAuthor => format!("Only {} can read this", header.author),
    }
}

/// A post's parts as a row shows them: `note · repro sh · receipt json`.
pub fn parts_summary(header: &BoardHeader) -> String {
    header
        .parts
        .iter()
        .map(|part| match part.kind {
            PartKind::Text => part.name.clone(),
            PartKind::Code => format!("{} {}", part.name, part.lang.as_deref().unwrap_or("code")),
            PartKind::Json => format!("{} json", part.name),
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

/// A part's heading: `repro · code · sh · 4 lines`.
pub fn part_label(part: &BoardPart, lines: usize) -> String {
    let mut label = format!("{} · {}", part.name, part.kind.as_str());
    if let Some(lang) = &part.lang {
        label = format!("{label} · {lang}");
    }
    format!(
        "{label} · {lines} {}",
        if lines == 1 { "line" } else { "lines" }
    )
}

/// The first `lines` lines of a longer text; none when it is that short.
pub fn preview(text: &str, lines: usize) -> Option<String> {
    (text.lines().count() > lines).then(|| text.lines().take(lines).collect::<Vec<_>>().join("\n"))
}

/// A byte count for people: `812 B`, `1.9 KB`.
pub fn size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else {
        let tenths = bytes * 10 / 1024;
        format!("{}.{} KB", tenths / 10, tenths % 10)
    }
}

/// A digest's algorithm, first and last four characters: `sha256:4be1…9c02`.
pub fn short_hash(hash: &str) -> String {
    let (algorithm, hex) = hash.split_once(':').unwrap_or(("", hash));
    if hex.len() <= 8 || !hex.is_ascii() {
        return hash.to_owned();
    }
    let prefix = if algorithm.is_empty() {
        String::new()
    } else {
        format!("{algorithm}:")
    };
    format!("{prefix}{}…{}", &hex[..4], &hex[hex.len() - 4..])
}

#[cfg(test)]
mod tests {
    use super::*;
    use proofstorm_core::board::PartSummary;

    fn topics(list: &[(&str, u64)]) -> Vec<BoardTopic> {
        list.iter()
            .map(|(topic, posts)| BoardTopic {
                topic: (*topic).into(),
                posts: *posts,
            })
            .collect()
    }

    #[test]
    fn topics_form_folders_that_count_everything_below_them() {
        let tree = topic_tree(&topics(&[
            ("mint", 1),
            ("mint-lab", 2),
            ("mint/restart-swap", 4),
            ("mint/swap/fees", 1),
            ("notes", 3),
        ]));
        let rows: Vec<_> = tree
            .iter()
            .map(|node| {
                (
                    node.path.as_str(),
                    node.label.as_str(),
                    node.depth,
                    node.posts,
                )
            })
            .collect();
        assert_eq!(
            rows,
            [
                ("mint", "mint/", 0, 6),
                ("mint/restart-swap", "restart-swap", 1, 4),
                ("mint/swap", "swap/", 1, 1),
                ("mint/swap/fees", "fees", 2, 1),
                ("mint-lab", "mint-lab", 0, 2),
                ("notes", "notes", 0, 3),
            ]
        );
    }

    fn header(audience: Audience, share_with: &[&str]) -> BoardHeader {
        BoardHeader {
            post: 41,
            author: "alice".into(),
            topic: "mint/restart-swap".into(),
            title: "Swap accepted after restart".into(),
            audience,
            share_with: share_with.iter().map(|&name| name.into()).collect(),
            reply_to: None,
            thread: 41,
            parts: vec![
                PartSummary {
                    name: "note".into(),
                    kind: PartKind::Text,
                    lang: None,
                    lines: 3,
                    chars: 90,
                },
                PartSummary {
                    name: "repro".into(),
                    kind: PartKind::Code,
                    lang: Some("sh".into()),
                    lines: 4,
                    chars: 120,
                },
                PartSummary {
                    name: "receipt".into(),
                    kind: PartKind::Json,
                    lang: None,
                    lines: 5,
                    chars: 60,
                },
            ],
            bytes: 1946,
            hash: "sha256:4be1aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa9c02".into(),
            posted_at_unix: 0,
        }
    }

    #[test]
    fn rows_say_who_reads_a_post_and_what_it_holds() {
        let listed = header(Audience::Listed, &["bob", "carol"]);
        assert_eq!(audience_chip(&listed), "→ bob, carol");
        assert_eq!(
            audience_sentence(&listed),
            "Shared with bob, carol and alice"
        );
        assert_eq!(audience_chip(&header(Audience::Cell, &[])), "Whole cell");
        let private = header(Audience::OnlyAuthor, &[]);
        assert_eq!(audience_chip(&private), "Only alice");
        assert_eq!(audience_sentence(&private), "Only alice can read this");
        assert_eq!(parts_summary(&listed), "note · repro sh · receipt json");
        assert_eq!(size(listed.bytes), "1.9 KB");
        assert_eq!(size(812), "812 B");
        assert_eq!(short_hash(&listed.hash), "sha256:4be1…9c02");
        assert_eq!(short_hash("short"), "short");
    }

    #[test]
    fn long_parts_show_their_first_lines_until_asked() {
        let text = (1..=45)
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(
            preview(&text, PREVIEW_LINES).unwrap().lines().count(),
            PREVIEW_LINES
        );
        assert!(preview("one\ntwo", PREVIEW_LINES).is_none());
        let part = BoardPart {
            name: "repro".into(),
            kind: PartKind::Code,
            lang: Some("sh".into()),
            body: serde_json::Value::String("a".into()),
        };
        assert_eq!(part_label(&part, 4), "repro · code · sh · 4 lines");
        assert_eq!(part_label(&part, 1), "repro · code · sh · 1 line");
    }
}
