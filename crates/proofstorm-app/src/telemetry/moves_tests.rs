use super::*;
use proofstorm_view::{BalanceAmount, HoldingsObservation, LightningObservation, MintHolding};

const CELL: &str = "workspace:cell";

fn reading(component: &str, at_s: i64) -> Reading {
    Reading {
        started_ms: at_s * 1000 - 40,
        finished_ms: at_s * 1000,
        balance: ComponentBalance {
            rollout_digest: Some("v1".into()),
            component: component.into(),
            observed_at_unix: at_s,
            ..ComponentBalance::default()
        },
    }
}

/// `node`'s end of the channel to `peer`, in sats.
fn node(node: &str, peer: &str, at_s: i64, local: u64, remote: u64) -> Reading {
    let mut reading = reading(node, at_s);
    reading.balance.lightning = Some(LightningObservation {
        observed_at_unix: at_s,
        error: None,
        node_pubkey: Some(format!("key-{node}")),
        channels: vec![ObservedChannel {
            channel_id: Some("channel".into()),
            peer_pubkey: format!("key-{peer}"),
            active: true,
            capacity_msat: 10_000_000_000,
            local_msat: local * 1000,
            remote_msat: remote * 1000,
            ..ObservedChannel::default()
        }],
    });
    reading
}

fn channel(reading: &mut Reading) -> &mut ObservedChannel {
    &mut reading.balance.lightning.as_mut().unwrap().channels[0]
}

fn failed(mut reading: Reading) -> Reading {
    let lightning = reading.balance.lightning.as_mut().unwrap();
    lightning.error = Some("Channel observation unavailable".into());
    lightning.channels.clear();
    reading
}

fn wallet(at_s: i64, amounts: &[(&str, u64)]) -> Reading {
    let mut reading = reading("wallet", at_s);
    reading.balance.holdings = Some(HoldingsObservation {
        observed_at_unix: at_s,
        error: None,
        mints: vec![MintHolding {
            id: "digest".into(),
            mint: Some("mint".into()),
            amounts: amounts
                .iter()
                .map(|(label, sat)| BalanceAmount {
                    label: (*label).into(),
                    sat: *sat,
                })
                .collect(),
        }],
    });
    reading
}

fn chain(at_s: i64, height: Option<u64>) -> Reading {
    let mut reading = reading("btc", at_s);
    reading.balance.block_height = height;
    reading
}

struct Watch(Moves);
impl Watch {
    fn new() -> Self {
        Self(Moves::new(0))
    }
    /// What one round of readings adds.
    fn see(&mut self, readings: &[Reading]) -> Vec<Move> {
        let last = self.0.next_id;
        let present = ["btc", "lnd", "lnd20", "wallet"].map(str::to_owned).into();
        self.0.observe(CELL, &present, readings);
        self.0
            .since(CELL, 0)
            .into_iter()
            .filter(|change| change.id > last)
            .collect()
    }
}

fn paid(from: &str, to: &str, sat: u64) -> MoveKind {
    MoveKind::Channel {
        channel: "channel".into(),
        from: from.into(),
        to: to.into(),
        msat: sat * 1000,
    }
}

fn kinds(moves: Vec<Move>) -> Vec<MoveKind> {
    moves.into_iter().map(|change| change.kind).collect()
}

/// Balances as LND 0.22 and 0.20 reported them around a 50,000 sat payment.
#[test]
fn a_payment_read_in_flight_shows_once_it_settles() {
    let mut watch = Watch::new();
    assert!(
        watch
            .see(&[
                node("lnd", "lnd20", 10, 5_996_530, 4_000_000),
                node("lnd20", "lnd", 10, 4_000_000, 5_996_530),
            ])
            .is_empty()
    );
    // LND has already lowered the payer's side, and holds back a larger fee.
    let mut sender = node("lnd", "lnd20", 15, 5_946_100, 4_000_000);
    let mut receiver = node("lnd20", "lnd", 15, 4_000_000, 5_946_100);
    channel(&mut sender).pending = true;
    channel(&mut receiver).pending = true;
    assert!(watch.see(&[sender, receiver]).is_empty());
    let moves = watch.see(&[
        node("lnd", "lnd20", 20, 5_946_530, 4_050_000),
        node("lnd20", "lnd", 20, 4_050_000, 5_946_530),
    ]);
    // One move, although both ends saw it, since the last settled reading.
    assert_eq!(moves.len(), 1);
    assert_eq!((moves[0].from_ms, moves[0].at_ms), (10_000, 20_000));
    assert_eq!(moves[0].kind, paid("lnd", "lnd20", 50_000));
    let back = watch.see(&[node("lnd", "lnd20", 25, 5_956_530, 4_040_000)]);
    assert_eq!(kinds(back), [paid("lnd20", "lnd", 10_000)]);
}

#[test]
fn a_changed_fee_and_payments_that_cancel_out_are_not_moves() {
    let mut watch = Watch::new();
    watch.see(&[node("lnd", "lnd20", 10, 5_996_530, 4_000_000)]);
    assert!(
        watch
            .see(&[node("lnd", "lnd20", 15, 5_996_100, 4_000_000)])
            .is_empty()
    );
    assert!(
        watch
            .see(&[node("lnd", "lnd20", 20, 5_996_100, 4_000_000)])
            .is_empty()
    );
}

#[test]
fn several_payments_between_two_readings_are_one_net_move() {
    let mut watch = Watch::new();
    let peer = || node("lnd20", "lnd", 10, 4_000_000, 5_000_000);
    watch.see(&[node("lnd", "lnd20", 10, 5_000_000, 4_000_000), peer()]);
    // 700 there, 200 back.
    let moves = watch.see(&[node("lnd", "lnd20", 15, 4_999_500, 4_000_500)]);
    assert_eq!(kinds(moves), [paid("lnd", "lnd20", 500)]);
}

#[test]
fn the_other_end_takes_over_when_the_reader_fails_and_starts_fresh() {
    let mut watch = Watch::new();
    watch.see(&[
        node("lnd", "lnd20", 10, 500, 400),
        node("lnd20", "lnd", 10, 400, 500),
    ]);
    // The payment happened, but only the new reader saw the result.
    assert!(
        watch
            .see(&[
                failed(node("lnd", "lnd20", 15, 0, 0)),
                node("lnd20", "lnd", 15, 450, 450),
            ])
            .is_empty()
    );
    // The first end is back; the second one stays the reader.
    let moves = watch.see(&[
        node("lnd", "lnd20", 20, 440, 460),
        node("lnd20", "lnd", 20, 460, 440),
    ]);
    assert_eq!(kinds(moves), [paid("lnd", "lnd20", 10)]);
}

/// LDK reports what it could send and receive, without payments in flight.
#[test]
fn capacities_wait_for_both_sides_and_give_way_to_balances() {
    let capacity = |at_s, local, remote| {
        let mut reading = node("lnd", "lnd20", at_s, local, remote);
        channel(&mut reading).capacity_only = true;
        reading
    };
    let mut watch = Watch::new();
    watch.see(&[capacity(10, 500, 400), reading("lnd20", 10)]);
    watch.see(&[failed(node("lnd20", "lnd", 11, 0, 0))]);
    assert!(watch.see(&[capacity(15, 450, 400)]).is_empty());
    // The peer has never been read, so its key belongs to nothing here yet.
    assert!(watch.see(&[capacity(20, 450, 450)]).is_empty());
    watch.see(&[node("lnd20", "lnd", 25, 450, 450)]);
    // The exact end reads the channel from here on.
    assert!(watch.see(&[capacity(30, 440, 460)]).is_empty());
    let moves = watch.see(&[node("lnd20", "lnd", 30, 460, 440)]);
    assert_eq!(kinds(moves), [paid("lnd", "lnd20", 10)]);

    let mut watch = Watch::new();
    let mut peer = node("lnd20", "lnd", 10, 400, 500);
    channel(&mut peer).capacity_only = true;
    watch.see(&[capacity(10, 500, 400), peer]);
    assert!(watch.see(&[capacity(15, 450, 400)]).is_empty());
    let moves = watch.see(&[capacity(20, 450, 450)]);
    assert_eq!((moves[0].from_ms, moves[0].at_ms), (10_000, 20_000));
    assert_eq!(kinds(moves), [paid("lnd", "lnd20", 50)]);
}

#[test]
fn opening_closing_and_replacing_never_look_like_payments() {
    let mut watch = Watch::new();
    let mut none = node("lnd", "lnd20", 10, 0, 0);
    none.balance.lightning.as_mut().unwrap().channels.clear();
    watch.see(&[none.clone()]);
    assert!(watch.see(&[node("lnd", "lnd20", 15, 500, 400)]).is_empty());
    none.finished_ms = 20_000;
    assert!(watch.see(&[none]).is_empty());
    // Open again with other balances, then the node itself is replaced.
    assert!(watch.see(&[node("lnd", "lnd20", 25, 300, 600)]).is_empty());
    let mut replaced = node("lnd", "lnd20", 30, 200, 700);
    replaced.balance.rollout_digest = Some("v2".into());
    assert!(watch.see(&[replaced]).is_empty());
}

#[test]
fn a_channel_to_a_node_outside_the_cell_is_not_drawn() {
    let mut watch = Watch::new();
    watch.see(&[node("lnd", "stranger", 10, 500, 400)]);
    assert!(
        watch
            .see(&[node("lnd", "stranger", 15, 400, 500)])
            .is_empty()
    );
}

#[test]
fn a_payment_to_one_of_two_nodes_with_the_same_key_is_not_drawn() {
    let mut watch = Watch::new();
    let mut twin = node("btc", "lnd", 10, 0, 0);
    let lightning = twin.balance.lightning.as_mut().unwrap();
    lightning.node_pubkey = Some("key-lnd20".into());
    lightning.channels.clear();
    let other = node("lnd20", "lnd", 10, 400, 500);
    watch.see(&[node("lnd", "lnd20", 10, 500, 400), other, twin]);
    assert!(watch.see(&[node("lnd", "lnd20", 15, 400, 500)]).is_empty());
}

#[test]
fn ecash_moves_only_when_it_enters_or_leaves_the_wallet() {
    let ecash = |sat, gained| MoveKind::Ecash {
        wallet: "wallet".into(),
        mint: "mint".into(),
        sat,
        gained,
    };
    let mut watch = Watch::new();
    let mut empty = wallet(10, &[]);
    empty.balance.holdings.as_mut().unwrap().mints.clear();
    assert!(watch.see(&[empty]).is_empty());
    let moves = watch.see(&[wallet(15, &[("Spendable", 1000)])]);
    assert_eq!(kinds(moves), [ecash(1000, true)]);
    // Set aside for a payment, sent to the mint, then spent with 2 returned.
    let steps: [&[(&str, u64)]; 2] = [
        &[("Spendable", 900), ("Reserved", 100)],
        &[("Spendable", 900), ("Reserved", 0), ("Pending", 100)],
    ];
    for amounts in steps {
        assert!(watch.see(&[wallet(20, amounts)]).is_empty());
    }
    let moves = watch.see(&[wallet(25, &[("Spendable", 902)])]);
    assert_eq!(kinds(moves), [ecash(98, false)]);
    // A token handed out as cash has left, claimed or not.
    let handed_out = [("Spendable", 802), ("Pending spent", 100)];
    let moves = watch.see(&[wallet(30, &handed_out)]);
    assert_eq!(kinds(moves), [ecash(100, false)]);
    // A failed reading says nothing, and the next one compares across it.
    let mut unreadable = wallet(35, &[]);
    unreadable.balance.holdings.as_mut().unwrap().error = Some("failed".into());
    assert!(watch.see(&[unreadable]).is_empty());
    let moves = watch.see(&[wallet(40, &[("Spendable", 812)])]);
    assert_eq!((moves[0].from_ms, moves[0].at_ms), (30_000, 40_000));
    assert_eq!(kinds(moves), [ecash(10, true)]);
}

#[test]
fn blocks_count_up_from_the_last_height_read() {
    let mut watch = Watch::new();
    assert!(watch.see(&[chain(10, Some(228))]).is_empty());
    assert!(watch.see(&[chain(15, None)]).is_empty());
    let moves = watch.see(&[chain(20, Some(230))]);
    assert_eq!(
        kinds(moves),
        [MoveKind::Block {
            component: "btc".into(),
            before: 228,
            height: 230
        }]
    );
    // Blocks taken back are not new ones.
    assert!(watch.see(&[chain(25, Some(229))]).is_empty());
}

#[test]
fn moves_are_kept_for_ten_minutes_and_forgotten_with_their_cell() {
    let mut watch = Watch::new();
    watch.see(&[chain(10, Some(1))]);
    watch.see(&[chain(20, Some(2))]);
    watch.see(&[chain(610, Some(3))]);
    assert_eq!(watch.0.since(CELL, 0).len(), 2);
    assert_eq!(watch.0.since(CELL, 610_000).len(), 1);
    watch.see(&[chain(621, Some(3))]);
    assert_eq!(watch.0.since(CELL, 0).len(), 1);
    watch.0.keep_cells(|cell| cell != CELL);
    assert!(watch.0.since(CELL, 0).is_empty());
    // The same name again is a new cell, with nothing to compare against.
    assert!(watch.see(&[chain(630, Some(9))]).is_empty());
}
