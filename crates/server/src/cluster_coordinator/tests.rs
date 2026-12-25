//! Unit tests for the cluster coordinator.

use super::*;

use uuid::Uuid;

use crate::distributed::{DistributedCluster, NodeInfo};

#[cfg(test)]
#[allow(clippy::module_inception)]
mod tests {
    use super::*;
    use crate::config::ClusterConfig;
    use crate::distributed::NodeStatus;
    use std::collections::{HashMap, HashSet};

    fn make_cluster() -> DistributedCluster {
        let cfg = ClusterConfig::default();
        DistributedCluster::new(
            cfg,
            Uuid::new_v4(),
            "TST".to_string(),
            libp2p::identity::Keypair::generate_ed25519(),
            64 * 1024 * 1024,
            60,
        )
    }

    #[test]
    fn decide_route_defaults_to_local_when_no_key() {
        let cc = ClusterCoordinator::new(make_cluster());
        let decision = cc.decide_route(None, OperationType::Read);
        assert!(matches!(decision, RoutingDecision::Local));
    }

    /// The owners asked for are the ones answered, and a shard nobody claims is left out.
    #[tokio::test]
    async fn the_owners_of_the_shards_at_hand_are_answered() {
        let mut cc = ClusterCoordinator::new(make_cluster());
        let (owner, owned, other) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        for shard_id in [owned, other] {
            cc.shard_assignments.insert(
                shard_id,
                ShardMetadata {
                    shard_id,
                    node_id: owner,
                    vnode_tokens: Vec::new(),
                    storage_bytes: 0,
                    document_count: 0,
                },
            );
        }
        let actor = <ClusterCoordinator as kameo::actor::Spawn>::spawn(cc);
        let owners = actor
            .ask(GetShardOwners(HashSet::from([owned, Uuid::new_v4()])))
            .await
            .expect("owners");
        assert_eq!(owners, HashMap::from([(owned, owner)]));
    }

    /// Every routing decision on a lone node is `Local`, whatever it is asked.
    ///
    /// This is what lets `RouterActor::resolve_local` answer for a *keyless* operation without a
    /// mailbox round trip when `[network.cluster] enabled` is off. Measured on a release build
    /// against a 2,000-document index, that ask was happening once per ordinary search, once per
    /// streaming search and once per `GET /_indexes` — for an answer that could not have been
    /// anything else. Keyed writes already resolved locally from the published ring and
    /// placement; the keyless reads were the gap, and they are the common case.
    ///
    /// Asserted here rather than in the router, because the claim is *this function's*: if it
    /// ever gains an answer other than `Local` for a single-node cluster, the shortcut becomes a
    /// lie and this test is what says so.
    #[test]
    fn a_lone_node_can_only_ever_be_routed_to_locally() {
        // No shards registered, so the ring is empty — the state a node is in before its first
        // write, and the one the shortcut has to be right about too.
        let empty = ClusterCoordinator::new(make_cluster());
        // And with a shard of its own, which is every later operation.
        let cluster = make_cluster();
        let local = cluster.local_node_id;
        let mut owning = ClusterCoordinator::new(cluster);
        let shard_id = Uuid::new_v4();
        owning.shard_assignments.insert(
            shard_id,
            ShardMetadata {
                shard_id,
                node_id: local,
                vnode_tokens: vec![1, 2, 3],
                storage_bytes: 0,
                document_count: 0,
            },
        );
        owning.rebuild_ring();

        for cc in [&empty, &owning] {
            for key in [None, Some("any-key".to_string())] {
                for op in [OperationType::Read, OperationType::Write] {
                    let decision = cc.decide_route(key.clone(), op.clone());
                    assert!(
                        matches!(decision, RoutingDecision::Local),
                        "a node that is the whole cluster has nowhere else to send \
                         {key:?}/{op:?}, got {decision:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn decide_route_returns_local_when_owner_is_self() {
        let cluster = make_cluster();
        let local = cluster.local_node_id;
        let mut cc = ClusterCoordinator::new(cluster);

        let shard_id = Uuid::new_v4();
        cc.shard_assignments.insert(
            shard_id,
            ShardMetadata {
                shard_id,
                node_id: local,
                vnode_tokens: vec![1, 2, 3],
                storage_bytes: 0,
                document_count: 0,
            },
        );
        cc.rebuild_ring();

        let decision = cc.decide_route(Some("key-1".into()), OperationType::Read);
        assert!(matches!(decision, RoutingDecision::Local));
    }

    /// A coordinator whose one peer owns every key, with that peer in `status`.
    fn owned_by_a_peer_that_is(status: NodeStatus) -> (ClusterCoordinator, Uuid) {
        let mut cluster = make_cluster();
        let owner = Uuid::new_v4();
        cluster.peer_nodes.insert(
            owner,
            NodeInfo {
                node_id: owner,
                node_name: None,
                address: "127.0.0.1:9000".into(),
                status,
                shard_count: 0,
            },
        );
        let mut cc = ClusterCoordinator::new(cluster);
        let shard_id = Uuid::new_v4();
        cc.shard_assignments.insert(
            shard_id,
            ShardMetadata {
                shard_id,
                node_id: owner,
                vnode_tokens: vec![1, 2, 3],
                storage_bytes: 0,
                document_count: 0,
            },
        );
        cc.rebuild_ring();
        (cc, owner)
    }

    /// A write for a lost owner is answered at once. Asking it waited out a timeout per
    /// attempt — 20 s for a frozen peer — to reach the same "not now".
    #[test]
    fn a_key_owned_by_a_lost_peer_is_unavailable_rather_than_routed_to_it() {
        let (cc, owner) = owned_by_a_peer_that_is(NodeStatus::Disconnected);
        match cc.decide_route(Some("key".into()), OperationType::Write) {
            RoutingDecision::Unavailable { node_id } => assert_eq!(node_id, owner),
            other => panic!("expected Unavailable, got {other:?}"),
        }
    }

    /// And the moment it is connected again, it is routed to as before — the shards never moved.
    #[test]
    fn the_same_owner_connected_again_is_routed_to() {
        let (cc, owner) = owned_by_a_peer_that_is(NodeStatus::Connected);
        match cc.decide_route(Some("key".into()), OperationType::Write) {
            RoutingDecision::Remote { node_id, .. } => assert_eq!(node_id, owner),
            other => panic!("expected Remote, got {other:?}"),
        }
    }

    #[test]
    fn decide_route_returns_remote_when_owner_known_with_addr() {
        let mut cluster = make_cluster();
        let owner = Uuid::new_v4();
        cluster.peer_nodes.insert(
            owner,
            NodeInfo {
                node_id: owner,
                node_name: None,
                address: "127.0.0.1:9000".into(),
                status: NodeStatus::Connected,
                shard_count: 0,
            },
        );
        let mut cc = ClusterCoordinator::new(cluster);

        let shard_id = Uuid::new_v4();
        cc.shard_assignments.insert(
            shard_id,
            ShardMetadata {
                shard_id,
                node_id: owner,
                vnode_tokens: vec![1, 2, 3],
                storage_bytes: 0,
                document_count: 0,
            },
        );
        cc.rebuild_ring();

        let decision = cc.decide_route(Some("key-remote".into()), OperationType::Write);
        match decision {
            RoutingDecision::Remote { node_id, .. } => assert_eq!(node_id, owner),
            other => panic!("expected Remote, got {:?}", other),
        }
    }

    #[test]
    fn decide_route_unavailable_when_owner_address_missing() {
        let mut cc = ClusterCoordinator::new(make_cluster());
        let shard_id = Uuid::new_v4();
        let owner = Uuid::new_v4(); // not present in peer_nodes
        cc.shard_assignments.insert(
            shard_id,
            ShardMetadata {
                shard_id,
                node_id: owner,
                vnode_tokens: vec![1, 2, 3],
                storage_bytes: 0,
                document_count: 0,
            },
        );
        cc.rebuild_ring();

        // A broadcast cannot reach an owner with no address either; a write refused there was
        // a `500` (OB27). Both a read and a write are told "not now", naming the owner.
        for op in [OperationType::Read, OperationType::Write] {
            match cc.decide_route(Some("key-no-addr".into()), op) {
                RoutingDecision::Unavailable { node_id } => assert_eq!(node_id, owner),
                other => panic!("expected Unavailable, got {other:?}"),
            }
        }
    }

    #[test]
    fn ring_distribution_splits_across_multiple_nodes() {
        use cluster::generate_tokens;

        let mut cluster = make_cluster();
        let n1 = Uuid::new_v4();
        let n2 = Uuid::new_v4();
        cluster.peer_nodes.insert(
            n1,
            NodeInfo {
                node_id: n1,
                node_name: None,
                address: "127.0.0.1:9101".into(),
                status: NodeStatus::Connected,
                shard_count: 0,
            },
        );
        cluster.peer_nodes.insert(
            n2,
            NodeInfo {
                node_id: n2,
                node_name: None,
                address: "127.0.0.1:9102".into(),
                status: NodeStatus::Connected,
                shard_count: 0,
            },
        );
        let mut cc = ClusterCoordinator::new(cluster);

        let s1 = Uuid::new_v4();
        let s2 = Uuid::new_v4();
        // Use realistic token distribution across the u64 hash space
        cc.shard_assignments.insert(
            s1,
            ShardMetadata {
                shard_id: s1,
                node_id: n1,
                vnode_tokens: generate_tokens(s1),
                storage_bytes: 0,
                document_count: 0,
            },
        );
        cc.shard_assignments.insert(
            s2,
            ShardMetadata {
                shard_id: s2,
                node_id: n2,
                vnode_tokens: generate_tokens(s2),
                storage_bytes: 0,
                document_count: 0,
            },
        );
        cc.rebuild_ring();

        let mut counts = std::collections::HashMap::new();
        for i in 0..200 {
            let key = format!("key-{i}");
            match cc.decide_route(Some(key), OperationType::Read) {
                RoutingDecision::Remote { node_id, .. } => {
                    *counts.entry(node_id).or_insert(0usize) += 1;
                }
                RoutingDecision::Local => {
                    *counts.entry(cc.cluster.local_node_id).or_insert(0usize) += 1;
                }
                RoutingDecision::Broadcast => {
                    *counts.entry(Uuid::nil()).or_insert(0usize) += 1;
                }
                RoutingDecision::Unavailable { node_id } => {
                    panic!("no peer is lost in this cluster, yet {node_id} was reported lost")
                }
            }
        }

        assert!(counts.get(&n1).copied().unwrap_or(0) > 0);
        assert!(counts.get(&n2).copied().unwrap_or(0) > 0);
    }

    /// Signals when it is dropped — which is what cancelling a task does to what it holds.
    struct DropSignal(Option<tokio::sync::oneshot::Sender<()>>);

    impl Drop for DropSignal {
        fn drop(&mut self) {
            if let Some(tx) = self.0.take() {
                let _ = tx.send(());
            }
        }
    }

    /// A peer ask still waiting when the swarm stops panics inside kameo, so shutdown has to
    /// end these tasks before it stops the swarm. One parked forever — as an ask to a peer that
    /// will never answer is — must be gone once `ShutdownSwarm` has been answered.
    #[tokio::test]
    async fn shutdown_ends_a_peer_task_that_is_still_waiting() {
        let cc = ClusterCoordinator::new(make_cluster());
        let (dropped_tx, dropped_rx) = tokio::sync::oneshot::channel();
        let guard = DropSignal(Some(dropped_tx));
        cc.spawn_peer_task(async move {
            let _guard = guard;
            std::future::pending::<()>().await;
        });

        let actor = <ClusterCoordinator as kameo::actor::Spawn>::spawn(cc);
        actor.ask(ShutdownSwarm).await.expect("shutdown answered");

        tokio::time::timeout(std::time::Duration::from_secs(2), dropped_rx)
            .await
            .expect("the waiting peer task was ended by shutdown")
            .expect("the task's state was dropped, not leaked");
    }

    /// And one spawned after shutdown began — an exchange triggered by a peer event that arrived
    /// during it, which is how the panic was seen — never starts talking to anyone.
    #[tokio::test]
    async fn a_peer_task_spawned_after_shutdown_does_not_run() {
        let cc = ClusterCoordinator::new(make_cluster());
        cc.peer_tasks.cancel();
        let ran = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = std::sync::Arc::clone(&ran);
        cc.spawn_peer_task(async move {
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(!ran.load(std::sync::atomic::Ordering::SeqCst));
    }

    fn node(node_id: Uuid, status: NodeStatus) -> NodeInfo {
        NodeInfo {
            node_id,
            node_name: None,
            address: format!("/ip4/127.0.0.1/tcp/{}", 9000 + node_id.as_bytes()[0] as u16),
            status,
            shard_count: 0,
        }
    }

    /// A restarting node expects peers from its snapshot before it has rediscovered them. A
    /// broadcast lists those too, as not connected, so a search counts them as nodes that did
    /// not answer instead of leaving them out and calling a partial answer whole (ROADMAP
    /// OB25). A forward, which needs a discovered address, still sees only the discovered.
    #[tokio::test]
    async fn a_broadcast_counts_expected_peers_not_yet_discovered() {
        let mut cluster = make_cluster();
        let local = cluster.local_node_id;
        let (connected, lost, undiscovered) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        cluster
            .peer_nodes
            .insert(connected, node(connected, NodeStatus::Connected));
        cluster
            .peer_nodes
            .insert(lost, node(lost, NodeStatus::Disconnected));
        let mut cc = ClusterCoordinator::new(cluster);
        for id in [connected, lost, undiscovered] {
            cc.expected_nodes
                .insert(id, node(id, NodeStatus::Disconnected));
        }
        cc.expected_nodes
            .insert(local, node(local, NodeStatus::Connected));
        // The lost peer's shards and the undiscovered one's: what a search without them misses.
        for owner in [local, connected, lost, lost, undiscovered, undiscovered] {
            let shard_id = Uuid::new_v4();
            cc.shard_assignments.insert(
                shard_id,
                ShardMetadata {
                    shard_id,
                    node_id: owner,
                    vnode_tokens: Vec::new(),
                    storage_bytes: 0,
                    document_count: 0,
                },
            );
        }

        let actor = <ClusterCoordinator as kameo::actor::Spawn>::spawn(cc);
        let broadcast: HashMap<Uuid, (bool, usize)> = actor
            .ask(GetBroadcastPeers)
            .await
            .expect("broadcast peers")
            .into_iter()
            .map(|peer| (peer.node_id, (peer.connected, peer.shards)))
            .collect();
        let known: HashSet<Uuid> = actor
            .ask(GetKnownPeers)
            .await
            .expect("known peers")
            .into_iter()
            .map(|peer| peer.node_id)
            .collect();

        assert_eq!(
            broadcast,
            HashMap::from([
                (connected, (true, 1)),
                (lost, (false, 2)),
                (undiscovered, (false, 2))
            ]),
            "every expected peer once, the local node never, only the connected one as connected"
        );
        assert_eq!(known, HashSet::from([connected, lost]));

        // An index is deleted on every member, so one not met again yet is a member that has not
        // confirmed it. Left out, the delete said the index was gone everywhere.
        let to_delete_on: HashMap<Uuid, bool> = actor
            .ask(GetDeleteTargets)
            .await
            .expect("delete targets")
            .peers
            .into_iter()
            .map(|peer| (peer.node_id, peer.connected))
            .collect();
        assert_eq!(
            to_delete_on,
            HashMap::from([(connected, true), (lost, false), (undiscovered, false)])
        );
    }

    /// A shard-map conversation with a peer the pool knows is lost is answered at once, and
    /// nothing is asked of it: dialling a frozen peer is exactly the wait O2 removes.
    #[tokio::test]
    async fn a_lost_peer_is_not_conversed_with() {
        let pool = std::sync::Arc::new(crate::remote_peer_pool::RemotePeerPool::new());
        let peer = Uuid::new_v4();
        pool.set_lost_peers(HashSet::from([peer]));
        let asked = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = std::sync::Arc::clone(&asked);

        let started = std::time::Instant::now();
        let answer = super::super::coordinator::converse_with_coordinator(
            Some(&pool),
            peer,
            |_remote| async move {
                flag.store(true, std::sync::atomic::Ordering::SeqCst);
                Ok::<_, String>(())
            },
        )
        .await;

        assert!(answer.is_err(), "a lost peer has no answer to give");
        assert!(!asked.load(std::sync::atomic::Ordering::SeqCst));
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
    }

    /// The shard checksum is compared across nodes, so a given map has to give the same number
    /// on every build. Pinned: if this changes, nodes on the old and new build disagree on
    /// every comparison until all are upgraded — change it only knowing that.
    #[test]
    fn the_shard_checksum_is_the_same_on_every_build() {
        let mut cc = ClusterCoordinator::new(make_cluster());
        assert_eq!(
            cc.calculate_shard_checksum(),
            0x2d06800538d394c2,
            "the empty map"
        );
        for (shard, owner, docs) in [(2u128, 9u128, 40u64), (1, 8, 30)] {
            let shard_id = Uuid::from_u128(shard);
            cc.shard_assignments.insert(
                shard_id,
                ShardMetadata {
                    shard_id,
                    node_id: Uuid::from_u128(owner),
                    vnode_tokens: vec![docs, docs * 7, u64::MAX - docs],
                    storage_bytes: docs * 1024,
                    document_count: docs,
                },
            );
        }
        assert_eq!(
            cc.calculate_shard_checksum(),
            0x75905e9f38fafcda,
            "two shards"
        );
    }

    /// Snapshots are written one at a time, latest last: a burst of changes leaves the newest
    /// on disk, and it stays there. Written by a task each, an older one could commit after it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_snapshot_on_disk_is_the_latest_one() {
        let dir = tempfile::TempDir::new().unwrap();
        let (store, _) =
            crate::cluster_state::ClusterStateStore::open_for_startup(dir.path(), false).unwrap();
        let store = std::sync::Arc::new(store);
        let mut cc = ClusterCoordinator::new(make_cluster());
        cc.set_state_store(std::sync::Arc::clone(&store));
        for _ in 0..200 {
            cc.generation += 1;
            cc.persist_snapshot();
        }
        let latest = cc.generation;

        let on_disk = || {
            store
                .load_persisted_cluster()
                .unwrap()
                .map(|topology| topology.config.generation)
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while on_disk() != Some(latest) {
            assert!(
                std::time::Instant::now() < deadline,
                "never reached {latest}: {:?}",
                on_disk()
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        assert_eq!(
            on_disk(),
            Some(latest),
            "an older snapshot committed after the latest"
        );
    }

    fn open_store(dir: &std::path::Path) -> storage::HybridStore {
        storage::HybridStore::new(
            storage::StorageConfig {
                shard_path: dir.to_path_buf(),
                ..storage::StorageConfig::default()
            },
            1,
        )
        .unwrap()
    }

    /// A store under `dir`, holding index `docs` with `count` documents.
    fn store_with_index(dir: &std::path::Path, count: u32) -> std::sync::Arc<storage::HybridStore> {
        let store = open_store(dir);
        store
            .store_schema_and_cache("docs", &storage::IndexSchema::default())
            .unwrap();
        for n in 0..count {
            store
                .apply_write(
                    "docs",
                    storage::WalOp::Put {
                        id: format!("d{n}"),
                        json_blob: Some(serde_json::json!({ "n": n })),
                    },
                )
                .unwrap();
        }
        std::sync::Arc::new(store)
    }

    fn shard_of(owner: Uuid, token: u64) -> (Uuid, ShardMetadata) {
        let shard_id = Uuid::new_v4();
        (
            shard_id,
            ShardMetadata {
                shard_id,
                node_id: owner,
                vnode_tokens: vec![token],
                storage_bytes: 0,
                document_count: 0,
            },
        )
    }

    fn merge_from(node_id: Uuid, shards: HashMap<Uuid, ShardMetadata>) -> MergeRemoteShards {
        MergeRemoteShards {
            node_id,
            node_name: "peer".to_string(),
            shards,
            generation: 1,
            shard_checksum: 1,
        }
    }

    /// A coordinator of a cluster of `configured` nodes, holding one shard of its own.
    fn coordinator_of(configured: usize) -> ClusterCoordinator {
        let mut cluster = make_cluster();
        cluster.cluster_config.enabled = true;
        cluster.cluster_config.cluster_nodes =
            (1..=configured).map(|n| format!("node{n}:9580")).collect();
        let (shard, meta) = shard_of(cluster.local_node_id, 1);
        let mut cc = ClusterCoordinator::new(cluster);
        cc.shard_assignments.insert(shard, meta);
        cc.rebuild_ring();
        cc
    }

    async fn meet(coordinator: &kameo::actor::ActorRef<ClusterCoordinator>, node_id: Uuid) {
        let address = "/ip4/127.0.0.1/tcp/9580".to_string();
        coordinator
            .ask(PeerDiscovered { node_id, address })
            .await
            .unwrap();
    }

    /// A peer that connects and gives no map is named, and the status is not green: the ring goes
    /// on without its shards. What the orchestrator is told changes with the ring it is told.
    #[tokio::test]
    async fn a_connected_peer_that_gave_no_map_is_waited_for() {
        let coordinator = <ClusterCoordinator as kameo::actor::Spawn>::spawn(coordinator_of(3));
        let (tx, rx) = tokio::sync::watch::channel(Topology::default());
        coordinator
            .ask(SubscribeTopology { subscriber: tx })
            .await
            .unwrap();
        let gap = || rx.borrow().gap.clone();
        assert_eq!(gap().map(|gap| gap.unmet), Some(2), "nobody met yet");

        let (quick, stalled) = (Uuid::new_v4(), Uuid::new_v4());
        for node in [quick, stalled] {
            meet(&coordinator, node).await;
        }
        let (shard, meta) = shard_of(quick, 10);
        coordinator
            .ask(merge_from(quick, HashMap::from([(shard, meta)])))
            .await
            .unwrap();
        let waiting = RingGap {
            silent: vec![stalled],
            unmet: 0,
        };
        assert_eq!(gap(), Some(waiting));
        let status = coordinator.ask(GetStatus).await.unwrap();
        assert_eq!((status.connected_nodes, status.total_nodes), (3, 3));
        assert_eq!(status.health, "yellow");
        let named: Vec<Uuid> = status.nodes_not_ready.iter().map(|n| n.node_id).collect();
        assert_eq!(named, [stalled]);

        let (shard, meta) = shard_of(stalled, 20);
        coordinator
            .ask(merge_from(stalled, HashMap::from([(shard, meta)])))
            .await
            .unwrap();
        let told = rx.borrow().clone();
        assert_eq!((told.gap, told.ring.len()), (None, 3));
        let status = coordinator.ask(GetStatus).await.unwrap();
        assert_eq!(status.health, "green");
        assert!(status.nodes_not_ready.is_empty());
    }

    /// A third node's map names shards of a peer this node has not heard from: they are on the
    /// ring, so nothing is missing.
    #[tokio::test]
    async fn a_peer_s_shards_may_arrive_through_another() {
        let mut cc = coordinator_of(3);
        let (one, other) = (Uuid::new_v4(), Uuid::new_v4());
        let shards = HashMap::from([shard_of(one, 10), shard_of(other, 20)]);
        cc.mapped_nodes.insert(one);
        cc.merge_remote_shards(merge_from(one, shards));
        cc.evaluate_and_transition_state();
        assert_eq!(cc.ring_gap(), None);
    }

    /// A node may be set to hold no shards. It says so, and is not waited for.
    #[tokio::test]
    async fn a_member_without_shards_is_not_waited_for() {
        let coordinator = <ClusterCoordinator as kameo::actor::Spawn>::spawn(coordinator_of(2));
        let empty = Uuid::new_v4();
        meet(&coordinator, empty).await;
        let status = coordinator.ask(GetStatus).await.unwrap();
        assert_eq!(status.nodes_not_ready.len(), 1);

        coordinator
            .ask(merge_from(empty, HashMap::new()))
            .await
            .unwrap();
        let status = coordinator.ask(GetStatus).await.unwrap();
        assert_eq!(status.health, "green");
        assert!(status.nodes_not_ready.is_empty());
    }

    /// A member that is down keeps its shards on the ring; a node sent away is not a member; and
    /// a node on its own waits for nobody, whatever its file lists.
    #[tokio::test]
    async fn only_a_member_s_missing_map_is_a_gap() {
        let mut cc = coordinator_of(2);
        let (shard, meta) = shard_of(Uuid::new_v4(), 10);
        cc.shard_assignments.insert(shard, meta);
        cc.evaluate_and_transition_state();
        assert_eq!(cc.ring_gap(), None, "known from the saved map");

        let newcomer = Uuid::new_v4();
        cc.cluster.peer_discovered(newcomer, String::new());
        cc.evaluate_and_transition_state();
        assert!(cc.ring_gap().is_some());
        cc.refused_nodes.insert(newcomer);
        assert_eq!(cc.ring_gap(), None, "sent away");

        let mut alone = coordinator_of(3);
        assert!(alone.ring_gap().is_some());
        alone.cluster.cluster_config.enabled = false;
        assert_eq!(alone.ring_gap(), None);
    }

    /// V1: a node the cluster never knew brings shards while the cluster holds an index. Taken
    /// in, its tokens would own key ranges whose documents stay where they are. It is left out
    /// of the ring and the node registry, and a known member's shards in the same push are not.
    #[tokio::test]
    async fn a_node_that_brings_new_shards_is_refused_while_an_index_exists() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut cc = ClusterCoordinator::new(make_cluster());
        let store = store_with_index(dir.path(), 0);
        cc.local_stores = vec![std::sync::Arc::downgrade(&store)];
        let member = Uuid::new_v4();
        let (member_shard, member_meta) = shard_of(member, 10);
        cc.shard_assignments
            .insert(member_shard, member_meta.clone());
        cc.rebuild_ring();

        let newcomer = Uuid::new_v4();
        let (new_shard, new_meta) = shard_of(newcomer, 20);
        let actor = <ClusterCoordinator as kameo::actor::Spawn>::spawn(cc);
        actor
            .tell(merge_from(
                member,
                HashMap::from([(member_shard, member_meta), (new_shard, new_meta.clone())]),
            ))
            .await
            .unwrap();
        actor
            .tell(merge_from(newcomer, HashMap::from([(new_shard, new_meta)])))
            .await
            .unwrap();

        let assignments = actor.ask(GetShardAssignments).await.unwrap();
        assert!(assignments.contains_key(&member_shard));
        assert!(
            !assignments.contains_key(&new_shard),
            "the newcomer's shard took key ranges"
        );
        let peers = actor.ask(GetKnownPeers).await.unwrap();
        assert!(
            peers.iter().all(|peer| peer.node_id != newcomer),
            "the refused node is not counted as a member"
        );
    }

    /// With no index there is nothing to take ranges from: a fresh cluster forms as before.
    #[tokio::test]
    async fn a_node_that_brings_new_shards_joins_while_no_index_exists() {
        let mut cc = ClusterCoordinator::new(make_cluster());
        let newcomer = Uuid::new_v4();
        let (new_shard, new_meta) = shard_of(newcomer, 20);
        let mut shards = HashMap::from([(new_shard, new_meta)]);
        assert!(!cc.refuse_unknown_owners(newcomer, &mut shards));
        assert_eq!(shards.len(), 1);
        assert!(cc.refused_nodes.is_empty());
    }

    /// A member restarting with its shards is known by them, index or not.
    #[tokio::test]
    async fn a_known_member_is_never_refused() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut cc = ClusterCoordinator::new(make_cluster());
        let store = store_with_index(dir.path(), 3);
        cc.local_stores = vec![std::sync::Arc::downgrade(&store)];
        let member = Uuid::new_v4();
        let (shard, meta) = shard_of(member, 10);
        cc.shard_assignments.insert(shard, meta.clone());
        let mut shards = HashMap::from([(shard, meta)]);
        assert!(!cc.refuse_unknown_owners(member, &mut shards));
        assert_eq!(shards.len(), 1);
    }

    /// The refused node stops only when it holds no documents; a node with data of its own is
    /// another cluster's member and keeps running.
    #[test]
    fn only_a_node_without_documents_counts_as_a_newcomer() {
        let empty = tempfile::TempDir::new().unwrap();
        let full = tempfile::TempDir::new().unwrap();
        let mut cc = ClusterCoordinator::new(make_cluster());
        let empty_store = store_with_index(empty.path(), 0);
        cc.local_stores = vec![std::sync::Arc::downgrade(&empty_store)];
        assert!(!cc.holds_documents());
        let full_store = store_with_index(full.path(), 2);
        cc.local_stores.push(std::sync::Arc::downgrade(&full_store));
        assert!(cc.holds_documents());
    }

    /// A damaged index is not in the store's listing, and its documents are not known to be gone.
    #[test]
    fn a_node_with_a_damaged_index_counts_as_holding_documents() {
        let dir = tempfile::TempDir::new().unwrap();
        drop(store_with_index(dir.path(), 0));
        std::fs::write(dir.path().join("docs/store.redb"), b"not a database").unwrap();
        let store = std::sync::Arc::new(open_store(dir.path()));
        let mut cc = ClusterCoordinator::new(make_cluster());
        cc.local_stores = vec![std::sync::Arc::downgrade(&store)];
        assert!(cc.holds_documents());
    }
}
