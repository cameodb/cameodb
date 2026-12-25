//! What this node owes each peer, and the work of settling it (ROADMAP AA17).
//!
//! Three things each node keeps for itself have to end the same on all of them: the shard map,
//! the schema records, and the edits of MCP texts and answer shapes. A [`PeerLink`] is one
//! peer's state: connected or not, and which of the three are owed. An event only marks a debt
//! — a peer connecting owes all three, this node's shards registered or an edit that did not
//! reach a connected peer owes one — and one parked task per debt settles it by an exchange that
//! leaves both ends the same. An exchange that fails is run again, backing off, until the peer
//! answers or is lost; a peer in sync costs nothing.
//!
//! Nothing compares two nodes in sync on a clock (AA18), so whatever can leave them different has
//! to mark the debt. The events are: a peer met; this node's shards registered; a change that a
//! peer did not confirm, noted here and, for a drop, on the peers that did
//! ([`PeersMissed`](super::messages::PeersMissed)); an edit that was news to this node; and a
//! peer lost, which may have told some of the others of a change and not the rest.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use kameo::actor::{ActorRef, WeakActorRef};
use kameo::error::SendError;
use tokio::sync::watch;
use tracing::{debug, info, warn};
use uuid::Uuid;

use super::coordinator::{ClusterCoordinator, converse_with_coordinator};
use super::messages::{GetShardAssignments, PeerShardMap};
use crate::remote_peer_pool::RemotePeerPool;

/// The wait after the first exchange that failed. Short: a peer that has only just connected
/// registers its actors in a moment.
const RETRY_FIRST: Duration = Duration::from_millis(100);
/// The longest wait between two tries of one exchange.
const RETRY_MAX: Duration = Duration::from_secs(5);
/// How long an exchange fails before the log warns of it, once: a peer still starting is normal,
/// one that has not answered for seconds is not.
const SAID_AFTER: Duration = Duration::from_secs(5);

/// Something two nodes have to hold the same, exchanged as one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Debt {
    /// Which node owns which shard. Exchanged before the other two: it is what decides whether
    /// the peer is a member at all.
    ShardMap,
    /// Each index's live schema, or the record of its drop.
    Schemas,
    /// The edited MCP texts, answer shapes and Studio files.
    Edits,
}

impl Debt {
    const ALL: [Debt; 3] = [Debt::ShardMap, Debt::Schemas, Debt::Edits];

    fn what(self) -> &'static str {
        match self {
            Debt::ShardMap => "the shard map",
            Debt::Schemas => "the schema records",
            Debt::Edits => "the edits",
        }
    }
}

/// One peer's connection and debts.
#[derive(Debug, Default)]
struct LinkState {
    connected: bool,
    /// Counts the times the peer was met, so that work begun on one connection is not taken for
    /// work on the next.
    met: u64,
    /// This node refused the peer's shards (V1): it is not a member, and nothing is owed to it
    /// until it is met again.
    refused: bool,
    /// Per debt, how often it was asked for, and up to which of those it is settled. Counted
    /// rather than flagged: a debt marked while its exchange runs is not settled by it.
    asked: [u64; Debt::ALL.len()],
    settled: [u64; Debt::ALL.len()],
}

impl LinkState {
    fn owes(&self, debt: Debt) -> bool {
        self.asked[debt as usize] > self.settled[debt as usize]
    }

    /// Whether `debt` can be settled now.
    fn is_due(&self, debt: Debt) -> bool {
        self.connected
            && !self.refused
            && self.owes(debt)
            && (debt == Debt::ShardMap || !self.owes(Debt::ShardMap))
    }

    /// Whether the connection `met` counted is over, or the peer on it was refused.
    fn ended(&self, met: u64) -> bool {
        !self.connected || self.refused || self.met != met
    }
}

/// One peer: its state, and the tasks that settle what it is owed.
#[derive(Debug, Clone)]
pub(crate) struct PeerLink {
    peer: Uuid,
    state: watch::Sender<LinkState>,
}

impl PeerLink {
    fn new(peer: Uuid) -> Self {
        Self {
            peer,
            state: watch::Sender::new(LinkState::default()),
        }
    }

    fn owe(&self, debt: Debt) {
        self.state
            .send_modify(|state| state.asked[debt as usize] += 1);
    }

    /// The tasks that settle this link's debts, one each, so that one the peer cannot answer
    /// holds up no other. Parked while nothing is due; they end with the coordinator's peer
    /// tasks.
    pub(super) fn tasks(
        &self,
        coordinator: &WeakActorRef<ClusterCoordinator>,
        pool: Option<&Arc<RemotePeerPool>>,
    ) -> [impl Future<Output = ()> + Send + 'static; Debt::ALL.len()] {
        Debt::ALL.map(|debt| {
            let link = self.clone();
            let coordinator = coordinator.clone();
            let pool = pool.cloned();
            async move {
                let exchange = || exchange(&coordinator, pool.as_ref(), &link, debt);
                link.keep_settled(debt, exchange).await;
            }
        })
    }

    /// Settle `debt` whenever it is due, for as long as the node runs.
    async fn keep_settled<F, Fut>(&self, debt: Debt, exchange: F)
    where
        F: Fn() -> Fut,
        Fut: Future<Output = Result<(), String>>,
    {
        let mut state = self.state.subscribe();
        let mut met = 0;
        let mut wait = RETRY_FIRST;
        let mut failing: Option<Failing> = None;
        loop {
            let (now, asked) = match state.wait_for(|state| state.is_due(debt)).await {
                Ok(state) => (state.met, state.asked[debt as usize]),
                Err(_) => return,
            };
            if now != met {
                (met, wait, failing) = (now, RETRY_FIRST, None);
            }
            // A connection that ends takes its exchange with it: the next one owes everything
            // anew, and should not wait for an answer that cannot come.
            let outcome = tokio::select! {
                outcome = exchange() => outcome,
                _ = state.wait_for(|state| state.ended(met)) => continue,
            };
            let Err(reason) = outcome else {
                self.state
                    .send_modify(|state| state.settled[debt as usize] = asked);
                if failing.take().is_some_and(|failing| failing.said) {
                    info!(node = %self.peer, what = debt.what(), "In sync with a peer again");
                }
                wait = RETRY_FIRST;
                continue;
            };
            debug!(node = %self.peer, what = debt.what(), reason = %reason, "Not settled yet");
            if failing.get_or_insert_with(Failing::now).is_to_be_said() {
                warn!(
                    node = %self.peer,
                    what = debt.what(),
                    reason = %reason,
                    "Not in sync with a connected peer; trying again until it answers"
                );
            }
            tokio::select! {
                () = tokio::time::sleep(wait) => {}
                _ = state.wait_for(|state| state.ended(met)) => {}
            }
            wait = (wait * 2).min(RETRY_MAX);
        }
    }
}

/// Something tried again and again that has not succeeded since `since`, and whether the log says
/// so.
pub(super) struct Failing {
    since: tokio::time::Instant,
    said: bool,
}

impl Failing {
    pub(super) fn now() -> Self {
        Self {
            since: tokio::time::Instant::now(),
            said: false,
        }
    }

    /// Whether the log is to warn of it now: once, after [`SAID_AFTER`].
    pub(super) fn is_to_be_said(&mut self) -> bool {
        let now = !self.said && self.since.elapsed() >= SAID_AFTER;
        self.said |= now;
        now
    }
}

/// Every peer met since the node started. Cheap to clone; all clones are the same links.
#[derive(Debug, Clone, Default)]
pub(crate) struct PeerLinks {
    links: Arc<Mutex<HashMap<Uuid, PeerLink>>>,
    /// Counts the meetings, for work that waits for a peer to come back.
    meetings: watch::Sender<u64>,
}

impl PeerLinks {
    fn with<T>(&self, work: impl FnOnce(&mut HashMap<Uuid, PeerLink>) -> T) -> T {
        work(&mut self.links.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// The peer connected: everything is owed, whatever was settled before — either end may have
    /// changed while they were apart. Answers the link when the peer is new, for its tasks to be
    /// started.
    #[must_use = "a new link does nothing until its tasks are started"]
    pub(super) fn met(&self, peer: Uuid) -> Option<PeerLink> {
        let link = self.with(|links| {
            let new = !links.contains_key(&peer);
            let link = links.entry(peer).or_insert_with(|| PeerLink::new(peer));
            link.state.send_modify(|state| {
                state.connected = true;
                state.refused = false;
                state.met += 1;
                state.asked.iter_mut().for_each(|asked| *asked += 1);
            });
            new.then(|| link.clone())
        });
        self.meetings.send_modify(|meetings| *meetings += 1);
        link
    }

    /// Changes whenever a peer connects.
    pub(super) fn meetings(&self) -> watch::Receiver<u64> {
        self.meetings.subscribe()
    }

    /// The peer's last connection closed. It may have been telling the cluster of a change, and
    /// have reached some nodes and not the rest, so those left compare what they hold. Of the
    /// shard map each node has its own word already.
    pub(super) fn lost(&self, peer: Uuid) {
        self.with(|links| {
            for link in links.values() {
                if link.peer == peer {
                    link.state.send_modify(|state| state.connected = false);
                } else {
                    link.owe(Debt::Schemas);
                    link.owe(Debt::Edits);
                }
            }
        });
    }

    /// Something this node did has not reached `peer`, or may not have.
    pub(super) fn owe(&self, peer: Uuid, debt: Debt) {
        self.with(|links| {
            if let Some(link) = links.get(&peer) {
                link.owe(debt);
            }
        });
    }

    /// As [`owe`](Self::owe), for every peer.
    pub(super) fn owe_everyone(&self, debt: Debt) {
        self.with(|links| links.values().for_each(|link| link.owe(debt)));
    }
}

/// Settle one debt with one peer: `Ok` when both ends hold the same.
async fn exchange(
    coordinator: &WeakActorRef<ClusterCoordinator>,
    pool: Option<&Arc<RemotePeerPool>>,
    link: &PeerLink,
    debt: Debt,
) -> Result<(), String> {
    // Gone means the node is stopping.
    let Some(coordinator) = coordinator.upgrade() else {
        return Ok(());
    };
    match debt {
        Debt::ShardMap => exchange_shard_maps(&coordinator, pool, link).await,
        Debt::Schemas => super::schema_change::exchange_schemas(&coordinator, link.peer).await,
        Debt::Edits => super::edits::exchange_edits(&coordinator, link.peer).await,
    }
}

/// Take the peer's shard map, then give it this node's; or tell it that its shards were refused.
/// Either is confirmed: the peer's answer means that it has applied it.
async fn exchange_shard_maps(
    coordinator: &ActorRef<ClusterCoordinator>,
    pool: Option<&Arc<RemotePeerPool>>,
    link: &PeerLink,
) -> Result<(), String> {
    let peer = link.peer;
    let refused = converse_with_coordinator(pool, peer, |remote| async move {
        let shards = remote
            .ask(&GetShardAssignments)
            .await
            .map_err(|err| err.to_string())?;
        match coordinator.ask(PeerShardMap { peer, shards }).await {
            Ok(ours) => {
                remote.ask(&ours).await.map_err(|err| err.to_string())?;
                Ok(false)
            }
            Err(SendError::HandlerError(refusal)) => {
                remote.ask(&refusal).await.map_err(|err| err.to_string())?;
                Ok(true)
            }
            Err(err) => Err(err.to_string()),
        }
    })
    .await?
    .ok_or("its coordinator is not registered yet")?;
    if refused {
        link.state.send_modify(|state| state.refused = true);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    use tokio::time::timeout;

    impl PeerLinks {
        fn state(&self, peer: Uuid) -> watch::Receiver<LinkState> {
            self.with(|links| links[&peer].state.subscribe())
        }
    }

    const SOON: Duration = Duration::from_secs(4);

    /// A link of a connected peer whose `debt` is settled by `exchange`.
    fn settling<F, Fut>(debt: Debt, exchange: F) -> (PeerLinks, Uuid)
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), String>> + Send,
    {
        let (links, peer) = (PeerLinks::default(), Uuid::new_v4());
        let link = links.met(peer).unwrap();
        tokio::spawn(async move { link.keep_settled(debt, exchange).await });
        (links, peer)
    }

    async fn settled(links: &PeerLinks, peer: Uuid, debt: Debt) {
        let mut state = links.state(peer);
        let settled = state.wait_for(|state| !state.owes(debt));
        let _ = timeout(SOON, settled).await.expect("still owed").unwrap();
    }

    /// An exchange that fails is run again until the peer answers, and then no more: the link is
    /// silent until something is owed again.
    #[tokio::test]
    async fn what_is_owed_is_tried_until_it_is_answered() {
        let tries = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&tries);
        let (links, peer) = settling(Debt::ShardMap, move || {
            let failed = count.fetch_add(1, SeqCst) < 3;
            async move {
                if failed {
                    Err("no answer".into())
                } else {
                    Ok(())
                }
            }
        });
        settled(&links, peer, Debt::ShardMap).await;
        assert_eq!(tries.load(SeqCst), 4);
        tokio::time::sleep(RETRY_FIRST * 3).await;
        assert_eq!(tries.load(SeqCst), 4, "in sync, and still asking");

        links.owe(peer, Debt::ShardMap);
        settled(&links, peer, Debt::ShardMap).await;
        assert_eq!(tries.load(SeqCst), 5);
    }

    /// Something that changes while an exchange runs may have missed it: it is run once more.
    #[tokio::test]
    async fn a_debt_marked_during_an_exchange_is_not_settled_by_it() {
        let (started, go) = (
            Arc::new(tokio::sync::Notify::new()),
            Arc::new(tokio::sync::Notify::new()),
        );
        let tries = Arc::new(AtomicUsize::new(0));
        let (links, peer) = settling(Debt::ShardMap, {
            let (started, go, tries) = (started.clone(), go.clone(), tries.clone());
            move || {
                let (started, go) = (started.clone(), go.clone());
                tries.fetch_add(1, SeqCst);
                async move {
                    started.notify_one();
                    go.notified().await;
                    Ok(())
                }
            }
        });
        started.notified().await;
        links.owe(peer, Debt::ShardMap);
        links.owe(peer, Debt::ShardMap);
        go.notify_one();
        started.notified().await;
        assert!(links.state(peer).borrow().owes(Debt::ShardMap));
        go.notify_one();
        settled(&links, peer, Debt::ShardMap).await;
        assert_eq!(tries.load(SeqCst), 2, "two marks are one exchange");
    }

    /// A peer that is lost is not asked; met again it is owed everything, at once, even when the
    /// exchange of the connection before never came back.
    #[tokio::test]
    async fn a_lost_peer_is_left_alone_until_it_is_met_again() {
        let tries = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&tries);
        let (links, peer) = settling(Debt::ShardMap, move || {
            let hangs = count.fetch_add(1, SeqCst) == 0;
            async move {
                if hangs {
                    std::future::pending::<()>().await;
                }
                Ok(())
            }
        });
        tokio::time::sleep(RETRY_FIRST).await;
        links.lost(peer);
        links.owe(peer, Debt::ShardMap);
        tokio::time::sleep(RETRY_FIRST * 2).await;
        assert_eq!(tries.load(SeqCst), 1, "a lost peer was asked");

        assert!(links.met(peer).is_none(), "its tasks run already");
        settled(&links, peer, Debt::ShardMap).await;
        assert_eq!(tries.load(SeqCst), 2);
        assert!(
            Debt::ALL[1..]
                .iter()
                .all(|debt| links.state(peer).borrow().owes(*debt))
        );
    }

    /// A peer that is lost while it tells the others of a change leaves them to compare what it
    /// told each: the schema records and the edits, not the shard map.
    #[tokio::test]
    async fn those_left_by_a_lost_peer_compare_what_it_told_them() {
        let links = PeerLinks::default();
        let (lost, left) = (Uuid::new_v4(), Uuid::new_v4());
        for peer in [lost, left] {
            links.met(peer).unwrap().state.send_modify(|state| {
                state.settled = state.asked;
            });
        }
        links.lost(lost);
        let owed = |peer| Debt::ALL.map(|debt| links.state(peer).borrow().owes(debt));
        assert_eq!(owed(left), [false, true, true]);
        assert_eq!(owed(lost), [false; 3], "met again, it is owed everything");
    }

    /// The other two wait for the shard map, which is what says whether the peer is a member; a
    /// refused one is owed nothing until it is met again.
    #[tokio::test]
    async fn only_a_member_is_owed_schemas_and_edits() {
        let links = PeerLinks::default();
        let peer = Uuid::new_v4();
        let link = links.met(peer).unwrap();
        let due = || {
            let state = link.state.borrow();
            Debt::ALL.map(|debt| state.is_due(debt))
        };
        assert_eq!(due(), [true, false, false]);
        link.state
            .send_modify(|state| state.settled[0] = state.asked[0]);
        assert_eq!(due(), [false, true, true]);
        link.state.send_modify(|state| state.refused = true);
        assert_eq!(due(), [false; 3]);
        links.owe_everyone(Debt::Schemas);
        assert_eq!(due(), [false; 3]);
        links.lost(peer);
        assert!(links.met(peer).is_none());
        assert_eq!(due(), [true, false, false]);
    }
}
