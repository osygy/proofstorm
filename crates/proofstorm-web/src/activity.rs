//! The Activity tab: the last seconds as a timeline, the whole journal as a
//! list, and the slider that replays an earlier moment.
use crate::{
    arrange::number,
    browser::{is_wide, save, saved},
    canvas_model::appearance,
    inspector::time,
    model::label,
    timeline::{self, Bar, Label, Link, Picture, WHOLE_CELL, WINDOW_MS},
    watch::{Scene, Watch},
};
use leptos::prelude::*;
use proofstorm_core::{OperationKind, OperationPhase};
use proofstorm_view::{Activity, EnvironmentCell, LIVE_SECONDS};

const TAB: &str = "proofstorm.history-tab";
const VIEW: &str = "proofstorm.activity-view";
/// Up to this many components, each has a lane all the time.
const ALWAYS_SHOWN: usize = 12;
/// Between two marks on the time axis.
const MARK_MS: i64 = 10_000;

/// The tab that was open last. The first time, Activity on a wide window.
pub fn first_tab() -> &'static str {
    match saved(TAB).as_deref() {
        Some("") => "",
        Some("agents") => "agents",
        Some("board") => "board",
        Some(_) => "activity",
        None => {
            if is_wide().unwrap_or(false) {
                "activity"
            } else {
                ""
            }
        }
    }
}
pub fn remember_tab(tab: RwSignal<&'static str>) {
    Effect::new(move |before: Option<&'static str>| {
        let tab = tab.get();
        // Opening the page is not a choice.
        if before.is_some_and(|before| before != tab) {
            // Nothing is lost if the browser refuses: it opens as before.
            let _ = save(TAB, tab);
        }
        tab
    });
}
pub fn list_first() -> bool {
    saved(VIEW).as_deref() == Some("list")
}

#[component]
pub fn ViewPicker(list: RwSignal<bool>) -> impl IntoView {
    let pick = move |as_list: bool| {
        list.set(as_list);
        let _ = save(VIEW, if as_list { "list" } else { "timeline" });
    };
    view! {
        <div class="view-picker" role="group" aria-label="Show activity as">
            <button aria-pressed=move ||(!list.get()).to_string() on:click=move |_|pick(false)>"Timeline"</button>
            <button aria-pressed=move ||list.get().to_string() on:click=move |_|pick(true)>"List"</button>
        </div>
    }
}

/// Drag back to see how the cell looked. It plays on from there.
#[component]
pub fn Replay(watch: Watch) -> impl IntoView {
    let ago = Memo::new(move |_| watch.seconds_ago());
    let words = move || match ago.get() {
        0 if watch.paused.get() => "Paused".into(),
        0 => "Replay".into(),
        seconds => format!("{} ago", crate::live::age(seconds)),
    };
    let oldest = format!("-{LIVE_SECONDS}");
    view! {
        <div class="replay">
            <label for="replay-slider">{words}</label>
            <input id="replay-slider" type="range" min=oldest max="0" step="1"
                aria-valuetext=move ||match ago.get(){0=>"Now".into(),seconds=>format!("{} ago",crate::live::age(seconds))}
                prop:value=move ||(-ago.get()).to_string()
                on:input=move |event|{if let Ok(value)=event_target_value(&event).parse::<i64>(){watch.go_back(-value);}} />
            <button disabled=move ||ago.get()==0&&!watch.paused.get() on:click=move |_|watch.go_live()>"Live"</button>
        </div>
    }
}

#[component]
pub fn ActivityList(
    cell: RwSignal<Option<EnvironmentCell>>,
    focus: RwSignal<Option<u64>>,
    open_post: impl Fn(u64) + Copy + Send + Sync + 'static,
) -> impl IntoView {
    view! {
        {move ||cell.get().map(|cell|view!{
            <div class="activity-list">
                {cell.activity.items.iter().map(|activity|{
                    let sequence=activity.sequence;
                    view!{<div id=format!("activity-{sequence}") class="activity-row" class:focused=move ||focus.get()==Some(sequence)><ActivityRow activity=activity.clone() open_post /></div>}
                }).collect_view()}
                {cell.activity.items.is_empty().then(||view!{<p class="quiet-empty">"No activity"</p>})}
            </div>
        })}
    }
}

#[component]
fn ActivityRow(
    activity: Activity,
    open_post: impl Fn(u64) + Copy + Send + Sync + 'static,
    #[prop(optional)] opened: bool,
) -> impl IntoView {
    let phase = label(&activity.phase);
    let sequence = activity.sequence;
    let post = (activity.kind == OperationKind::BoardPost).then(|| view! {<button class="activity-post" on:click=move |_| open_post(sequence)>{format!("Open post #{sequence}")}</button>});
    // A command that exited non-zero failed, whatever the action's phase.
    let failed = activity.native_exit_code.is_some_and(|code| code != 0);
    let private = activity
        .command
        .as_ref()
        .is_some_and(|command| command.private_output);
    let title = match activity.command {
        // A program with no safe subcommand to show reads as itself.
        Some(command) if command.summary.is_empty() => {
            view! {<strong class="activity-command">{command.program}</strong>}.into_any()
        }
        Some(command) => view! {<strong class="activity-command">{command.program.map(|program| view! {<span class="activity-program">{program}" "</span>})}{command.summary}</strong>}.into_any(),
        None => {
            view! {<strong>{proofstorm_view::action_title(activity.kind)}</strong>}.into_any()
        }
    };
    let accepted = time(activity.accepted_at_unix);
    // A completed command says only how it exited.
    let (outcome, when) = match (activity.phase, activity.native_exit_code) {
        (OperationPhase::Succeeded, Some(code)) => (format!("Exit {code}"), accepted),
        (phase, code) => (
            proofstorm_view::outcome_title(phase).to_owned(),
            code.map_or(accepted, |code| format!("Exit {code}")),
        ),
    };
    let who = if activity.components.is_empty() {
        activity.principal_id
    } else {
        format!(
            "{} · {}",
            activity.components.join(", "),
            activity.principal_id
        )
    };
    let details = format!(
        "{} · {}{}",
        label(&activity.kind),
        activity.id,
        if private {
            " · output kept private"
        } else {
            ""
        }
    );
    view! {
        <span class=if failed { "activity-dot failed".to_owned() } else { format!("activity-dot {phase}") }></span>
        <div class="activity-main">{title}<small>{who}</small>{post}<details class="action-details" open=opened><summary>"Details"</summary><code>{details}</code></details></div>
        <div class="activity-outcome" class:failed=failed><span>{outcome}</span><small>{when}</small></div>
    }
}

/// Where a time is, as a part of the window. The lanes slide left under the
/// line that marks the moment on screen, so everything else can stay put.
#[derive(Clone, Copy)]
struct Axis {
    /// Positions count from here. It moves on now and then to stay small.
    start_ms: Memo<i64>,
    slide: Memo<String>,
}
// Within one start, positions are small.
#[allow(clippy::cast_precision_loss)]
fn part(ms: i64) -> f64 {
    ms as f64 / WINDOW_MS as f64 * 100.0
}
impl Axis {
    fn new(watch: Watch) -> Self {
        const RESTART_MS: i64 = 3_600_000;
        let start_ms = Memo::new(move |_| watch.time.get().div_euclid(RESTART_MS) * RESTART_MS);
        // CSS moves the lanes at an even speed. It aims two seconds ahead, so
        // that they don't stall when the next second comes in late.
        let last = StoredValue::new((0_i64, 0_i64));
        let slide = Memo::new(move |_| {
            let (start, time) = (start_ms.get(), watch.time.get());
            let (old_start, old_time) = last.get_value();
            last.set_value((start, time));
            let runs = !watch.paused.get();
            let smooth = runs && start == old_start && (0..=2_500).contains(&(time - old_time));
            format!(
                "transform:translateX({:.4}%);transition:{}",
                100.0 - part(time - start + if runs { 2_000 } else { 0 }),
                if smooth {
                    "transform 2s linear"
                } else {
                    "none"
                }
            )
        });
        Self { start_ms, slide }
    }
    fn at(self, ms: i64) -> f64 {
        part(ms - self.start_ms.get())
    }
}

#[component]
#[allow(
    clippy::too_many_lines,
    reason = "one drawing: lanes, bars, links and their names"
)]
pub fn Timeline(
    watch: Watch,
    scene: Scene,
    selected: RwSignal<String>,
    open_post: impl Fn(u64) + Copy + Send + Sync + 'static,
) -> impl IntoView {
    let components = Memo::new(move |_| {
        scene.cell.with(|cell| {
            cell.iter()
                .flat_map(|cell| &cell.components.items)
                .map(|c| (c.id.clone(), c.kind))
                .collect::<Vec<_>>()
        })
    });
    let order = Memo::new(move |_| {
        components.with(|components| scene.relationships.with(|e| timeline::order(components, e)))
    });
    let picture = Memo::new(move |_| {
        let at = watch.time.get();
        let all = components.with(Vec::len) <= ALWAYS_SHOWN;
        watch.feed.with(|feed| {
            order.with(|order| {
                scene.focus.with(|focus| match focus {
                    Some(focus) => Picture::new(feed, order, at, all, Some(&|id| focus.card(id))),
                    None => Picture::new(feed, order, at, all, None),
                })
            })
        })
    });
    let axis = Axis::new(watch);
    let row = if components.with_untracked(Vec::len) <= ALWAYS_SHOWN {
        30.0
    } else {
        24.0
    };
    let lanes = Memo::new(move |_| picture.with(|p| p.lanes.clone()));
    let top = move |lane: &str| {
        let index = lanes.with(|lanes| lanes.iter().position(|id| id == lane));
        number(index.unwrap_or_default()) * row
    };
    // The action whose details show.
    let opened = RwSignal::new(None::<u64>);
    let details = move || {
        let sequence = opened.get()?;
        watch.feed.with(|feed| {
            feed.activity()
                .find(|activity| activity.sequence == sequence)
                .cloned()
        })
    };
    let marks = move || {
        let at = watch.time.get();
        let last = at.div_euclid(MARK_MS);
        (last - WINDOW_MS / MARK_MS..=last)
            .map(|mark| mark * MARK_MS)
            .collect::<Vec<_>>()
    };
    let clock = |ms: i64| time(ms / 1000).trim_end_matches(" UTC").to_owned();
    let height = move || format!("height:{}px", number(lanes.with(Vec::len)) * row);
    let bars = move || picture.with(|p| p.bars.clone());
    let named = move || {
        let mut bars = bars();
        bars.retain(|bar| matches!(bar.label, Label::Before(_) | Label::After(_)));
        bars
    };
    let inside = move || {
        let mut bars = bars();
        bars.retain(|bar| matches!(bar.label, Label::Inside));
        bars
    };
    let amounts = move || {
        let mut links = picture.with(|p| p.links.clone());
        links.retain(|link| link.amount.is_some());
        links
    };
    // A bar keeps its button, and the keyboard focus on it, while others change.
    let key = |bar: &Bar| (bar.sequence, bar.lane.clone(), bar.to_ms, bar.track);
    view! {
        <div class="timeline">
            <div class="timeline-lanes" style=height>
                <For each=move ||lanes.get() key=Clone::clone children=move |lane| {
                    let id=StoredValue::new(lane.clone());
                    let kind=components.with_untracked(|c|c.iter().find(|c|c.0==lane).map(|c|appearance(c.1)));
                    let name=if lane==WHOLE_CELL{"Whole cell".to_owned()}else{lane.clone()};
                    view!{<div class=format!("timeline-lane type-{}",kind.map_or("",|kind|kind.0)) style=move ||id.with_value(|id|format!("top:{}px;height:{row}px",top(id)))>
                        <button disabled=kind.is_none() title=name.clone() aria-pressed=move ||selected.with(|s|id.with_value(|id|s==id&&!id.is_empty())).to_string()
                            on:click=move |_|selected.update(|s|{let id=id.get_value();*s=if *s==id{String::new()}else{id};})>
                            <svg viewBox="0 0 24 24" aria-hidden="true"><path d=kind.map(|kind|kind.2) /></svg><span>{name.clone()}</span>
                        </button>
                    </div>}
                } />
                <div class="timeline-track">
                    <div class="timeline-past"><div class="timeline-slide" style=move ||axis.slide.get()>
                        <For each=marks key=|mark|*mark children=move |mark|view!{<i class="timeline-mark" style=move ||format!("left:{:.4}%",axis.at(mark))></i>} />
                        <For each=move ||picture.with(|p|p.links.clone()) key=|link|link.change.id children=move |link|view!{<LinkMark link row top axis />} />
                        <For each=bars key=key children=move |bar| {
                            let sequence=bar.sequence;
                            let place={let bar=bar.clone();move ||{
                                let tracks=picture.with(|p|p.tracks.get(&bar.lane).copied().unwrap_or(1));
                                let height=(row-12.0)/number(tracks);
                                let track=number(bar.track);
                                // A running bar goes on past the present, and the edge there cuts it off.
                                let length=bar.to_ms.map_or(part(WINDOW_MS*100),|to|part(to-bar.from_ms));
                                format!("left:{:.4}%;width:{length:.4}%;top:{}px;height:{}px",axis.at(bar.from_ms),top(&bar.lane)+6.0+track*height,height-if tracks>1{1.0}else{0.0})
                            }};
                            view!{<button class="timeline-bar" class:running=bar.to_ms.is_none() class:failed=bar.failed.is_some() class:opened=move ||opened.get()==Some(sequence)
                                style=place aria-label=bar.spoken() title=format!("{} · {}",bar.title,bar.agent) on:click=move |_|opened.update(|o|*o=(*o!=Some(sequence)).then_some(sequence))></button>}
                        } />
                    </div></div>
                    <div class="timeline-names"><div class="timeline-slide" style=move ||axis.slide.get()>
                        <For each=named key=|bar|(bar.sequence,bar.lane.clone(),bar.to_ms) children=move |bar| {
                            let title=bar.title.clone();let how=bar.failed.clone();
                            let label=Memo::new({let (sequence,lane)=(bar.sequence,bar.lane.clone());move |_|picture.with(|p|p.bars.iter().find(|b|b.sequence==sequence&&b.lane==lane).map_or(Label::None,|b|b.label))});
                            view!{<span class="timeline-name" class:failed=bar.failed.is_some() style=move ||{
                                let y=top(&bar.lane);
                                match label.get(){
                                    Label::Before(room)=>format!("right:{:.4}%;max-width:{:.4}%;top:{y}px;height:{row}px",100.0-axis.at(bar.from_ms),part(room)),
                                    Label::After(room)=>format!("left:{:.4}%;max-width:{:.4}%;top:{y}px;height:{row}px",axis.at(bar.to_ms.unwrap_or(bar.from_ms)),part(room)),
                                    _=>"display:none".into(),
                                }
                            }>{how.map(|how|format!("{how} · "))}{title}</span>}
                        } />
                        <For each=amounts key=|link|link.change.id children=move |link| {
                            let kind=link.change.shape.kind();let text=link.amount.clone();
                            view!{<span class=format!("timeline-amount type-{kind}") style=move ||format!("left:{:.4}%;top:{}px",axis.at(link.at_ms),(top(&link.from)+top(&link.to)+row)/2.0)>{text}</span>}
                        } />
                    </div>
                        <For each=inside key=|bar|(bar.sequence,bar.lane.clone()) children=move |bar| {
                            let title=bar.title.clone();
                            view!{<span class="timeline-name inside" style=move ||format!("top:{}px;height:{row}px",top(&bar.lane))>{title}</span>}
                        } />
                    </div>
                    <i class="timeline-now"></i>
                </div>
            </div>
            {move ||lanes.with(Vec::is_empty).then(||view!{<p class="quiet-empty">{if scene.focus.with(Option::is_some){"No activity here"}else{"Nothing happened in these 40 seconds. Drag Replay to look further back."}}</p>})}
            <div class="timeline-axis"><div class="timeline-names"><div class="timeline-slide" style=move ||axis.slide.get()>
                <For each=marks key=|mark|*mark children=move |mark|view!{<span class="timeline-time" style=move ||format!("left:{:.4}%",axis.at(mark))>{clock(mark)}</span>} />
            </div></div>{move ||watch.feed.with(crate::live::Feed::truncated).then(||view!{<small>"Older actions are in the list"</small>})}</div>
            {move ||details().map(|activity|view!{<div class="timeline-details"><div class="activity-row"><ActivityRow activity open_post opened=true /><button class="icon-button" aria-label="Close details" on:click=move |_|opened.set(None)>"×"</button></div></div>})}
        </div>
    }
}

/// A measured change: from the lane that lost to the lane that gained.
#[component]
fn LinkMark(
    link: Link,
    row: f64,
    top: impl Fn(&str) -> f64 + Copy + Send + Sync + 'static,
    axis: Axis,
) -> impl IntoView {
    let kind = link.change.shape.kind();
    let said = if link.from == link.to {
        format!("{}: {}", link.from, link.change.label)
    } else {
        format!("{} from {} to {}", link.change.label, link.from, link.to)
    };
    let title = said.clone();
    let (from, to) = (link.from.clone(), link.to.clone());
    let ends = Memo::new(move |_| (top(&from) + row / 2.0, top(&to) + row / 2.0));
    let id = link.change.id;
    view! {
        <svg class=format!("timeline-link type-{kind}") role="img" aria-label=said width="16"
            height=move ||{let (a,b)=ends.get();(a-b).abs()+16.0}
            style=move ||{let (a,b)=ends.get();format!("left:{:.4}%;top:{}px",axis.at(link.at_ms),a.min(b)-8.0)}>
            <title>{title}</title>
            {move ||{
                let (a,b)=ends.get();
                let (y,end)=if a<=b{(8.0,b-a+8.0)}else{(a-b+8.0,8.0)};
                if kind=="bitcoin"{return view!{<rect class="timeline-block" x="3" y="3" width="10" height="10" />}.into_any();}
                // The head stops at the middle of the lane that gained.
                let back=if a<=b{-7.0}else{7.0};
                let head=format!("M 3 {} L 13 {} L 8 {end} Z",end+back,end+back);
                let line=if kind=="lightning"{
                    let steps=(0..=16).map(|step|(8.0,y+(end+back-y)*f64::from(step)/16.0)).collect::<Vec<_>>();
                    crate::live::bolt(&steps,id)
                }else{format!("M 8 {y} L 8 {}",end+back)};
                view!{<path class="timeline-line" d=line /><path class="timeline-head" d=head />}.into_any()
            }}
        </svg>
    }
}
