use super::*;
use proofstorm_core::OperationKind;

fn action(
    sequence: u64,
    agent: &str,
    on: &str,
    accepted: i64,
    done: Option<(i64, i64)>,
) -> Activity {
    Activity {
        revision_digest: String::new(),
        id: sequence.to_string(),
        sequence,
        kind: OperationKind::ComponentExecLive,
        phase: if done.is_some() {
            OperationPhase::Succeeded
        } else {
            OperationPhase::Running
        },
        accepted_at_unix: accepted,
        completed_at_unix: done.map(|(at, _)| at),
        artifact_digest: None,
        native_exit_code: done.map(|(_, code)| code),
        native_timed_out: None,
        cleanup_verified: None,
        principal_id: agent.into(),
        components: vec![on.into()],
        command: None,
    }
}
fn block(id: i64) -> Move {
    let kind = MoveKind::Block {
        component: "btc".into(),
        before: 1,
        height: 2,
    };
    Move {
        id,
        from_ms: 0,
        at_ms: 5_000,
        kind,
    }
}
/// A server whose clock is 3 s ahead of the browser's.
fn view(now_ms: i64, activity: Vec<Activity>, moves: Vec<Move>) -> LiveView {
    LiveView {
        now_ms: now_ms + 3_000,
        activity,
        truncated: false,
        moves,
    }
}
fn tags(feed: &Feed, now_ms: i64) -> Vec<(String, String, String)> {
    feed.on_cards(now_ms)
        .into_iter()
        .map(|(id, card)| (id, card.tag().0, card.tag().1))
        .collect()
}
fn tag(on: &str, start: &str, end: &str) -> (String, String, String) {
    (on.into(), start.into(), end.into())
}

#[test]
fn opening_a_cell_replays_nothing_and_later_moves_show_once() {
    let mut feed = Feed::default();
    assert_eq!(feed.open("a"), (true, 0));
    assert!(
        feed.take("a", view(100_000, vec![], vec![block(7)]), 100_000, true)
            .is_empty()
    );
    assert_eq!(feed.open("a"), (false, 101));
    let new = feed.take(
        "a",
        view(101_000, vec![], vec![block(7), block(8)]),
        101_000,
        true,
    );
    assert_eq!(new, [block(8)]);
    assert!(
        feed.take("a", view(102_000, vec![], vec![block(8)]), 102_000, true)
            .is_empty()
    );
    // An answer about the cell that was open before is dropped.
    assert_eq!(feed.open("b"), (true, 0));
    assert!(
        feed.take("a", view(103_000, vec![], vec![block(9)]), 103_000, true)
            .is_empty()
    );
    // A cell without any moves still reports its first one.
    assert!(
        feed.take("b", view(103_000, vec![], vec![]), 103_000, true)
            .is_empty()
    );
    let new = feed.take("b", view(104_000, vec![], vec![block(10)]), 104_000, true);
    assert_eq!(new, [block(10)]);
}

#[test]
fn a_running_action_counts_up_on_the_servers_clock() {
    let mut feed = Feed::default();
    feed.open("a");
    let running = action(
        1,
        "claude-3983866c4767b78b0e97133f47c37ede",
        "lnd",
        100,
        None,
    );
    feed.take("a", view(100_000, vec![running], vec![]), 100_000, true);
    assert_eq!(tags(&feed, 102_000), [tag("lnd", "claude", "5s")]);
    assert_eq!(tags(&feed, 170_000), [tag("lnd", "claude", "1m 13s")]);
}

#[test]
fn a_quick_action_shows_briefly_but_an_old_one_does_not() {
    let mut feed = Feed::default();
    feed.open("a");
    let old = action(1, "ann", "cln", 90, Some((91, 0)));
    feed.take("a", view(100_000, vec![old], vec![]), 100_000, true);
    assert!(tags(&feed, 100_000).is_empty());
    let quick = action(2, "ann", "lnd", 104, Some((104, 0)));
    feed.take("a", view(101_000, vec![quick], vec![]), 101_000, true);
    assert_eq!(tags(&feed, 102_000), [tag("lnd", "ann", "0s")]);
    assert!(tags(&feed, 101_000 + SHORTEST_MS).is_empty());
}

#[test]
fn a_failure_stays_until_something_newer_happens_on_that_component() {
    let mut feed = Feed::default();
    feed.open("a");
    let failed = action(1, "ann", "lnd", 90, Some((91, 2)));
    let elsewhere = action(2, "ann", "cln", 92, Some((93, 0)));
    feed.take(
        "a",
        view(100_000, vec![failed, elsewhere], vec![]),
        100_000,
        true,
    );
    assert_eq!(tags(&feed, 100_000), [tag("lnd", "exit 2", "ann")]);
    let retry = action(3, "ann", "lnd", 103, None);
    feed.take("a", view(101_000, vec![retry], vec![]), 101_000, true);
    assert_eq!(tags(&feed, 101_000), [tag("lnd", "ann", "1s")]);
    let retried = action(3, "ann", "lnd", 103, Some((105, 0)));
    feed.take("a", view(103_000, vec![retried], vec![]), 103_000, true);
    assert!(tags(&feed, 103_000).is_empty());
    // Ten minutes later nothing of this is kept.
    feed.take("a", view(900_000, vec![], vec![]), 900_000, true);
    assert!(feed.actions.is_empty());
}

#[test]
fn several_actions_on_one_component_share_a_tag() {
    let mut feed = Feed::default();
    feed.open("a");
    let actions = vec![
        action(1, "ann", "lnd", 90, None),
        action(2, "ben", "lnd", 95, None),
        // Over already, while the other two still run.
        action(3, "cat", "lnd", 96, Some((97, 1))),
    ];
    feed.take("a", view(100_000, actions, vec![]), 100_000, true);
    assert_eq!(tags(&feed, 100_000), [tag("lnd", "ben +1", "8s")]);
}

#[test]
fn agents_that_share_a_name_get_a_little_of_their_id_back() {
    let (one, two) = ("claude-3983866c4767b78b", "claude-5641aa0c4767b78b");
    let alone = [one, "codex", "seat-two"].into();
    assert_eq!(agent_name(one, &alone), "claude");
    assert_eq!(agent_name("seat-two", &alone), "seat-two");
    let both = [one, two].into();
    assert_eq!(agent_name(one, &both), "claude 3983");
    assert_eq!(agent_name(two, &both), "claude 5641");
    assert_eq!(agent_name(one, &[one, "claude"].into()), "claude 3983");
}

fn ecash(id: i64, gained: bool, apart_ms: i64) -> Change {
    Change::new(Move {
        id,
        from_ms: 1_000,
        at_ms: 1_000 + apart_ms,
        kind: MoveKind::Ecash {
            wallet: "ann".into(),
            mint: format!("mint-{id}"),
            sat: 5_000,
            gained,
        },
    })
}

#[test]
fn an_effect_runs_toward_the_side_that_gained() {
    let payment = Change::new(Move {
        id: 1,
        from_ms: 0,
        at_ms: 5_000,
        kind: MoveKind::Channel {
            channel: "point:0".into(),
            from: "lnd".into(),
            to: "cln".into(),
            msat: 70_000_500,
        },
    });
    let Shape::Bolt(line) = &payment.shape else {
        panic!("{payment:?}")
    };
    assert_eq!(
        (line.edge.as_str(), line.from.as_str()),
        ("channel:point:0", "lnd")
    );
    assert_eq!(payment.label, "70,000.5 sat");
    assert_eq!(payment.changes[0], ("lnd".into(), "−70,000.5 sat".into()));
    assert_eq!(payment.changes[1], ("cln".into(), "+70,000.5 sat".into()));

    let minted = ecash(2, true, 5_000);
    let Shape::Ecash(line) = &minted.shape else {
        panic!("{minted:?}")
    };
    assert_eq!((line.from.as_str(), line.to.as_str()), ("mint-2", "ann"));
    // The mint's card counts what wallets hold, so it rises too.
    assert!(
        minted
            .changes
            .iter()
            .all(|(_, change)| change == "+5,000 sat")
    );
    let spent = ecash(3, false, 40_000);
    assert_eq!(spent.label, "5,000 sat net over 40s");
    assert_eq!(spent.changes[1], ("mint-3".into(), "−5,000 sat".into()));
    let found = Change::new(block(4));
    assert_eq!(found.changes, [("btc".into(), "+1 block".into())]);
}

#[test]
fn at_most_six_effects_show_and_a_newer_one_takes_over_its_line() {
    let mut shown = Vec::new();
    admit(&mut shown, (1..=9).map(|id| ecash(id, true, 0)));
    let ids = |shown: &[Change]| shown.iter().map(|e| e.id).collect::<Vec<_>>();
    assert_eq!(ids(&shown), [1, 2, 3, 4, 5, 6]);
    let mut again = ecash(2, false, 0);
    again.id = 20;
    admit(&mut shown, [again]);
    assert_eq!(ids(&shown), [1, 3, 4, 5, 6, 20]);
}

#[test]
fn a_bolt_keeps_its_ends_and_its_shape() {
    let line = (0..=16)
        .map(|step| (f64::from(step) * 10.0, 0.0))
        .collect::<Vec<_>>();
    let strike = bolt(&line, 42);
    assert!(strike.starts_with("M0.0 0.0 L") && strike.ends_with("L160.0 0.0"));
    assert_eq!(strike.matches('L').count(), 5);
    let short = (0..=16)
        .map(|step| (f64::from(step) * 4.0, 0.0))
        .collect::<Vec<_>>();
    assert_eq!(bolt(&short, 42).matches('L').count(), 3);
    assert_eq!(strike, bolt(&line, 42));
    assert_ne!(strike, bolt(&line, 43));
    // No line at all, and one with no length.
    assert_eq!(bolt(&[], 1), "");
    assert!(!bolt(&[(1.0, 1.0); 17], 1).contains("NaN"));
}

#[test]
fn amounts_on_one_card_take_a_row_each() {
    // carol passes a payment on from ann to ben.
    let hop = |id, from: &str, to: &str| {
        Change::new(Move {
            id,
            from_ms: 0,
            at_ms: 1,
            kind: MoveKind::Channel {
                channel: format!("{id}:0"),
                from: from.into(),
                to: to.into(),
                msat: 1_000,
            },
        })
    };
    let shown = [hop(1, "ann", "carol"), hop(2, "carol", "ben")];
    assert_eq!(earlier(&shown, 1, "carol"), 0);
    assert_eq!(earlier(&shown, 2, "carol"), 1);
    assert_eq!(earlier(&shown, 2, "ben"), 0);
}

#[test]
fn what_is_on_screen_is_kept_for_as_long_as_it_shows() {
    let mut feed = Feed::default();
    feed.open("a");
    let old = action(1, "ann", "lnd", 100, Some((101, 0)));
    feed.take("a", view(100_000, vec![old], vec![block(7)]), 100_000, true);
    let later = 101_000 + LIVE_SECONDS * 1000;
    feed.take("a", view(later, vec![], vec![]), later, false);
    assert_eq!((feed.moves().len(), feed.activity().count()), (1, 1));
    feed.take("a", view(later, vec![], vec![]), later, true);
    assert_eq!((feed.moves().len(), feed.activity().count()), (0, 0));
}

#[test]
fn an_earlier_moment_shows_the_actions_of_that_moment() {
    let mut feed = Feed::default();
    feed.open("a");
    let done = vec![
        action(1, "ann", "lnd", 100, Some((110, 1))),
        action(2, "ben", "lnd", 120, Some((120, 0))),
    ];
    feed.take("a", view(200_000, done, vec![]), 200_000, true);
    let at = |ms| {
        feed.on_cards_at(ms)
            .into_values()
            .map(|card| card.tag())
            .collect::<Vec<_>>()
    };
    let tag = |start: &str, end: &str| vec![(start.to_owned(), end.to_owned())];
    assert!(at(99_000).is_empty());
    assert_eq!(at(104_500), tag("ann", "4s"));
    assert_eq!(at(110_000), tag("exit 1", "ann"));
    assert_eq!(at(121_000), tag("ben", "0s"));
    assert!(at(122_000).is_empty());
}
