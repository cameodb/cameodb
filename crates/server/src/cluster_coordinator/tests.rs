//! Unit tests for the cluster coordinator.

use super::*;

use uuid::Uuid;

use crate::distributed::{DistributedCluster, NodeInfo};

#[cfg(test)]
#[allow(clippy::module_inception)]
mod tests {
    use super::*;
    use crate::cluster_state::ClusterId;
    use crate::config::ClusterConfig;
    use crate::distributed::NodeStatus;
    use crate::remote_peer_pool::RemotePeerPool;
    use std::collections::{HashMap, HashSet};
    use std::sync::Arc;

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
            crate::cluster_state::ClusterStateStore::open_for_startup(dir.path(), false, None)
                .unwrap();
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
            cluster_id: None,
            cluster_name: None,
        }
    }

    /// The map of a node of 0.4, a member of `cluster_id` and configured as this one is.
    fn map_of(member: Uuid, token: u64, cluster_id: Option<Uuid>) -> MergeRemoteShards {
        MergeRemoteShards {
            cluster_id,
            cluster_name: Some(ClusterConfig::default().cluster_name),
            ..merge_from(member, HashMap::from([shard_of(member, token)]))
        }
    }

    /// `node` has connected, and has taken `cc` in.
    fn takes_in(cc: &mut ClusterCoordinator, map: MergeRemoteShards) {
        let _ = cc.links.met(map.node_id);
        cc.cluster.peer_discovered(map.node_id, String::new(), None);
        cc.taken_in_by.insert(map.node_id);
        assert!(cc.merge_remote_shards(map).is_none());
        cc.evaluate_and_transition_state();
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

    /// The nodes that `cluster_nodes` lists are missing until they are met, and none is with
    /// clustering off, whatever the list says.
    #[test]
    fn listed_nodes_are_missing_only_from_a_cluster() {
        for (listed, health) in [(1, "green"), (2, "yellow"), (3, "red")] {
            let mut cc = coordinator_of(listed);
            assert_eq!(cc.state.health(), health, "{listed}");
            cc.cluster.cluster_config.enabled = false;
            cc.evaluate_and_transition_state();
            assert_eq!(cc.state.health(), "green", "{listed}, clustering off");
        }
    }

    async fn meet(coordinator: &kameo::actor::ActorRef<ClusterCoordinator>, node_id: Uuid) {
        let address = "/ip4/127.0.0.1/tcp/9580".to_string();
        coordinator
            .ask(PeerDiscovered { node_id, address })
            .await
            .unwrap();
    }

    /// `peer` has answered every exchange, as far as `coordinator` knows.
    async fn in_sync(coordinator: &kameo::actor::ActorRef<ClusterCoordinator>, peer: Uuid) {
        let targets = coordinator.ask(GetDeleteTargets).await.unwrap();
        targets.links.in_sync_with(peer);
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
            in_sync(&coordinator, node).await;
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

    /// A peer in sync and connected that a request cannot find is named with the reason, though
    /// nothing was owed to it: health said `green` while every write to it was refused (AA14).
    #[tokio::test]
    async fn a_connected_peer_that_is_not_found_is_named() {
        let pool = Arc::new(RemotePeerPool::new());
        let mut cc = coordinator_of(2);
        cc.set_remote_peer_pool(Arc::clone(&pool));
        let coordinator = <ClusterCoordinator as kameo::actor::Spawn>::spawn(cc);
        let peer = Uuid::new_v4();
        meet(&coordinator, peer).await;
        let (shard, meta) = shard_of(peer, 10);
        coordinator
            .ask(merge_from(peer, HashMap::from([(shard, meta)])))
            .await
            .unwrap();
        in_sync(&coordinator, peer).await;
        let status = coordinator.ask(GetStatus).await.unwrap();
        assert_eq!(
            (status.health.as_str(), status.nodes_not_ready),
            ("green", vec![])
        );

        // Nothing is registered in a test, so the lookup of a request finds nothing.
        let found = pool.get_orchestrator(peer).await;
        assert!(!matches!(found, Ok(Some(_))));
        let named = async {
            loop {
                let status = coordinator.ask(GetStatus).await.unwrap();
                if let [node] = &status.nodes_not_ready[..] {
                    break (status.health, node.node_id, node.reason.clone());
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        };
        let (health, node, reason) = tokio::time::timeout(std::time::Duration::from_secs(4), named)
            .await
            .expect("not named");
        assert_eq!((health.as_str(), node), ("yellow", peer));
        assert!(
            reason.starts_with("exchanging the schema records failed"),
            "{reason}"
        );
    }

    /// A node may be set to hold no shards. It says so, and is not waited for.
    #[tokio::test]
    async fn a_member_without_shards_is_not_waited_for() {
        let coordinator = <ClusterCoordinator as kameo::actor::Spawn>::spawn(coordinator_of(2));
        let empty = Uuid::new_v4();
        meet(&coordinator, empty).await;
        in_sync(&coordinator, empty).await;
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
        cc.cluster.peer_discovered(newcomer, String::new(), None);
        cc.evaluate_and_transition_state();
        assert!(cc.ring_gap().is_some());
        cc.refused_nodes.insert(newcomer, Refusal::Unknown);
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

    /// A refused node that is started again brings the same shards, and is refused again: told
    /// once, it joined on its second start. Told the moment its map is taken, on every
    /// connection; and with the index gone it is a member like any other.
    #[tokio::test]
    async fn a_refused_node_is_told_every_time_its_map_is_taken() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut cc = ClusterCoordinator::new(make_cluster());
        let store = store_with_index(dir.path(), 1);
        cc.local_stores = vec![std::sync::Arc::downgrade(&store)];
        let newcomer = Uuid::new_v4();
        let shards = HashMap::from([shard_of(newcomer, 20)]);
        let coordinator = <ClusterCoordinator as kameo::actor::Spawn>::spawn(cc);
        let take = |shards| PeerShardMap(merge_from(newcomer, shards));
        for start in 1..=3 {
            meet(&coordinator, newcomer).await;
            match coordinator.ask(take(shards.clone())).await {
                Err(kameo::error::SendError::HandlerError(LeftOut::Told(refusal))) => {
                    assert!(refusal.reason.contains("'docs'"), "{refusal}");
                }
                other => panic!("start {start}: the newcomer was taken in: {other:?}"),
            }
            // While it stays, this node's answers leave its shards out, and health says so (AA20).
            let status = coordinator.ask(GetStatus).await.unwrap();
            assert_eq!(status.health, "yellow");
            assert_eq!((status.connected_nodes, status.total_nodes), (1, 1));
            assert_eq!(status.nodes_not_ready.len(), 1, "start {start}");
            let named = &status.nodes_not_ready[0];
            assert_eq!(named.node_id, newcomer);
            assert!(named.reason.contains("never known"), "{}", named.reason);

            coordinator
                .ask(PeerLost { node_id: newcomer })
                .await
                .unwrap();
            let status = coordinator.ask(GetStatus).await.unwrap();
            assert_eq!(
                status.health, "green",
                "one sent away and gone is no member"
            );
            assert!(status.nodes_not_ready.is_empty());
        }

        store.drop_index("docs", 0).unwrap();
        meet(&coordinator, newcomer).await;
        let ours = coordinator.ask(take(shards.clone())).await.unwrap();
        assert!(shards.keys().all(|shard| ours.shards.contains_key(shard)));
        let status = coordinator.ask(GetStatus).await.unwrap();
        assert_eq!(status.connected_nodes, 2);
    }

    /// A refused node that has gone is nobody's peer. Asked still, it failed every search's
    /// count of the nodes and every canvass for a new index, until each member was restarted
    /// (AA22).
    #[tokio::test]
    async fn a_refused_node_is_not_asked_for_anything() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut cc = ClusterCoordinator::new(make_cluster());
        let store = store_with_index(dir.path(), 1);
        cc.local_stores = vec![std::sync::Arc::downgrade(&store)];
        let coordinator = <ClusterCoordinator as kameo::actor::Spawn>::spawn(cc);
        let newcomer = Uuid::new_v4();
        meet(&coordinator, newcomer).await;
        let shards = HashMap::from([shard_of(newcomer, 20)]);
        let map = PeerShardMap(merge_from(newcomer, shards));
        assert!(coordinator.ask(map).await.is_err(), "refused");

        for gone in [false, true] {
            if gone {
                let lost = PeerLost { node_id: newcomer };
                coordinator.ask(lost).await.unwrap();
            }
            assert!(coordinator.ask(GetKnownPeers).await.unwrap().is_empty());
            assert!(coordinator.ask(GetBroadcastPeers).await.unwrap().is_empty());
            let targets = coordinator.ask(GetDeleteTargets).await.unwrap();
            assert!(targets.peers.is_empty());
        }
    }

    /// A newcomer stops at the first refusal, which can be before every member has its map. One
    /// that had not kept it as a member yet to answer: no index could be created again, and its
    /// own restart brought it back from the saved registry (AA22). With no index held it may be a
    /// member of a cluster being formed, and is waited for.
    #[tokio::test]
    async fn a_newcomer_lost_before_it_gave_its_map_is_forgotten_while_an_index_is_held() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = store_with_index(dir.path(), 1);
        for holds_index in [true, false] {
            let mut cc = coordinator_of(1);
            if holds_index {
                cc.local_stores = vec![std::sync::Arc::downgrade(&store)];
            }
            let coordinator = <ClusterCoordinator as kameo::actor::Spawn>::spawn(cc);
            let newcomer = Uuid::new_v4();
            meet(&coordinator, newcomer).await;
            let status = coordinator.ask(GetStatus).await.unwrap();
            assert_eq!(status.nodes_not_ready.len(), 1, "it is waited for");

            let lost = PeerLost { node_id: newcomer };
            coordinator.ask(lost).await.unwrap();
            let status = coordinator.ask(GetStatus).await.unwrap();
            let waited_for = usize::from(!holds_index);
            assert_eq!(status.nodes_not_ready.len(), waited_for);
            assert_eq!(status.total_nodes, 1 + waited_for);
            let peers = coordinator.ask(GetBroadcastPeers).await.unwrap();
            assert_eq!(peers.len(), waited_for);
        }

        // One saved by a node that stopped before it could forget it.
        let mut cc = coordinator_of(1);
        let newcomer = Uuid::new_v4();
        cc.cluster.peer_discovered(newcomer, String::new(), None);
        cc.evaluate_and_transition_state();
        cc.cluster.peer_nodes.clear();
        assert!(cc.ring_gap().is_some());
        cc.local_stores = vec![std::sync::Arc::downgrade(&store)];
        cc.forget_lost_newcomers();
        cc.evaluate_and_transition_state();
        assert_eq!(cc.ring_gap(), None);
        assert!(!cc.expected_nodes.contains_key(&newcomer));
    }

    fn docs_at(version: u64) -> HeldIndex {
        HeldIndex {
            index: "docs".to_string(),
            version,
        }
    }

    fn refused_by(by: Uuid, nodes: &[Uuid]) -> NodesRefused {
        NodesRefused {
            by,
            nodes: nodes.to_vec(),
            on: docs_at(1),
        }
    }

    /// A coordinator that knows `member` by its map and has met it, and the shards both hold.
    fn coordinator_beside(member: Uuid) -> (ClusterCoordinator, HashMap<Uuid, ShardMetadata>) {
        let mut cc = coordinator_of(2);
        let _ = cc.links.met(member);
        cc.cluster.peer_discovered(member, String::new(), None);
        cc.merge_remote_shards(merge_from(member, HashMap::from([shard_of(member, 10)])));
        cc.links.in_sync_with(member);
        let shards = cc.shard_assignments.clone();
        (cc, shards)
    }

    fn holds_exactly(cc: &ClusterCoordinator, shards: &HashMap<Uuid, ShardMetadata>) -> bool {
        cc.shard_assignments.len() == shards.len()
            && shards
                .keys()
                .all(|id| cc.shard_assignments.contains_key(id))
            && cc.ring.len() == shards.len()
    }

    /// A member that holds no index has no ground to refuse a node, and goes by the word of one
    /// that holds one: it drops what it took of the node, and no longer waits for one that never
    /// gave its map (AA23).
    #[tokio::test]
    async fn a_member_without_an_index_leaves_out_what_another_refused() {
        let (member, taken, silent) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let (mut cc, members) = coordinator_beside(member);
        for node in [taken, silent] {
            cc.cluster.peer_discovered(node, String::new(), None);
        }
        cc.merge_remote_shards(merge_from(taken, HashMap::from([shard_of(taken, 20)])));
        cc.evaluate_and_transition_state();
        assert_eq!(cc.shard_assignments.len(), 3, "taken in");
        assert_eq!(cc.ring_gap().unwrap().silent, [silent]);

        cc.leave_out(refused_by(Uuid::new_v4(), &[taken, silent]));
        assert_eq!(cc.shard_assignments.len(), 3, "a stranger's word");

        let generation = cc.generation;
        let local = cc.cluster.local_node_id;
        cc.leave_out(refused_by(member, &[taken, silent, local]));
        assert!(holds_exactly(&cc, &members));
        assert_eq!(cc.ring_gap(), None);
        assert_eq!(cc.expected_nodes.len(), 2);
        assert!(cc.generation > generation, "a changed map is saved");
        let generation = cc.generation;
        cc.leave_out(refused_by(member, &[taken, silent]));
        assert_eq!(cc.generation, generation, "told again, nothing changes");

        // Named while they stay connected, as nodes this one has no part of, and then no more.
        let coordinator = <ClusterCoordinator as kameo::actor::Spawn>::spawn(cc);
        let status = coordinator.ask(GetStatus).await.unwrap();
        assert_eq!((status.health.as_str(), status.total_nodes), ("yellow", 2));
        assert_eq!(status.nodes_not_ready.len(), 2);
        let reason = &status.nodes_not_ready[0].reason;
        let named = format!("shards that node {member} refused");
        assert!(reason.contains(&named), "{reason}");
        for node in [taken, silent] {
            let lost = PeerLost { node_id: node };
            coordinator.ask(lost).await.unwrap();
        }
        let status = coordinator.ask(GetStatus).await.unwrap();
        assert_eq!((status.health.as_str(), status.total_nodes), ("green", 2));
    }

    /// A node taken in is shown to the other members: the one that would refuse it may not have met
    /// it, or have said so before it came here. One left out on a member's word is taken in on its
    /// own or on that member's, since the index may be gone, and not on another's: two that were
    /// both told could go on giving it back to each other.
    #[tokio::test]
    async fn a_node_taken_in_is_shown_to_the_members() {
        let (member, newcomer) = (Uuid::new_v4(), Uuid::new_v4());
        let (mut cc, _) = coordinator_beside(member);
        let shards = HashMap::from([shard_of(newcomer, 20)]);
        cc.merge_remote_shards(merge_from(newcomer, shards.clone()));
        assert!(cc.links.owes(member, Debt::ShardMap));
        cc.links.in_sync_with(member);
        cc.merge_remote_shards(merge_from(newcomer, shards.clone()));
        assert!(!cc.links.owes(member, Debt::ShardMap), "known by now");

        cc.leave_out(refused_by(member, &[newcomer]));
        assert_eq!(cc.ring_gap(), None, "not waited for");

        let other = Uuid::new_v4();
        cc.merge_remote_shards(merge_from(other, HashMap::from([shard_of(other, 30)])));
        cc.links.in_sync_with(member);
        let members = cc.shard_assignments.clone();
        let mut whole = members.clone();
        whole.extend(shards.clone());
        cc.merge_remote_shards(merge_from(other, whole.clone()));
        assert!(holds_exactly(&cc, &members));
        assert!(!cc.links.owes(member, Debt::ShardMap));

        for (word_of, map) in [(newcomer, shards), (member, whole)] {
            assert!(cc.merge_remote_shards(merge_from(word_of, map)).is_none());
            assert_eq!(cc.shard_assignments.len(), 4);
            assert!(cc.refused_nodes.is_empty());
            // Shown to the others: to the one that would refuse it, unless that is who named it.
            assert_eq!(cc.links.owes(member, Debt::ShardMap), word_of == newcomer);
            cc.links.in_sync_with(member);
            cc.leave_out(refused_by(member, &[newcomer]));
            assert!(holds_exactly(&cc, &members));
        }
    }

    /// A member that holds an index goes by its own map: a node it knows may hold documents, and
    /// the one that refused it may have lost its map. And it is the one to tell the others, each
    /// time a map names a node it refuses, theirs too.
    #[tokio::test]
    async fn a_member_with_an_index_goes_by_its_own_map_and_tells_the_others() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = store_with_index(dir.path(), 1);
        let (member, other, newcomer) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let (mut cc, _) = coordinator_beside(member);
        cc.merge_remote_shards(merge_from(other, HashMap::from([shard_of(other, 30)])));
        let members = cc.shard_assignments.clone();
        cc.local_stores = vec![std::sync::Arc::downgrade(&store)];

        cc.leave_out(refused_by(member, &[other]));
        assert!(holds_exactly(&cc, &members));
        assert!(!cc.links.owes(member, Debt::Refusals), "nothing refused");

        let shards = HashMap::from([shard_of(newcomer, 20)]);
        for named_by in [newcomer, member] {
            cc.links.in_sync_with(member);
            let mut map = shards.clone();
            map.extend(members.clone());
            let refusal = cc.merge_remote_shards(merge_from(named_by, map));
            assert_eq!(refusal.is_some(), named_by == newcomer);
            assert!(holds_exactly(&cc, &members));
            assert!(cc.links.owes(member, Debt::Refusals));
        }

        let coordinator = <ClusterCoordinator as kameo::actor::Spawn>::spawn(cc);
        let told = coordinator.ask(GetRefusals).await.unwrap().unwrap();
        assert_eq!((told.nodes, told.on.index), (vec![newcomer], "docs".into()));
        // With the index gone there is no ground to refuse it, here or there.
        store.drop_index("docs", 0).unwrap();
        assert!(coordinator.ask(GetRefusals).await.unwrap().is_none());
    }

    /// A member that was away for a drop refuses a node on the index that is gone (AA26). One that
    /// has the drop on record does not go by that, and says so to a newcomer of its own cluster
    /// that asks; of an index created again since it knows no drop, and nothing of another cluster's.
    #[tokio::test]
    async fn a_refusal_on_a_dropped_index_is_out_of_date() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = store_with_index(dir.path(), 1);
        let held = |store: &std::sync::Arc<storage::HybridStore>| {
            let records = store.schema_records().unwrap();
            (records[0].dropped, records[0].version)
        };
        let (_, before) = held(&store);
        store.drop_index("docs", 0).unwrap();
        let (dropped, at) = held(&store);
        assert!(dropped && at > before);

        let (member, newcomer) = (Uuid::new_v4(), Uuid::new_v4());
        let (mut cc, _) = coordinator_beside(member);
        let ours = Uuid::new_v4();
        cc.cluster_id = ClusterId::Is(ours);
        cc.local_stores = vec![std::sync::Arc::downgrade(&store)];
        let shards = HashMap::from([shard_of(newcomer, 20)]);
        cc.merge_remote_shards(merge_from(newcomer, shards));
        let taken_in = cc.shard_assignments.clone();
        cc.leave_out(NodesRefused {
            on: docs_at(before),
            ..refused_by(member, &[newcomer])
        });
        assert!(holds_exactly(&cc, &taken_in));

        let coordinator = <ClusterCoordinator as kameo::actor::Spawn>::spawn(cc);
        let mut logs = docs_at(before);
        logs.index = "logs".to_string();
        for (on, cluster_id, yes) in [
            (docs_at(before), ours, true),
            (docs_at(at + 1), ours, false),
            (logs, ours, false),
            (docs_at(before), Uuid::new_v4(), false),
        ] {
            let question = WasDropped { on, cluster_id };
            let answer = coordinator.ask(question.clone()).await.unwrap();
            assert_eq!(answer, yes, "{question:?}");
        }

        coordinator
            .ask(NodesRefused {
                on: docs_at(at + 1),
                ..refused_by(member, &[newcomer])
            })
            .await
            .unwrap();
        let left = coordinator.ask(GetShardAssignments).await.unwrap();
        assert_eq!(left.len(), taken_in.len() - 1, "a new index of that name");
    }

    /// Whether a peer is connected is its connection's to say. A map still on its way when the
    /// connection closed marked the peer connected again, and nothing was there to end it.
    #[tokio::test]
    async fn a_map_that_arrives_late_does_not_bring_a_lost_peer_back() {
        let coordinator = <ClusterCoordinator as kameo::actor::Spawn>::spawn(coordinator_of(2));
        let peer = Uuid::new_v4();
        let shards = HashMap::from([shard_of(peer, 10)]);
        let connected = async || coordinator.ask(GetStatus).await.unwrap().connected_nodes;

        coordinator
            .ask(merge_from(peer, shards.clone()))
            .await
            .unwrap();
        assert_eq!(connected().await, 1, "its map came before its connection");
        meet(&coordinator, peer).await;
        assert_eq!(connected().await, 2);
        let peers = coordinator.ask(GetKnownPeers).await.unwrap();
        assert_eq!(peers[0].node_name.as_deref(), Some("peer"), "named by it");

        coordinator.ask(PeerLost { node_id: peer }).await.unwrap();
        let mut newer = shards;
        newer.extend([shard_of(peer, 30)]);
        coordinator.ask(merge_from(peer, newer)).await.unwrap();
        assert_eq!(connected().await, 1);
        let peers = coordinator.ask(GetKnownPeers).await.unwrap();
        assert_eq!((peers[0].connected, peers[0].shards), (false, 2));
    }

    /// A node's own word on its shards stands against what another says of them, whichever
    /// arrives last; and what a third node says is taken for an owner nothing is known of.
    #[tokio::test]
    async fn the_owner_of_a_shard_decides_where_it_is() {
        let mut cc = coordinator_of(3);
        let local = cc.cluster.local_node_id;
        let own: Vec<Uuid> = cc.shard_assignments.keys().copied().collect();
        let (owner, third) = (Uuid::new_v4(), Uuid::new_v4());
        let (old_shard, old_meta) = shard_of(owner, 10);
        let (new_shard, new_meta) = shard_of(owner, 11);
        let held = |cc: &ClusterCoordinator, node: Uuid| {
            let mut held: Vec<Uuid> = cc
                .shard_assignments
                .values()
                .filter(|meta| meta.node_id == node)
                .map(|meta| meta.shard_id)
                .collect();
            held.sort();
            held
        };

        // The third node has met the owner; this one has not.
        let stale = HashMap::from([shard_of(third, 20), (old_shard, old_meta.clone())]);
        cc.merge_remote_shards(merge_from(third, stale.clone()));
        assert_eq!(held(&cc, owner), [old_shard]);

        // The owner says it holds another shard now, and the third node's map is not up to date.
        let word = HashMap::from([(new_shard, new_meta)]);
        cc.merge_remote_shards(merge_from(owner, word));
        assert_eq!(held(&cc, owner), [new_shard]);
        let mut wrong = stale;
        wrong.extend([shard_of(local, 99)]);
        cc.merge_remote_shards(merge_from(third, wrong));
        assert_eq!(held(&cc, owner), [new_shard], "a stale map won");
        assert_eq!(held(&cc, local), own, "this node knows its own shards");

        // An owner that says it holds nothing any more is not given shards by another.
        cc.merge_remote_shards(merge_from(owner, HashMap::new()));
        cc.merge_remote_shards(merge_from(third, HashMap::from([(old_shard, old_meta)])));
        assert!(held(&cc, owner).is_empty());

        // And a shard this node holds is not another's because that node says so.
        let mut claimed = cc.shard_assignments[&own[0]].clone();
        claimed.node_id = owner;
        cc.merge_remote_shards(merge_from(owner, HashMap::from([(own[0], claimed)])));
        assert_eq!(held(&cc, local), own);
    }

    /// With no index there is nothing to take ranges from: a fresh cluster forms as before.
    #[tokio::test]
    async fn a_node_that_brings_new_shards_joins_while_no_index_exists() {
        let mut cc = ClusterCoordinator::new(make_cluster());
        let newcomer = Uuid::new_v4();
        let (new_shard, new_meta) = shard_of(newcomer, 20);
        let mut shards = HashMap::from([(new_shard, new_meta)]);
        assert!(
            cc.refuse_unknown_owners(newcomer, &mut shards, false)
                .is_none()
        );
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
        assert!(
            cc.refuse_unknown_owners(member, &mut shards, false)
                .is_none()
        );
        assert_eq!(shards.len(), 1);
    }

    /// Its stores are closed a moment before its swarm ends. It holds no index as far as it can
    /// tell then, and took in a node that its cluster refuses, and saved it.
    #[tokio::test]
    async fn a_member_that_is_stopping_takes_nobody_in() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut cc = ClusterCoordinator::new(make_cluster());
        let store = store_with_index(dir.path(), 1);
        cc.local_stores = vec![std::sync::Arc::downgrade(&store)];
        let member = Uuid::new_v4();
        let (shard, meta) = shard_of(member, 10);
        cc.shard_assignments.insert(shard, meta);
        drop(store);

        let newcomer = map_of(Uuid::new_v4(), 20, None);
        let left_out = cc.merge_remote_shards(newcomer);
        assert!(matches!(left_out, Some(LeftOut::Stopping)), "{left_out:?}");
        cc.leave_out(refused_by(Uuid::new_v4(), &[member]));
        assert_eq!(cc.shard_assignments.len(), 1);
        assert!(cc.refused_nodes.is_empty());
    }

    /// A refused node stops only when it is new: one with documents of its own is another
    /// cluster's member, and so is one of a cluster with an ID, documents or not (AA24). One that
    /// has been told an ID is new until every member has taken it in (AA27).
    #[tokio::test]
    async fn only_a_node_of_no_cluster_is_a_newcomer() {
        let empty = tempfile::TempDir::new().unwrap();
        let full = tempfile::TempDir::new().unwrap();
        let mut cc = ClusterCoordinator::new(make_cluster());
        assert!(cc.is_newcomer());
        let empty_store = store_with_index(empty.path(), 0);
        cc.local_stores = vec![std::sync::Arc::downgrade(&empty_store)];
        assert!(cc.is_newcomer());
        let full_store = store_with_index(full.path(), 2);
        cc.local_stores.push(std::sync::Arc::downgrade(&full_store));
        assert!(!cc.is_newcomer());

        let (one, other, id) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let mut cc = coordinator_of(1);
        let mut map = map_of(one, 10, Some(id));
        map.shards.extend([shard_of(other, 20)]);
        takes_in(&mut cc, map);
        assert_eq!(cc.cluster_id, ClusterId::Joining(id));
        assert!(cc.is_newcomer(), "the other one can still refuse it");
        takes_in(&mut cc, map_of(other, 20, Some(id)));
        assert_eq!(cc.cluster_id, ClusterId::Is(id));
        assert!(!cc.is_newcomer());
    }

    /// The cluster's ID is made when every configured node is there and has taken in this one, by
    /// the node with the smallest node ID; and every peer is told it (AA27). Without
    /// `cluster_nodes` nobody knows when that is, and it waits for the first index; and so does a
    /// node that is alone, which may have listed only the others.
    #[tokio::test]
    async fn a_cluster_has_its_id_once_it_is_whole() {
        let mut alone = coordinator_of(1);
        alone.evaluate_and_transition_state();
        assert!(matches!(
            alone.state,
            crate::cluster_state_machine::ClusterState::Active { .. }
        ));
        assert_eq!(alone.cluster_id.known(), None, "no cluster yet");

        for (configured, peer, makes_it) in [
            (3, Uuid::max(), true),
            (3, Uuid::nil(), false),
            (0, Uuid::max(), false),
        ] {
            let mut cc = coordinator_of(configured);
            let other = Uuid::new_v4();
            cc.cluster.local_node_id = Uuid::from_u128(7);
            for meta in cc.shard_assignments.values_mut() {
                meta.node_id = cc.cluster.local_node_id;
            }
            cc.expected_nodes.clear();
            takes_in(&mut cc, map_of(other, 10, None));
            assert_eq!(cc.cluster_id.known(), None, "{configured}: one is missing");
            cc.cluster.peer_discovered(peer, String::new(), None);
            let mut map = map_of(peer, 20, None);
            map.cluster_name = None;
            cc.merge_remote_shards(map.clone());
            cc.evaluate_and_transition_state();
            assert_eq!(cc.ring_gap(), None);
            let known = cc.cluster_id.known();
            assert_eq!(known, None, "it has not taken this one in");
            cc.links.in_sync_with(other);
            takes_in(&mut cc, map);
            assert_eq!(cc.cluster_id.settled().is_some(), makes_it);
            assert_eq!(cc.links.owes(other, Debt::ShardMap), makes_it);
        }
    }

    /// Refused by the cluster it was joining, a node is of none again: it stops, and may be started
    /// for another. Refused by another cluster, it goes on.
    #[tokio::test]
    async fn a_node_that_is_joining_goes_by_its_own_cluster() {
        let (member, stranger) = (Uuid::new_v4(), Uuid::new_v4());
        let (ours, theirs) = (Uuid::new_v4(), Uuid::new_v4());
        let refusal = |by, cluster_id| JoinRefused {
            by,
            reason: "said by a test".to_string(),
            cluster_id: Some(cluster_id),
            on: None,
        };
        let mut cc = coordinator_of(3);
        takes_in(&mut cc, map_of(member, 10, Some(ours)));
        let coordinator = <ClusterCoordinator as kameo::actor::Spawn>::spawn(cc);
        let id = async || coordinator.ask(GetStatus).await.unwrap().cluster_id;
        coordinator.ask(refusal(stranger, theirs)).await.unwrap();
        assert_eq!(id().await, Some(ours));
        coordinator.ask(refusal(member, ours)).await.unwrap();
        assert_eq!(id().await, None);
    }

    /// Two members that met with an ID each left each other out. Once one of them has the other's,
    /// from the member that knows both, it takes the other in and gives it its map (AA27).
    #[tokio::test]
    async fn a_node_left_out_for_an_id_that_became_this_node_s_is_taken_in() {
        let (member, other) = (Uuid::new_v4(), Uuid::new_v4());
        let (ours, theirs) = (Uuid::from_u128(2), Uuid::from_u128(1));
        let (mut cc, _) = coordinator_beside(member);
        cc.cluster_id = ClusterId::Is(ours);
        let _ = cc.links.met(other);
        let map = map_of(other, 20, Some(theirs));
        assert!(cc.merge_remote_shards(map.clone()).is_some());
        cc.links.set_refused(other, true);
        cc.links.in_sync_with(other);

        assert!(
            cc.merge_remote_shards(map_of(member, 10, Some(theirs)))
                .is_none()
        );
        assert_eq!(cc.cluster_id, ClusterId::Is(theirs));
        assert!(!cc.refused_nodes.contains_key(&other));
        assert!(cc.links.owes(other, Debt::ShardMap));
        assert!(cc.merge_remote_shards(map).is_none());
    }

    /// A node that is refused, and then is not, is given this node's map, whoever says that there
    /// is no ground for it any more: without the map it waits to be taken in (AA27).
    #[tokio::test]
    async fn a_node_taken_in_after_all_is_given_the_map() {
        let dir = tempfile::TempDir::new().unwrap();
        let (member, newcomer) = (Uuid::new_v4(), Uuid::new_v4());
        for says_so in [newcomer, member] {
            let (mut cc, members) = coordinator_beside(member);
            let _ = cc.links.met(newcomer);
            let store = store_with_index(&dir.path().join(says_so.to_string()), 1);
            cc.local_stores = vec![std::sync::Arc::downgrade(&store)];
            let map = || map_of(newcomer, 20, None);
            assert!(cc.merge_remote_shards(map()).is_some(), "refused");
            cc.links.set_refused(newcomer, true);
            cc.links.in_sync_with(newcomer);

            store.drop_index("docs", 0).unwrap();
            let mut said = map();
            if says_so == member {
                said.shards.extend(members);
                said.node_id = member;
            }
            assert!(cc.merge_remote_shards(said).is_none());
            assert!(cc.links.owes(newcomer, Debt::ShardMap), "{says_so}");
        }
    }

    /// A node configured with another `cluster_name` is left out and not told, or a new one would
    /// stop (AA27). One that is known by its shards stays a member, as in a cluster from before
    /// names were compared; and so does one that such a member names.
    #[tokio::test]
    async fn a_node_configured_for_another_cluster_is_left_out() {
        let (member, stranger) = (Uuid::new_v4(), Uuid::new_v4());
        let (cc, members) = coordinator_beside(member);
        let named = |node, token| MergeRemoteShards {
            cluster_name: Some("another".to_string()),
            ..map_of(node, token, None)
        };
        let coordinator = <ClusterCoordinator as kameo::actor::Spawn>::spawn(cc);
        let held = async || coordinator.ask(GetShardAssignments).await.unwrap().len();
        meet(&coordinator, stranger).await;
        let left_out = coordinator.ask(PeerShardMap(named(stranger, 20))).await;
        assert!(matches!(
            left_out,
            Err(kameo::error::SendError::HandlerError(LeftOut::Untold))
        ));
        coordinator.ask(named(stranger, 20)).await.unwrap();
        assert_eq!(held().await, members.len());
        let status = coordinator.ask(GetStatus).await.unwrap();
        assert_eq!((status.health.as_str(), status.total_nodes), ("yellow", 2));
        let reason = &status.nodes_not_ready[0].reason;
        assert!(reason.contains("cluster_name 'another'"), "{reason}");

        coordinator.ask(named(member, 10)).await.unwrap();
        assert_eq!(held().await, members.len(), "a member stays one");
        let mut map = named(member, 10);
        map.shards.extend([shard_of(stranger, 20)]);
        coordinator.ask(map).await.unwrap();
        assert_eq!(held().await, members.len() + 1);
        let taken = coordinator.ask(PeerShardMap(named(stranger, 20))).await;
        assert!(taken.is_ok(), "known by its shards now");
    }

    /// A cluster that has no ID gets it with its first index. At the start a node makes one only
    /// for an index from before there were IDs: a newcomer that was refused can hold one too, and
    /// its snapshot says that it had no ID.
    #[tokio::test]
    async fn the_first_index_makes_the_cluster_s_id() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = store_with_index(dir.path(), 0);
        for (saved, holds_index, makes_one) in [
            (ClusterId::NotSaved, false, false),
            (ClusterId::NotSaved, true, true),
            (ClusterId::None, true, false),
        ] {
            let (mut cc, _) = coordinator_beside(Uuid::new_v4());
            cc.cluster_id = saved;
            if holds_index {
                cc.local_stores = vec![std::sync::Arc::downgrade(&store)];
            }
            let generation = cc.generation;
            cc.settle_cluster_id();
            assert_eq!(cc.cluster_id.known().is_some(), makes_one, "{saved:?}");
            assert_ne!(cc.cluster_id, ClusterId::NotSaved);
            assert_eq!(cc.generation > generation, makes_one, "an ID is saved");
        }

        // An index made while the node runs. The next one makes no second ID, and is no reason to
        // tell it again.
        let member = Uuid::new_v4();
        let (mut cc, _) = coordinator_beside(member);
        cc.cluster_id = ClusterId::None;
        cc.local_stores = vec![std::sync::Arc::downgrade(&store)];
        let links = cc.links.clone();
        let coordinator = <ClusterCoordinator as kameo::actor::Spawn>::spawn(cc);
        let map = || PeerShardMap(merge_from(member, HashMap::new()));
        let id = async || coordinator.ask(GetStatus).await.unwrap().cluster_id;
        assert_eq!(id().await, None);
        coordinator.ask(IndexCreated).await.unwrap();
        assert!(links.owes(member, Debt::ShardMap));
        let made = id().await;
        assert!(made.is_some());
        let told = coordinator.ask(map()).await.unwrap().cluster_id;
        assert_eq!(told, made, "said with the shard map");
        links.in_sync_with(member);
        coordinator.ask(IndexCreated).await.unwrap();
        assert!(!links.owes(member, Debt::ShardMap), "it has heard it");
        assert_eq!(id().await, made);
        // The ID outlives the index.
        store.drop_index("docs", 0).unwrap();
        assert_eq!(coordinator.ask(map()).await.unwrap().cluster_id, made);
    }

    /// Members that each made an ID, as every one of a 0.3 cluster does when it is upgraded, end
    /// with the smallest, whoever tells whom first. One that is no member yet takes what it is
    /// told, and says nothing of it. The one that has the smallest gives its map to a member that
    /// brings a larger one, and not at the end of an exchange it began, which gave it already.
    #[tokio::test]
    async fn members_end_with_one_cluster_id() {
        use ClusterId::{Is, Joining, None as NoId};
        let (small, large) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let member = Uuid::new_v4();
        for (own, told, ends_with, tells) in [
            (Is(large), small, Is(small), true),
            (Is(small), large, Is(small), false),
            (Is(small), small, Is(small), false),
            (NoId, large, Joining(large), false),
            (Joining(small), large, Joining(large), false),
        ] {
            let (mut cc, _) = coordinator_beside(member);
            cc.cluster_id = own;
            let shards = cc.shard_assignments.clone();
            let shards = shards.into_iter().filter(|(_, m)| m.node_id == member);
            let msg = MergeRemoteShards {
                cluster_id: Some(told),
                ..merge_from(member, shards.collect())
            };
            assert!(cc.merge_remote_shards(msg.clone()).is_none());
            assert_eq!(cc.cluster_id, ends_with);
            assert_eq!(cc.links.owes(member, Debt::ShardMap), tells);

            let links = cc.links.clone();
            let coordinator = <ClusterCoordinator as kameo::actor::Spawn>::spawn(cc);
            links.in_sync_with(member);
            coordinator.ask(msg).await.unwrap();
            let brings_larger = own == Is(small) && told == large;
            assert_eq!(links.owes(member, Debt::ShardMap), brings_larger);
        }
    }

    /// A member that lost its map and was started once with clustering off has an ID of its own
    /// and knows nobody. The others' map names its shards, so it is one of theirs: it takes them
    /// in, with an index as without, and all end with one ID. It took them for another cluster, or
    /// for strangers once they had its ID. A node of another cluster names none of its shards.
    #[tokio::test]
    async fn a_member_that_lost_its_map_takes_its_cluster_in() {
        let (first, second) = (Uuid::new_v4(), Uuid::new_v4());
        let (small, large) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let dir = tempfile::TempDir::new().unwrap();
        let store = std::sync::Arc::new(open_store(dir.path()));
        store
            .store_schema_and_cache("docs", &storage::IndexSchema::default())
            .unwrap();
        for (own, theirs) in [(small, large), (large, small), (small, small)] {
            let mut cc = coordinator_of(3);
            cc.local_stores = vec![std::sync::Arc::downgrade(&store)];
            cc.cluster_id = ClusterId::Is(own);
            let stranger = map_of(first, 10, Some(theirs));
            assert!(cc.merge_remote_shards(stranger.clone()).is_some());
            assert_eq!(cc.shard_assignments.len(), 1, "not named by it");

            let mut map = stranger;
            map.shards.extend(cc.shard_assignments.clone());
            map.shards.extend([shard_of(second, 20)]);
            assert!(cc.merge_remote_shards(map).is_none());
            assert_eq!(cc.shard_assignments.len(), 3);
            assert_eq!(cc.cluster_id, ClusterId::Is(small));
            assert!(cc.refused_nodes.is_empty(), "{:?}", cc.refused_nodes);

            // From then on it goes by its own map, as any member: one that it does not know is
            // refused, whichever member names it.
            let mut map = map_of(first, 10, Some(small));
            map.shards.extend(cc.shard_assignments.clone());
            let newcomer = Uuid::new_v4();
            map.shards.extend([shard_of(newcomer, 30)]);
            assert!(cc.merge_remote_shards(map).is_none());
            assert!(cc.refused_nodes.contains_key(&newcomer));
        }
    }

    /// A member that holds no index is refused by a node of another cluster with the same name
    /// and key: it goes on, and leaves that node out from then on, though it has no index to
    /// refuse it on (AA24). A new connection decides anew. A node of its own cluster that refuses
    /// it, or one that does not say its cluster, is not left out.
    #[tokio::test]
    async fn a_node_of_another_cluster_is_left_out() {
        let (member, stranger) = (Uuid::new_v4(), Uuid::new_v4());
        let (ours, theirs) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let refusal = |cluster_id| JoinRefused {
            by: stranger,
            reason: "said by the stranger".to_string(),
            cluster_id,
            on: None,
        };
        let (mut cc, members) = coordinator_beside(member);
        cc.cluster_id = ClusterId::Is(ours);
        let coordinator = <ClusterCoordinator as kameo::actor::Spawn>::spawn(cc);
        let shards = HashMap::from([shard_of(stranger, 20)]);
        let map = || PeerShardMap(merge_from(stranger, shards.clone()));
        let held = async || coordinator.ask(GetShardAssignments).await.unwrap().len();

        meet(&coordinator, stranger).await;
        coordinator.ask(map()).await.unwrap();
        for cluster_id in [None, Some(ours)] {
            coordinator.ask(refusal(cluster_id)).await.unwrap();
            assert_eq!(held().await, members.len() + 1, "{cluster_id:?}");
        }
        coordinator.ask(refusal(Some(theirs))).await.unwrap();
        assert_eq!(held().await, members.len());
        let status = coordinator.ask(GetStatus).await.unwrap();
        assert_eq!((status.health.as_str(), status.total_nodes), ("yellow", 2));
        let reason = &status.nodes_not_ready[0].reason;
        assert!(reason.contains(&theirs.to_string()), "{reason}");

        // Its map again, by itself or by way of a member, and the word it is told.
        match coordinator.ask(map()).await {
            Err(kameo::error::SendError::HandlerError(LeftOut::Told(told))) => {
                assert_eq!(told.cluster_id, Some(ours));
                assert!(told.reason.contains(&theirs.to_string()), "{told}");
            }
            other => panic!("taken in again: {other:?}"),
        }
        let mut whole = members.clone();
        whole.extend(shards.clone());
        coordinator.ask(merge_from(member, whole)).await.unwrap();
        assert_eq!(held().await, members.len());

        let lost = PeerLost { node_id: stranger };
        coordinator.ask(lost).await.unwrap();
        let status = coordinator.ask(GetStatus).await.unwrap();
        assert_eq!(status.total_nodes, 2, "gone, it is nobody's member");
        meet(&coordinator, stranger).await;
        assert!(coordinator.ask(map()).await.is_ok());
        let lost = PeerLost { node_id: member };
        coordinator.ask(lost).await.unwrap();

        // One that says its cluster itself is left out at once, a member with another ID is not.
        let other = Uuid::new_v4();
        meet(&coordinator, other).await;
        let theirs = map_of(other, 30, Some(theirs));
        let left_out = coordinator.ask(PeerShardMap(theirs)).await;
        assert!(left_out.is_err());
        let same = map_of(other, 30, Some(ours));
        assert!(coordinator.ask(PeerShardMap(same)).await.is_ok());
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
