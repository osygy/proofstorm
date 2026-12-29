//! Which components to read again right after an action, so a change shows
//! without waiting for the next sweep.
use super::{Reading, balances, balances::readable, cell_pods, incarnation};
use crate::cell::Cells;
use k8s_openapi::api::core::v1::Pod;
use kube::Api;
use proofstorm_core::{CellSpec, ComponentKind};
use proofstorm_kube::{COMPONENT_LABEL, INSTANCE_LABEL, instance_namespace};
use proofstorm_view::{Activity, ComponentBalance, LIVE_ACTIONS};
use std::collections::{BTreeMap, BTreeSet};

/// The most components one quick read touches.
const MOST: usize = 12;
/// How many links away from a component that changed it looks.
const HOPS: usize = 2;

/// Finds actions that finished since the last look, in seconds as the
/// journal records them.
pub(super) struct Finished {
    since: i64,
    seen: BTreeMap<String, i64>,
}

impl Finished {
    pub(super) fn new(now: i64) -> Self {
        Self {
            since: now,
            seen: BTreeMap::new(),
        }
    }

    /// The components of newly finished actions, by cell.
    pub(super) fn take(
        &mut self,
        cells: &Cells,
        instances: &[String],
        now: i64,
    ) -> BTreeMap<String, BTreeSet<String>> {
        let mut touched = BTreeMap::<_, BTreeSet<_>>::new();
        for instance in instances {
            // Unreadable history costs only the quick read; sweeps continue.
            let Ok((operations, _)) = cells.store.activity_since(
                &cells.workspace,
                &cells.principal,
                instance,
                self.since,
                LIVE_ACTIONS,
            ) else {
                continue;
            };
            for operation in operations {
                let Some(completed) = operation.completed_at_unix else {
                    continue;
                };
                if self.seen.insert(operation.id.clone(), completed).is_none() {
                    touched
                        .entry(instance.clone())
                        .or_default()
                        .extend(Activity::from(operation).components);
                }
            }
        }
        // Look back a second: an action may still be recorded in this one.
        self.since = now - 1;
        self.seen.retain(|_, completed| *completed >= self.since);
        touched
    }
}

/// What a quick read of one cell found.
pub(super) struct Read {
    pub incarnation: String,
    pub readings: Vec<Reading>,
    /// Something reads differently than before.
    pub changed: bool,
}

impl Cells {
    /// Read the components `touched` by finished actions again and, if one
    /// changed, its neighbours. `known` holds the readings so far.
    pub(super) async fn quick_read(
        &self,
        id: &str,
        known: &[ComponentBalance],
        touched: &BTreeSet<String>,
    ) -> Option<Read> {
        let instance = self
            .store
            .instance(&self.workspace, &self.principal, id)
            .ok()?;
        let revision = self.readable_revision(&instance)?;
        let first = readable_among(&revision.cell, touched);
        if first.is_empty() {
            return None;
        }
        let namespace = instance_namespace(&instance.instance_key);
        let pods = Api::<Pod>::namespaced(self.runtime.client.clone(), &namespace);
        let bitcoin = ids_of(&revision.cell, ComponentKind::Bitcoin);
        let read = async |ids: &BTreeSet<String>| {
            // Not every pod: a cell can have thousands. Bitcoin nodes tell
            // their peers apart by the pods' addresses.
            let mut listed = bitcoin.clone();
            listed.extend(ids.iter().map(String::as_str));
            let listed = listed.into_iter().collect::<Vec<_>>().join(",");
            let cell = &instance.instance_key;
            let params = cell_pods(cell).labels(&format!(
                "{INSTANCE_LABEL}={cell},{COMPONENT_LABEL} in ({listed})"
            ));
            let limit = crate::runtime::GROWING_LIST_TIMEOUT;
            let inventory = tokio::time::timeout(limit, pods.list(&params)).await;
            let inventory = inventory.ok()?.ok()?;
            Some(balances::sample(&revision, &pods, &inventory.items, Some(ids)).await)
        };
        let mut readings = read(&first).await?;
        let moved = moved(known, &readings);
        let near = nearby(&revision.cell, known, &moved, &first);
        if !near.is_empty() {
            readings.extend(read(&near).await.unwrap_or_default());
        }
        Some(Read {
            incarnation: incarnation(&instance.workspace_id, &instance.instance_key),
            readings,
            changed: !moved.is_empty(),
        })
    }
}

/// The touched components that can be read.
fn readable_among(cell: &CellSpec, touched: &BTreeSet<String>) -> BTreeSet<String> {
    cell.components
        .iter()
        .filter(|component| touched.contains(&component.id) && readable(component))
        .take(MOST)
        .map(|component| component.id.clone())
        .collect()
}

/// The components that read differently now. Many actions only look something
/// up, and then nothing near them moved either.
fn moved(known: &[ComponentBalance], readings: &[Reading]) -> BTreeSet<String> {
    // When it was read is not a difference.
    let undated = |balance: &ComponentBalance| {
        let mut balance = balance.clone();
        balance.set_observed_at(0);
        balance
    };
    readings
        .iter()
        .map(|reading| &reading.balance)
        .filter(|now| {
            let before = known.iter().find(|b| b.component == now.component);
            before.map(undated) != Some(undated(now))
        })
        .map(|now| now.component.clone())
        .collect()
}

/// The readable components up to two links away from the ones that `moved`,
/// without those `read` already. If they are too many, the nearest. Links to
/// Bitcoin don't count: they would reach the whole cell.
fn nearby(
    cell: &CellSpec,
    known: &[ComponentBalance],
    moved: &BTreeSet<String>,
    read: &BTreeSet<String>,
) -> BTreeSet<String> {
    let links = links(cell, known);
    let mut found = moved.iter().map(String::as_str).collect::<Vec<_>>();
    let mut edge = 0..found.len();
    for _ in 0..HOPS {
        for at in edge.clone() {
            for (from, to) in &links {
                let next = if *from == found[at] {
                    *to
                } else if *to == found[at] {
                    *from
                } else {
                    continue;
                };
                if !found.contains(&next) {
                    found.push(next);
                }
            }
        }
        edge = edge.end..found.len();
    }
    let readable = |id: &str| cell.components.iter().any(|c| c.id == id && readable(c));
    found
        .into_iter()
        .filter(|id| !read.contains(*id) && readable(id))
        .take(MOST - read.len())
        .map(str::to_owned)
        .collect()
}

fn ids_of(cell: &CellSpec, kind: ComponentKind) -> BTreeSet<&str> {
    let components = cell.components.iter().filter(|c| c.kind == kind);
    components.map(|c| c.id.as_str()).collect()
}

/// Declared links, plus the channels and holdings measured so far.
fn links<'a>(cell: &'a CellSpec, balances: &'a [ComponentBalance]) -> Vec<(&'a str, &'a str)> {
    let bitcoin = ids_of(cell, ComponentKind::Bitcoin);
    let nodes = balances
        .iter()
        .filter_map(|balance| {
            let key = balance.lightning.as_ref()?.node_pubkey.as_deref()?;
            Some((key, balance.component.as_str()))
        })
        .collect::<BTreeMap<_, _>>();
    let mut links = cell
        .links
        .iter()
        .map(|link| (link.from.as_str(), link.to.as_str()))
        .filter(|(from, to)| !bitcoin.contains(from) && !bitcoin.contains(to))
        .collect::<Vec<_>>();
    for balance in balances {
        let here = balance.component.as_str();
        for channel in balance.lightning.iter().flat_map(|l| &l.channels) {
            links.extend(
                nodes
                    .get(channel.peer_pubkey.as_str())
                    .map(|peer| (here, *peer)),
            );
        }
        for holding in balance.holdings.iter().flat_map(|h| &h.mints) {
            links.extend(holding.mint.as_deref().map(|mint| (here, mint)));
        }
    }
    links
}

#[cfg(test)]
mod tests {
    use super::*;
    use proofstorm_view::{
        HoldingsObservation, LightningObservation, MintHolding, ObservedChannel,
    };

    /// `chain` with two Lightning nodes, a mint on each, and `wallets` wallets.
    fn cell(wallets: usize) -> CellSpec {
        let mut cell: CellSpec =
            serde_json::from_str(include_str!("../../../../examples/developer-cell.json")).unwrap();
        let template = cell.components[0].clone();
        let mut components = vec![template.clone()];
        for (id, kind, implementation) in [
            ("lnd", ComponentKind::Lightning, "lnd"),
            ("cln", ComponentKind::Lightning, "cln"),
            ("mint-a", ComponentKind::Mint, "nutshell"),
            ("mint-b", ComponentKind::Mint, "nutshell"),
        ]
        .into_iter()
        .map(|(id, kind, implementation)| (id.to_owned(), kind, implementation))
        .chain((0..wallets).map(|n| {
            (
                format!("wallet-{n:02}"),
                ComponentKind::Wallet,
                "cocod-wallet",
            )
        })) {
            let mut component = template.clone();
            component.id = id;
            component.kind = kind;
            component.implementation = implementation.into();
            components.push(component);
        }
        cell.components = components;
        let link = cell.links[0].clone();
        cell.links = [
            ("lnd", "chain"),
            ("cln", "chain"),
            ("mint-a", "lnd"),
            ("mint-b", "cln"),
        ]
        .map(|(from, to)| proofstorm_core::LinkSpec {
            from: from.into(),
            to: to.into(),
            ..link.clone()
        })
        .into();
        cell
    }
    fn balance(component: &str) -> ComponentBalance {
        ComponentBalance {
            component: component.into(),
            ..ComponentBalance::default()
        }
    }
    fn holds(wallet: &str, mint: &str) -> ComponentBalance {
        ComponentBalance {
            holdings: Some(HoldingsObservation {
                mints: vec![MintHolding {
                    id: mint.into(),
                    mint: Some(mint.into()),
                    amounts: vec![],
                }],
                ..HoldingsObservation::default()
            }),
            ..balance(wallet)
        }
    }
    fn node(component: &str, peer: &str) -> ComponentBalance {
        ComponentBalance {
            lightning: Some(LightningObservation {
                node_pubkey: Some(component.into()),
                channels: vec![ObservedChannel {
                    peer_pubkey: peer.into(),
                    ..ObservedChannel::default()
                }],
                ..LightningObservation::default()
            }),
            ..balance(component)
        }
    }
    fn near(cell: &CellSpec, balances: &[ComponentBalance], touched: &str) -> Vec<String> {
        nearby(
            cell,
            balances,
            &[touched.to_owned()].into(),
            &BTreeSet::new(),
        )
        .into_iter()
        .collect()
    }

    #[test]
    fn a_quick_read_follows_links_but_never_through_bitcoin() {
        let cell = cell(2);
        assert_eq!(near(&cell, &[], "lnd"), ["lnd"]);
        assert_eq!(near(&cell, &[], "chain"), ["chain"]);
        let measured = [
            node("lnd", "cln"),
            node("cln", "lnd"),
            holds("wallet-00", "mint-a"),
        ];
        // The wallet, and the node behind its mint. The mint has no reader.
        assert_eq!(near(&cell, &measured, "wallet-00"), ["lnd", "wallet-00"]);
        assert_eq!(near(&cell, &measured, "lnd"), ["cln", "lnd", "wallet-00"]);
        assert!(near(&cell, &measured, "removed").is_empty());
        // What was read already isn't read twice.
        let [moved, read] = [["lnd"], ["cln"]].map(|ids| ids.map(str::to_owned).into());
        let rest = nearby(&cell, &measured, &moved, &read);
        assert_eq!(rest, ["lnd", "wallet-00"].map(str::to_owned).into());
    }

    #[test]
    fn neighbours_are_read_only_when_something_moved() {
        let cell = cell(1);
        let ids = ["lnd", "mint-a", "wallet-00"].map(str::to_owned).into();
        // A mint has no reader. What moves its money touches a wallet or a node.
        let read = readable_among(&cell, &ids);
        assert_eq!(read, ["lnd", "wallet-00"].map(str::to_owned).into());
        let before = [node("lnd", "cln"), holds("wallet-00", "mint-a")];
        let mut now = before.clone().map(|balance| Reading {
            started_ms: 0,
            finished_ms: 0,
            balance,
        });
        for reading in &mut now {
            reading.balance.set_observed_at(9);
        }
        assert!(moved(&before, &now).is_empty());
        now[0].balance.lightning.as_mut().unwrap().channels[0].local_msat = 5;
        assert_eq!(moved(&before, &now), ["lnd".to_owned()].into());
        // Never read before: there is nothing to compare with.
        assert_eq!(moved(&[], &now), read);
    }

    #[test]
    fn a_quick_read_is_bounded_and_keeps_the_nearest() {
        let cell = cell(40);
        let measured = (0..40)
            .map(|n| holds(&format!("wallet-{n:02}"), "mint-a"))
            .collect::<Vec<_>>();
        let near = near(&cell, &measured, "mint-a");
        assert_eq!(near.len(), MOST);
        assert!(near.contains(&"lnd".to_owned()));
    }
}
