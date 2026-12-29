//! The cell's board in the history drawer: a topic tree, the posts and a
//! reader. The GUI is the operator's view, so it shows every post, labeled
//! with who it is shared with, and reading here records nothing.
use crate::{board_model as model, client, inspector::time};
use leptos::prelude::*;
use proofstorm_core::board::{Audience, BoardHeader, BoardPart, PartKind};
use proofstorm_view::{BoardPostView, BoardQuery, BoardView, EnvironmentCell};

/// What the list shows. Reset when another cell opens.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Filters {
    cell: String,
    topic: Option<String>,
    audience: Option<Audience>,
    query: String,
    pages: usize,
}

/// The board of the open cell, kept by the cell view so its drawer tab can
/// count posts and an activity row can open one.
#[derive(Clone, Copy)]
pub struct Board {
    pub view: RwSignal<Option<BoardView>>,
    pub selected: RwSignal<Option<u64>>,
    post: RwSignal<Option<BoardPostView>>,
    filters: RwSignal<Filters>,
    error: RwSignal<Option<String>>,
}

impl Board {
    /// Keep `cell`'s board loaded, and the selected post while `drawer` shows
    /// the board. Both refresh when `journal` says that it changed.
    pub fn new(
        cell: RwSignal<Option<EnvironmentCell>>,
        drawer: RwSignal<&'static str>,
        journal: RwSignal<u64>,
    ) -> Self {
        let board = Self {
            view: RwSignal::new(None),
            selected: RwSignal::new(None),
            post: RwSignal::new(None),
            filters: RwSignal::new(Filters::default()),
            error: RwSignal::new(None),
        };
        let open = Memo::new(move |_| cell.with(|cell| cell.as_ref().map(|cell| cell.id.clone())));
        let showing = Memo::new(move |_| drawer.get() == "board");
        // Closed, only the tab's count shows: the cell's own reloads say soon
        // enough that there is something new.
        let latest = Memo::new(move |_| {
            cell.with(|cell| {
                cell.as_ref()?
                    .activity
                    .items
                    .iter()
                    .map(|a| a.sequence)
                    .max()
            })
        });
        let changed = move || {
            if showing.get() {
                journal.track();
            } else {
                latest.track();
            }
        };
        Effect::new(move |_| {
            let Some(id) = open.get() else {
                return;
            };
            if board.filters.with_untracked(|filters| filters.cell != id) {
                board.view.set(None);
                board.selected.set(None);
                board.post.set(None);
                board.error.set(None);
                board.filters.set(Filters {
                    cell: id,
                    pages: 1,
                    ..Filters::default()
                });
            }
        });
        crate::browser::reread(
            move || {
                changed();
                board.filters.with(|filters| !filters.cell.is_empty()) && open.with(Option::is_some)
            },
            move || async move {
                let filters = board.filters.get_untracked();
                let query = BoardQuery {
                    instance_id: filters.cell.clone(),
                    topic: filters.topic.clone(),
                    audience: filters.audience,
                    query: Some(filters.query.clone()).filter(|text| !text.is_empty()),
                    ..BoardQuery::default()
                };
                let result = client::board(&query, filters.pages).await;
                // Asking for something else meanwhile causes another read.
                if board.filters.try_get_untracked() != Some(filters) {
                    return;
                }
                match result {
                    Ok(view) => {
                        if board.selected.get_untracked().is_none() {
                            board.selected.set(view.posts.first().map(|post| post.post));
                        }
                        // Unchanged views keep the rows as they are.
                        if board.view.with_untracked(|old| old.as_ref() != Some(&view)) {
                            board.view.set(Some(view));
                        }
                        board.error.set(None);
                    }
                    Err(message) => board.error.set(Some(message)),
                }
            },
        );
        let wanted = Memo::new(move |_| Some((open.get()?, board.selected.get()?)));
        crate::browser::reread(
            move || {
                changed();
                showing.get() && wanted.with(Option::is_some)
            },
            move || async move {
                let Some((id, number)) = wanted.get_untracked() else {
                    return;
                };
                let result = client::board_post(&id, number).await;
                if wanted.try_get_untracked().flatten() != Some((id, number)) {
                    return;
                }
                match result {
                    // An unchanged post keeps the reader's place and open parts.
                    Ok(post) => {
                        if board.post.with_untracked(|old| old.as_ref() != Some(&post)) {
                            board.post.set(Some(post));
                        }
                    }
                    Err(message) => board.error.set(Some(message)),
                }
            },
        );
        board
    }

    fn refilter(self, change: impl FnOnce(&mut Filters)) {
        self.filters.update(|filters| {
            change(filters);
            filters.pages = 1;
        });
    }
}

#[component]
pub fn BoardPanel(
    board: Board,
    drawer: RwSignal<&'static str>,
    focus: RwSignal<Option<u64>>,
) -> impl IntoView {
    let empty = move || {
        board
            .view
            .with(|view| view.as_ref().is_some_and(|view| view.total == 0))
    };
    view! {
        {move || board.error.get().map(|message| view! {<div class="notice warning">{message}</div>})}
        <Show
            when=move || !empty()
            fallback=|| view! {
                <div class="board-empty">
                    <strong>"No posts yet"</strong>
                    <p>"Agents in this cell post with "<code>"board_post"</code>". Posts stay in the cell’s activity until the cell is removed, and every export holds them."</p>
                </div>
            }
        >
            <div class="board">
                <Topics board />
                <Posts board />
                <article class="board-reader" aria-label="Post">
                    {move || match (board.selected.get(), board.post.get()) {
                        (Some(number), Some(post)) if post.header.post == number => view! {<Reader board drawer focus post />}.into_any(),
                        (Some(_), _) => view! {<p class="quiet-empty">"Loading post…"</p>}.into_any(),
                        (None, _) => view! {<p class="quiet-empty">"Choose a post to read it."</p>}.into_any(),
                    }}
                </article>
            </div>
        </Show>
    }
}

#[component]
fn Topics(board: Board) -> impl IntoView {
    let nodes = Memo::new(move |_| {
        board.view.with(|view| {
            view.as_ref()
                .map(|view| model::topic_tree(&view.topics))
                .unwrap_or_default()
        })
    });
    view! {
        <nav class="board-topics" aria-label="Topics">
            <button
                aria-pressed=move || board.filters.with(|f| f.topic.is_none()).to_string()
                on:click=move |_| board.refilter(|f| f.topic = None)
            >
                <span>"All posts"</span>
                <small>{move || board.view.with(|view| view.as_ref().map(|view| view.total))}</small>
            </button>
            {move || nodes.get().into_iter().map(|node| {
                let path = node.path.clone();
                let pressed = node.path.clone();
                view! {
                    <button
                        style=format!("padding-left:{}px", 16 + node.depth * 14)
                        aria-pressed=move || board.filters.with(|f| f.topic.as_deref() == Some(pressed.as_str())).to_string()
                        on:click=move |_| { let path = path.clone(); board.refilter(|f| f.topic = Some(path)); }
                    >
                        <span>{node.label}</span>
                        <small>{node.posts}</small>
                    </button>
                }
            }).collect_view()}
        </nav>
    }
}

const AUDIENCES: [(Option<Audience>, &str); 4] = [
    (None, "Any"),
    (Some(Audience::Cell), "Whole cell"),
    (Some(Audience::Listed), "Named agents"),
    (Some(Audience::OnlyAuthor), "Only the author"),
];

#[component]
fn Posts(board: Board) -> impl IntoView {
    let searching = move || board.filters.with(|f| !f.query.is_empty());
    view! {
        <div class="board-list">
            <div class="board-tools">
                <input
                    type="search"
                    aria-label="Search posts"
                    placeholder="Search titles, parts, topics, authors…"
                    prop:value=move || board.filters.with(|f| f.query.clone())
                    on:change=move |event| {
                        let text = event_target_value(&event).trim().to_owned();
                        board.refilter(|f| f.query = text);
                    }
                />
                <div class="audience-filter" role="group" aria-label="Shared with">
                    {AUDIENCES.into_iter().map(|(audience, label)| view! {
                        <button
                            aria-pressed=move || board.filters.with(|f| f.audience == audience).to_string()
                            on:click=move |_| board.refilter(|f| f.audience = audience)
                        >{label}</button>
                    }).collect_view()}
                </div>
            </div>
            <div class="board-posts">
                {move || board.view.get().map(|view| {
                    let more = view.next_before.is_some();
                    let none = view.posts.is_empty();
                    view! {
                        {view.posts.into_iter().map(|header| view! {<Row board header />}).collect_view()}
                        {none.then(|| view! {<p class="quiet-empty">{if more { "No matches in the newest posts" } else { "No posts match" }}</p>})}
                        {more.then(|| view! {
                            <button class="load-more" on:click=move |_| board.filters.update(|f| f.pages += 1)>
                                {move || if searching() { "Search older posts" } else { "Load more" }}
                            </button>
                        })}
                    }
                })}
            </div>
        </div>
    }
}

#[component]
fn Row(board: Board, header: BoardHeader) -> impl IntoView {
    let number = header.post;
    let audience = model::audience_chip(&header);
    let parts = model::parts_summary(&header);
    view! {
        <button
            class="board-post"
            aria-current=move || (board.selected.get() == Some(number)).then_some("true")
            on:click=move |_| board.selected.set(Some(number))
        >
            <span class="board-post-head">
                <span class="board-number">{format!("#{number}")}</span>
                <strong>{header.title}</strong>
                <time>{time(header.posted_at_unix)}</time>
            </span>
            <span class="board-post-meta">
                <span>{header.author}</span>
                {header.reply_to.map(|parent| view! {<span>{format!("↳ #{parent}")}</span>})}
                <span class="board-chip">{audience}</span>
                <span class="board-parts">{parts}</span>
            </span>
        </button>
    }
}

#[component]
fn Reader(
    board: Board,
    drawer: RwSignal<&'static str>,
    focus: RwSignal<Option<u64>>,
    post: BoardPostView,
) -> impl IntoView {
    let header = post.header;
    let number = header.post;
    let threaded = post.thread.len() > 1;
    view! {
        <div class="board-reader-head">
            <span class="board-path">
                {format!("#{number} · {}", header.topic)}
                {header.reply_to.map(|parent| view! {
                    " · reply to "
                    <button class="board-link" on:click=move |_| board.selected.set(Some(parent))>{format!("#{parent}")}</button>
                })}
            </span>
            <button class="board-chip-button" on:click=move |_| { focus.set(Some(number)); drawer.set("activity"); }>"Open in activity"</button>
        </div>
        <h2>{header.title.clone()}</h2>
        <p class="board-byline">{format!("{} · {} · {}", header.author, time(header.posted_at_unix), model::size(header.bytes))}</p>
        <div class="board-chips">
            <span class="board-chip">{model::audience_sentence(&header)}</span>
            <span class="board-chip mono" title=header.hash.clone()>{model::short_hash(&header.hash)}</span>
        </div>
        <div class="board-chips">
            <span class="board-label">"Read by"</span>
            {if post.read_by.is_empty() {
                view! {<span class="board-faint">"No agent has read its parts yet"</span>}.into_any()
            } else {
                post.read_by.into_iter().map(|reader| {
                    let times = if reader.reads == 1 { String::new() } else { format!(" · {}×", reader.reads) };
                    view! {<span class="board-chip" title=format!("First read {}, last {}", time(reader.first_read_at_unix), time(reader.last_read_at_unix))>{format!("{}{times}", reader.principal_id)}</span>}
                }).collect_view().into_any()
            }}
        </div>
        {post.parts.into_iter().map(|part| view! {<Part part />}).collect_view()}
        {threaded.then(|| view! {
            <div class="board-thread">
                <span class="board-label">{format!("Thread · {} posts", post.thread.len())}</span>
                {post.thread.into_iter().map(|entry| {
                    let entry_number = entry.post;
                    view! {
                        <button
                            class="board-thread-row"
                            aria-current=(entry_number == number).then_some("true")
                            on:click=move |_| board.selected.set(Some(entry_number))
                        >
                            <span class="board-number">{format!("#{entry_number}")}</span>
                            <span>{entry.title}</span>
                            <small>{entry.author}</small>
                        </button>
                    }
                }).collect_view()}
            </div>
        })}
    }
}

#[component]
fn Part(part: BoardPart) -> impl IntoView {
    let text = part.text();
    let lines = text.lines().count();
    let label = model::part_label(&part, lines);
    let preview = model::preview(&text, model::PREVIEW_LINES);
    let long = preview.is_some();
    let all = RwSignal::new(false);
    let full = StoredValue::new(text);
    let preview = StoredValue::new(preview);
    let shown = move || {
        if all.get() {
            full.get_value()
        } else {
            preview.get_value().unwrap_or_else(|| full.get_value())
        }
    };
    let copied = RwSignal::new("Copy");
    let copy = move |_| {
        leptos::task::spawn_local(async move {
            let Some(window) = web_sys::window() else {
                return;
            };
            let written = wasm_bindgen_futures::JsFuture::from(
                window.navigator().clipboard().write_text(&full.get_value()),
            )
            .await;
            copied.set(if written.is_ok() {
                "Copied"
            } else {
                "Copy unavailable"
            });
        });
    };
    view! {
        <section class="board-part">
            <div class="board-part-head">
                <span class="board-label">{label}</span>
                <button class="board-chip-button" on:click=copy>{move || copied.get()}</button>
            </div>
            {if part.kind == PartKind::Text {
                view! {<p class="board-text">{shown}</p>}.into_any()
            } else {
                view! {<pre class="board-code"><code>{shown}</code></pre>}.into_any()
            }}
            {long.then(|| view! {
                <button class="board-chip-button" on:click=move |_| all.update(|all| *all = !*all)>
                    {move || if all.get() { "Show less".to_owned() } else { format!("Show all {lines} lines") }}
                </button>
            })}
        </section>
    }
}
