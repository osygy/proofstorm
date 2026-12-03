//! The cell board's tools. A post is recorded as a `board_post` action; each
//! list, search or read is recorded as one `board_read` action naming the
//! posts it returned and their hashes, so the activity shows who read what.
use crate::{
    CallToolResult, ErrorData, MAX_AGENT_RESPONSE_BYTES, coded_invalid_request, developer_result,
    read_query, store_error,
};
use proofstorm_core::{
    Capability, OperationKind,
    board::{
        BoardFilter, BoardHeader, BoardPart, BoardPost, PartKind, read_record, validate_topic,
    },
    digest_json,
};
use proofstorm_store::{BoardReader, LocalAction, Store};
use regex::Regex;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Most posts one search reads.
const SCAN_LIMIT: usize = 200;
/// Most hits shown for one post; `more_hits` says there were others.
const HITS_PER_POST: usize = 3;
const MAX_READ_CHARS: usize = 4000;
const MAX_REQUEST_ID_BYTES: usize = 128;

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BoardPostRequest {
    /// The cell.
    pub name: String,
    /// Retry key: the same `request_id` and post return the first post. Use a
    /// new one for each new post.
    pub request_id: String,
    /// Where the post belongs, as a path such as `mint/restart-swap`. Lists and
    /// searches take a topic folder: `mint` covers `mint/...`.
    pub topic: String,
    /// One line saying what the post is.
    pub title: String,
    /// Share with every agent on the cell.
    #[serde(default)]
    pub share: bool,
    /// Share with these agents only, by agent name. With neither share field
    /// only you can read the post.
    #[serde(default)]
    pub share_with: Vec<String>,
    /// The number of the post this answers; the reply joins its thread.
    #[serde(default)]
    pub reply_to: Option<u64>,
    /// 1..=16 named parts, up to 64 KiB in all:
    /// `{"name":"note","kind":"text","body":"..."}`,
    /// `{"name":"repro","kind":"code","lang":"sh","body":"..."}`,
    /// `{"name":"receipt","kind":"json","body":{...}}`.
    pub parts: Vec<BoardPart>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BoardListRequest {
    /// The cell.
    pub name: String,
    /// A topic or topic folder: `mint` covers `mint` and `mint/...`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    /// Only this agent's posts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    /// Only posts numbered above this, such as the newest you have seen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<u64>,
    /// Only the thread this post started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<u64>,
    /// Only posts with a part of this kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<PartKind>,
    /// Continue below this number: the previous page's `next_before`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<u64>,
    #[serde(default = "default_list_limit")]
    #[schemars(range(min = 1, max = 50))]
    pub limit: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BoardSearchRequest {
    /// The cell.
    pub name: String,
    /// Text to find in titles and parts, line by line.
    pub query: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub regex: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub case_insensitive: bool,
    /// A topic or topic folder: `mint` covers `mint` and `mint/...`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    /// Only this agent's posts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    /// Only posts numbered above this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<u64>,
    /// Only the thread this post started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<u64>,
    /// Only posts with a part of this kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<PartKind>,
    /// Continue below this number: the previous page's `next_before`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<u64>,
    /// Most matching posts to return.
    #[serde(default = "default_search_limit")]
    #[schemars(range(min = 1, max = 50))]
    pub limit: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BoardReadRequest {
    /// The cell.
    pub name: String,
    /// The post's number.
    pub post: u64,
    /// The part to read; the first part when left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part: Option<String>,
    /// Start this many characters in: the previous read's `next_offset`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<usize>,
    /// Start at this line (1 is the first), such as a search hit's line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_line: Option<usize>,
    /// For a json part, an RFC 6901 pointer to read inside it, such as `/amount`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pointer: Option<String>,
    /// Most characters to return.
    #[serde(default = "default_read_limit")]
    #[schemars(range(min = 1, max = 4000))]
    pub limit: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BoardCopyRequest {
    /// The cell.
    pub name: String,
    /// The post's number.
    pub post: u64,
    /// The part to copy; the first part when left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part: Option<String>,
    /// The workspace component to write into.
    pub component: String,
    /// Destination relative to /workspace, usually src/script.sh.
    pub path: String,
    /// Make the file executable.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub executable: bool,
    /// Retry key, as for `workspace_upload`: reuse it only for the same part,
    /// path and executable flag.
    pub request_id: String,
}

const fn default_list_limit() -> u32 {
    20
}

const fn default_search_limit() -> u32 {
    10
}

const fn default_read_limit() -> usize {
    2000
}

#[derive(Debug, Serialize)]
struct Posted {
    operation_id: String,
    #[serde(flatten)]
    header: BoardHeader,
}

#[derive(Debug, Serialize)]
struct Listed {
    posts: Vec<BoardHeader>,
    next_before: Option<u64>,
}

#[derive(Debug, Serialize)]
struct Found {
    matches: Vec<PostMatch>,
    scanned: usize,
    next_before: Option<u64>,
}

#[derive(Debug, Serialize)]
struct PostMatch {
    #[serde(flatten)]
    header: BoardHeader,
    hits: Vec<Hit>,
    more_hits: bool,
}

#[derive(Debug, Serialize)]
struct Hit {
    /// The part the hit is in; none for the title.
    part: Option<String>,
    line: usize,
    excerpt: String,
}

#[derive(Debug, Serialize)]
struct Read {
    #[serde(flatten)]
    header: BoardHeader,
    part: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pointer: Option<String>,
    offset: usize,
    total_chars: usize,
    text: String,
    next_offset: Option<usize>,
}

/// Who is calling, and where.
pub(super) struct Caller<'a> {
    pub store: &'a Store,
    pub workspace: &'a str,
    pub principal: &'a str,
}

impl Caller<'_> {
    fn cell(&self, name: &str, capability: Capability) -> Result<String, ErrorData> {
        self.store
            .resolve_cell_reference_for(self.workspace, self.principal, name, capability)
            .map_err(store_error)
    }

    pub(super) fn post(&self, request: BoardPostRequest) -> Result<CallToolResult, ErrorData> {
        if request.request_id.is_empty() || request.request_id.len() > MAX_REQUEST_ID_BYTES {
            return Err(coded_invalid_request(
                "board_post_invalid",
                format!("request_id is 1..={MAX_REQUEST_ID_BYTES} bytes"),
            ));
        }
        let instance = self.cell(&request.name, Capability::BoardPost)?;
        // The agent's retry key, kept apart from every other agent's.
        let action_id = format!(
            "board-post-{}",
            &digest_json(&(self.workspace, self.principal, &request.request_id))[7..47]
        );
        let post = BoardPost {
            topic: request.topic,
            title: request.title,
            share: request.share,
            share_with: request.share_with,
            reply_to: request.reply_to,
            parts: request.parts,
        };
        let (operation, header) = self
            .store
            .board_post(self.workspace, self.principal, &instance, &action_id, &post)
            .map_err(store_error)?;
        developer_result(Posted {
            operation_id: operation.id,
            header,
        })
    }

    pub(super) fn list(&self, request: &BoardListRequest) -> Result<CallToolResult, ErrorData> {
        if !(1..=50).contains(&request.limit) {
            return Err(coded_invalid_request(
                "board_page_invalid",
                "limit is 1..=50",
            ));
        }
        let filter = filter(
            request.topic.as_ref(),
            request.author.as_ref(),
            request.after,
            request.thread,
            request.kind,
        )?;
        let instance = self.cell(&request.name, Capability::BoardRead)?;
        let (posts, next_before) = self
            .store
            .board_headers(
                self.workspace,
                BoardReader::Agent(self.principal),
                &instance,
                &filter,
                request.before,
                request.limit,
            )
            .map_err(store_error)?;
        let mut listed = Listed { posts, next_before };
        // Parts summaries are small, but a full page must still fit.
        while read_query::wire_size(&listed)? > MAX_AGENT_RESPONSE_BYTES {
            let Some(last) = listed.posts.pop() else {
                break;
            };
            listed.next_before = Some(last.post);
        }
        self.record(&instance, "board_list", request, &listed.posts)?;
        developer_result(listed)
    }

    pub(super) fn search(&self, request: &BoardSearchRequest) -> Result<CallToolResult, ErrorData> {
        if request.query.is_empty() {
            return Err(coded_invalid_request(
                "board_search_query_empty",
                "query is the text to find; board_list shows every post",
            ));
        }
        if !(1..=50).contains(&request.limit) {
            return Err(coded_invalid_request(
                "board_page_invalid",
                "limit is 1..=50",
            ));
        }
        let regex = read_query::pattern(&request.query, request.regex, request.case_insensitive)?;
        let filter = filter(
            request.topic.as_ref(),
            request.author.as_ref(),
            request.after,
            request.thread,
            request.kind,
        )?;
        let instance = self.cell(&request.name, Capability::BoardRead)?;
        let mut found = Found {
            matches: Vec::new(),
            scanned: 0,
            next_before: None,
        };
        let mut before = request.before;
        'scan: loop {
            let (posts, next) = self
                .store
                .board_posts(
                    self.workspace,
                    BoardReader::Agent(self.principal),
                    &instance,
                    &filter,
                    before,
                    50,
                )
                .map_err(store_error)?;
            let count = posts.len();
            for (index, (header, post)) in posts.into_iter().enumerate() {
                let number = header.post;
                if let Some(matched) = matches(&regex, header, &post) {
                    found.matches.push(matched);
                    if read_query::wire_size(&found)? + 64 > MAX_AGENT_RESPONSE_BYTES {
                        // Leave this post for the next page.
                        found.matches.pop();
                        found.next_before = Some(number.saturating_add(1));
                        break 'scan;
                    }
                }
                found.scanned += 1;
                before = Some(number);
                let more = index + 1 < count || next.is_some();
                found.next_before = more.then_some(number);
                if found.matches.len() >= request.limit as usize || found.scanned >= SCAN_LIMIT {
                    break 'scan;
                }
            }
            if next.is_none() {
                break;
            }
        }
        let returned: Vec<_> = found.matches.iter().map(|m| m.header.clone()).collect();
        self.record(&instance, "board_search", request, &returned)?;
        developer_result(found)
    }

    pub(super) fn read(&self, request: &BoardReadRequest) -> Result<CallToolResult, ErrorData> {
        if !(1..=MAX_READ_CHARS).contains(&request.limit) {
            return Err(coded_invalid_request(
                "board_read_invalid",
                format!("limit is 1..={MAX_READ_CHARS} characters"),
            ));
        }
        if request.offset.is_some() && request.start_line.is_some() {
            return Err(coded_invalid_request(
                "board_read_invalid",
                "give offset or start_line, not both",
            ));
        }
        if let Some(pointer) = &request.pointer {
            read_query::validate_pointer(pointer)?;
        }
        let instance = self.cell(&request.name, Capability::BoardRead)?;
        let (header, post) = self
            .store
            .board_post_read(
                self.workspace,
                BoardReader::Agent(self.principal),
                &instance,
                request.post,
            )
            .map_err(store_error)?;
        let part = part(&post, header.post, request.part.as_ref())?;
        let text = match &request.pointer {
            None => part.text(),
            Some(pointer) => {
                if part.kind != PartKind::Json {
                    return Err(coded_invalid_request(
                        "board_read_invalid",
                        format!(
                            "pointer reads inside json parts; {} is {}",
                            part.name,
                            part.kind.as_str()
                        ),
                    ));
                }
                let value = part.body.pointer(pointer).ok_or_else(|| {
                    coded_invalid_request(
                        "board_pointer_missing",
                        format!("{pointer} is not in part {}", part.name),
                    )
                })?;
                match value {
                    Value::String(text) => text.clone(),
                    other => serde_json::to_string_pretty(other).unwrap_or_default(),
                }
            }
        };
        let total_chars = text.chars().count();
        let offset = match request.start_line {
            Some(line) => text
                .split_inclusive('\n')
                .take(line.saturating_sub(1))
                .map(|line| line.chars().count())
                .sum(),
            None => request.offset.unwrap_or(0),
        }
        .min(total_chars);
        let mut limit = request.limit;
        let read = loop {
            let end = offset.saturating_add(limit).min(total_chars);
            let read = Read {
                header: header.clone(),
                part: part.name.clone(),
                pointer: request.pointer.clone(),
                offset,
                total_chars,
                text: text.chars().skip(offset).take(end - offset).collect(),
                next_offset: (end < total_chars).then_some(end),
            };
            // Escaped control characters can grow a slice past the response size.
            if limit == 1 || read_query::wire_size(&read)? <= MAX_AGENT_RESPONSE_BYTES {
                break read;
            }
            limit /= 2;
        };
        self.record(
            &instance,
            "board_read",
            request,
            std::slice::from_ref(&header),
        )?;
        developer_result(read)
    }

    /// The bytes `board_copy` writes: the part as `board_read` shows it whole.
    /// The read is recorded before anything is written.
    pub(super) fn copy_source(&self, request: &BoardCopyRequest) -> Result<Vec<u8>, ErrorData> {
        proofstorm_core::workspace::validate_path(&request.path)
            .map_err(|message| coded_invalid_request("board_copy_invalid", message))?;
        let instance = self.cell(&request.name, Capability::BoardRead)?;
        let (header, post) = self
            .store
            .board_post_read(
                self.workspace,
                BoardReader::Agent(self.principal),
                &instance,
                request.post,
            )
            .map_err(store_error)?;
        let bytes = part(&post, header.post, request.part.as_ref())?
            .text()
            .into_bytes();
        self.record(
            &instance,
            "board_copy",
            request,
            std::slice::from_ref(&header),
        )?;
        Ok(bytes)
    }

    /// Record one read: the tool, its arguments, and each post it returned.
    fn record(
        &self,
        instance: &str,
        tool: &str,
        arguments: &impl Serialize,
        posts: &[BoardHeader],
    ) -> Result<(), ErrorData> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        // IDs are workspace-wide and clocks can be coarse: the agent and the
        // process keep two agents' reads apart.
        let agent = &digest_json(&self.principal)[7..19];
        let id = format!(
            "board-read-{agent}-{:x}-{nanos:x}-{:x}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        let (request, result) = read_record(tool, arguments, posts);
        self.store
            .record_local_action(
                self.workspace,
                self.principal,
                &LocalAction {
                    instance_id: instance,
                    id: &id,
                    kind: OperationKind::BoardRead,
                    capability: Capability::BoardRead,
                    request: &request,
                    result: &result,
                },
            )
            .map(|_| ())
            .map_err(store_error)
    }
}

/// The named part of a post, or its first.
fn part<'a>(
    post: &'a BoardPost,
    number: u64,
    name: Option<&String>,
) -> Result<&'a BoardPart, ErrorData> {
    match name {
        None => post.parts.first(),
        Some(name) => post.parts.iter().find(|part| &part.name == name),
    }
    .ok_or_else(|| {
        coded_invalid_request(
            "board_part_unknown",
            format!(
                "post {number} has parts {}",
                post.parts
                    .iter()
                    .map(|part| part.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        )
    })
}

fn filter(
    topic: Option<&String>,
    author: Option<&String>,
    after: Option<u64>,
    thread: Option<u64>,
    kind: Option<PartKind>,
) -> Result<BoardFilter, ErrorData> {
    if let Some(topic) = topic {
        validate_topic(topic, "topic")
            .map_err(|message| coded_invalid_request("board_filter_invalid", message))?;
    }
    Ok(BoardFilter {
        topic: topic.cloned(),
        author: author.cloned(),
        after,
        thread,
        kind,
        audience: None,
    })
}

/// The title and part lines of `post` that match, or none.
fn matches(regex: &Regex, header: BoardHeader, post: &BoardPost) -> Option<PostMatch> {
    let mut hits = Vec::new();
    let mut total = 0;
    let texts = std::iter::once((None, post.title.clone())).chain(
        post.parts
            .iter()
            .map(|part| (Some(part.name.clone()), part.text())),
    );
    for (part, text) in texts {
        for (index, line) in text.lines().enumerate() {
            let Some(found) = regex.find(line) else {
                continue;
            };
            total += 1;
            if hits.len() < HITS_PER_POST {
                let start = line[..found.start()].chars().count().saturating_sub(60);
                hits.push(Hit {
                    part: part.clone(),
                    line: index + 1,
                    excerpt: line.chars().skip(start).take(180).collect(),
                });
            }
        }
    }
    (total > 0).then_some(PostMatch {
        header,
        more_hits: total > hits.len(),
        hits,
    })
}
