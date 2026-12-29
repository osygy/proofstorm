use super::*;
use proofstorm_core::{OperationKind, OperationPhase};
use proofstorm_view::{LiveView, Move, MoveKind};

fn action(sequence: u64, on: &[&str], from: i64, to: Option<i64>, code: i64) -> Activity {
    Activity {
        revision_digest: String::new(),
        id: sequence.to_string(),
        sequence,
        kind: OperationKind::ComponentExecLive,
        phase: OperationPhase::Running,
        accepted_at_unix: from,
        completed_at_unix: to,
        artifact_digest: None,
        native_exit_code: to.map(|_| code),
        native_timed_out: None,
        cleanup_verified: None,
        principal_id: "claude-3983866c4767b78b".into(),
        components: on.iter().map(|id| (*id).to_owned()).collect(),
        command: None,
    }
}
fn feed(activity: Vec<Activity>, moves: Vec<Move>) -> Feed {
    let mut feed = Feed::default();
    feed.open("cell");
    let view = LiveView {
        now_ms: 100_000,
        activity,
        truncated: false,
        moves,
    };
    feed.take("cell", view, 100_000, true);
    feed
}
fn minted(at_ms: i64, wallet: &str) -> Move {
    Move {
        id: at_ms,
        from_ms: at_ms - 1_000,
        at_ms,
        kind: MoveKind::Ecash {
            wallet: wallet.into(),
            mint: "mint".into(),
            sat: 5,
            gained: true,
        },
    }
}
fn names(ids: &[&str]) -> Vec<String> {
    ids.iter().map(|id| (*id).to_owned()).collect()
}
fn picture(feed: &Feed, at_ms: i64, all: bool) -> Picture {
    let order = names(&["btc", "lnd", "mint", "ann", "ben"]);
    Picture::new(feed, &order, at_ms, all, None)
}

#[test]
fn lanes_start_with_bitcoin_and_keep_wallets_with_their_mint() {
    let components = [
        ("ann", ComponentKind::Wallet),
        ("ben", ComponentKind::Wallet),
        ("db", ComponentKind::Database),
        ("new", ComponentKind::Wallet),
        ("mint-a", ComponentKind::Mint),
        ("mint-b", ComponentKind::Mint),
        ("lnd", ComponentKind::Lightning),
        ("btc", ComponentKind::Bitcoin),
    ]
    .map(|(id, kind)| (id.to_owned(), kind));
    let holds = |wallet: &str, mint: &str| Edge {
        id: format!("holding:{wallet}:{mint}"),
        from: wallet.into(),
        to: mint.into(),
        kind: EdgeKind::Holding { sat: 1 },
        stale: false,
        lane: 0,
    };
    // ann holds ecash from both mints, but has one lane.
    let edges = [
        holds("ben", "mint-a"),
        holds("ann", "mint-b"),
        holds("ann", "mint-a"),
    ];
    assert_eq!(
        order(&components, &edges),
        ["btc", "lnd", "mint-a", "ann", "ben", "mint-b", "new", "db"]
    );
}

#[test]
fn a_bar_runs_until_its_end_and_leaves_with_the_window() {
    let feed = feed(vec![action(1, &["lnd"], 50, Some(60), 1)], vec![]);
    let bar = |at| picture(&feed, at, true).bars.into_iter().next();
    assert_eq!(bar(49_000), None);
    let running = bar(55_000).unwrap();
    // Nothing yet says how it will end.
    assert_eq!((running.to_ms, &running.failed), (None, &None));
    assert_eq!(running.agent, "claude");
    let done = bar(60_000).unwrap();
    assert_eq!(done.to_ms, Some(60_000));
    assert_eq!(done.failed.as_deref(), Some("exit 1"));
    assert!(done.spoken().ends_with("by claude on lnd, exit 1"));
    assert!(bar(100_000).is_some() && bar(100_001).is_none());
}

#[test]
fn overlapping_actions_share_a_lane_in_tracks() {
    let feed = feed(
        vec![
            action(1, &["lnd"], 70, Some(80), 0),
            action(2, &["lnd"], 75, Some(78), 0),
            // Fits behind the second one again.
            action(3, &["lnd"], 79, Some(82), 0),
            action(4, &["ann"], 75, Some(78), 0),
        ],
        vec![],
    );
    let picture = picture(&feed, 90_000, true);
    let tracks = |lane: &str| {
        let bars = picture.bars.iter().filter(|bar| bar.lane == lane);
        bars.map(|bar| bar.track).collect::<Vec<_>>()
    };
    assert_eq!(tracks("lnd"), [0, 1, 1]);
    assert_eq!(tracks("ann"), [0]);
    assert_eq!(picture.tracks, BTreeMap::from([("lnd".into(), 2)]));
}

#[test]
fn names_only_go_where_there_is_room() {
    let feed = feed(
        vec![
            action(1, &["lnd"], 60, Some(61), 0),
            action(2, &["lnd"], 62, Some(64), 0),
            action(3, &["lnd"], 74, None, 0),
        ],
        vec![],
    );
    let labels = |at| {
        let bars = picture(&feed, at, true).bars;
        bars.into_iter().map(|bar| bar.label).collect::<Vec<_>>()
    };
    let short = Label::None;
    assert_eq!(
        labels(76_000),
        [short, Label::After(5_000), Label::Before(5_000)]
    );
    assert_eq!(labels(84_000)[2], Label::Inside);
    assert_eq!(labels(70_000), [short, Label::After(8_500)]);
}

#[test]
fn a_big_cell_shows_only_the_lanes_with_something_in_them() {
    let feed = feed(
        vec![
            action(1, &["lnd"], 70, Some(71), 0),
            action(2, &[], 72, Some(73), 0),
        ],
        vec![minted(75_000, "ann")],
    );
    let big = picture(&feed, 80_000, false);
    assert_eq!(big.lanes, ["lnd", "mint", "ann", WHOLE_CELL]);
    assert_eq!(big.links[0].amount, None);
    let fresh = picture(&feed, 77_000, false);
    assert_eq!(fresh.links[0].amount.as_deref(), Some("5 sat"));
    assert_eq!(picture(&feed, 80_000, true).lanes.len(), 6);
    // Nothing is left of it later on.
    assert!(picture(&feed, 116_000, false).lanes.is_empty());
    assert!(picture(&feed, 74_000, true).links.is_empty());
}

#[test]
fn selecting_a_card_leaves_its_lanes_and_the_links_between_them() {
    let feed = feed(
        vec![
            action(1, &["ben"], 70, Some(71), 0),
            action(2, &["lnd"], 70, Some(71), 0),
        ],
        vec![minted(75_000, "ann"), minted(76_000, "ben")],
    );
    let order = names(&["btc", "lnd", "mint", "ann", "ben"]);
    let near = |id: &str| matches!(id, "mint" | "ben");
    let picture = Picture::new(&feed, &order, 80_000, false, Some(&near));
    assert_eq!(picture.lanes, ["mint", "ben"]);
    assert_eq!(picture.bars.len(), 1);
    assert_eq!(picture.links.len(), 1);
    assert_eq!(
        (&*picture.links[0].from, &*picture.links[0].to),
        ("mint", "ben")
    );
}

#[test]
fn an_amount_makes_way_for_a_newer_one_that_would_cover_it() {
    let feed = feed(
        vec![],
        vec![
            minted(70_000, "ann"),
            minted(74_000, "ann"),
            minted(75_000, "ben"),
            minted(75_500, "ann"),
        ],
    );
    let links = picture(&feed, 80_000, true).links;
    let shown = links.iter().map(|link| link.amount.is_some());
    // Between mint and ben is right below between mint and ann.
    assert_eq!(shown.collect::<Vec<_>>(), [true, false, false, true]);
}
