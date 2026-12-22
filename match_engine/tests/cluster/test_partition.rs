//! RAFT-E02: a restarted former leader with a stale log must not disrupt the
//! healthy quorum.
//!
//! This is the PreVote-on-rejoin **runtime proof**, not an iptables partition.
//! There is deliberately no new network hook: stopping the leader and letting
//! 2/3/4 commit more entries, then restarting it on the same durable state, is
//! enough to give it an old term and a stale log tail. If PreVote were inert,
//! its campaign would inflate the term and depose the healthy leader. The test
//! pins that the term is unchanged across the restart and the single history
//! survives.

use std::collections::BTreeSet;
use std::time::Duration;
use std::time::Instant;

use futures::FutureExt;
use matchengine_raft::MatchEngineNode;
use matchengine_raft::MatchEngineTypeConfig;
use matchengine_raft::StorageConfig;
use matchengine_raft::build_match_engine_node;
use matchengine_raft::client::ClientConfig;
use matchengine_raft::client::MatchEngineClient;
use matchengine_raft::default_raft_config;
use matchengine_raft::match_result::MatchEvent;
use matchengine_raft::network::api::EventsRequest;
use matchengine_raft::order_book::Order;
use matchengine_raft::order_book::OrderSide;
use matchengine_raft::store::MatchEngineRequest;
use openraft::Config;
use openraft::SnapshotPolicy;
use openraft::type_config::TypeConfigExt;
use serde_json::Value;

use crate::common::TempDir;
use crate::common::TestAddr;

type C = MatchEngineTypeConfig;

const ADDR1: TestAddr = TestAddr::new(21714);
const ADDR2: TestAddr = TestAddr::new(21715);
const ADDR3: TestAddr = TestAddr::new(21716);
const ADDR4: TestAddr = TestAddr::new(21717);

/// Separate ports for the live partition case so the two E02 tests can run
/// concurrently under `--test-threads=4`.
const PARTITION_ADDRS: [TestAddr; 4] = [
    TestAddr::new(21956),
    TestAddr::new(21957),
    TestAddr::new(21958),
    TestAddr::new(21959),
];

fn test_config() -> Config {
    let mut config = default_raft_config();
    config.heartbeat_interval = 200;
    config.election_timeout_min = 500;
    config.election_timeout_max = 1000;
    config.heartbeat_min_interval = None;
    config.snapshot_policy = SnapshotPolicy::Never;
    config
}

async fn start_node(
    id: u64,
    addr: TestAddr,
    storage: &StorageConfig,
) -> anyhow::Result<MatchEngineNode> {
    Ok(build_match_engine_node(id, addr.to_string(), test_config(), storage.clone()).await?)
}

fn client(id: u64, addr: TestAddr) -> MatchEngineClient<C> {
    MatchEngineClient::<C>::new(id, addr.to_string())
}

async fn wait_for_leader(
    clients: &[MatchEngineClient<C>],
    exclude: Option<u64>,
    deadline: Instant,
) -> anyhow::Result<u64> {
    loop {
        for client in clients {
            if let Ok(metrics) = client.metrics().await
                && let Some(leader) = metrics.current_leader
                && Some(leader) != exclude
            {
                return Ok(leader);
            }
        }
        if Instant::now() > deadline {
            anyhow::bail!("no leader elected (excluded {exclude:?})");
        }
        C::sleep(Duration::from_millis(100)).await;
    }
}

/// Waits for all given nodes to report the same, live leader in two samples
/// separated by half a second. A single agreeing sample is not enough: the
/// first post-failover leader can step down before the next write.
async fn wait_for_stable_leader(
    clients: &[MatchEngineClient<C>],
    allowed: std::ops::RangeInclusive<u64>,
    deadline: Instant,
) -> anyhow::Result<u64> {
    let mut previous = None;
    loop {
        let mut leaders = Vec::new();
        for client in clients {
            if let Ok(metrics) = client.metrics().await {
                leaders.push(metrics.current_leader);
            }
        }
        let agreed = leaders.len() == clients.len()
            && leaders.iter().all(|leader| *leader == leaders[0])
            && leaders[0].is_some_and(|id| allowed.contains(&id));
        let leader = leaders[0].unwrap_or(0);
        if agreed && previous == Some(leader) {
            return Ok(leader);
        }
        previous = agreed.then_some(leader);
        anyhow::ensure!(Instant::now() <= deadline, "no stable leader: {leaders:?}");
        C::sleep(Duration::from_millis(500)).await;
    }
}

async fn wait_for_sequence(
    client: &MatchEngineClient<C>,
    expected: &str,
    deadline: Instant,
) -> anyhow::Result<()> {
    loop {
        if let Ok(value) = client.read(&"orderbook_sequence".to_string()).await
            && value == expected
        {
            return Ok(());
        }
        if Instant::now() > deadline {
            anyhow::bail!("node did not reach sequence {expected}");
        }
        C::sleep(Duration::from_millis(100)).await;
    }
}

async fn place_buy(client: &MatchEngineClient<C>, price: f64) {
    client
        .write(&MatchEngineRequest::place(Order::new(
            OrderSide::Buy,
            price,
            1.0,
            0,
        )))
        .await
        .unwrap()
        .unwrap();
}

async fn event_tape(client: &MatchEngineClient<C>) -> Vec<MatchEvent> {
    client
        .events(&EventsRequest {
            limit: Some(1000),
            ..Default::default()
        })
        .await
        .unwrap()
        .unwrap()
        .events
}

async fn orders_json(client: &MatchEngineClient<C>) -> String {
    client.read(&"orderbook_orders".to_string()).await.unwrap()
}

async fn raw_metrics(addr: TestAddr) -> anyhow::Result<Value> {
    let http = reqwest::Client::builder().no_proxy().build()?;
    let response = http.get(format!("http://{addr}/metrics")).send().await?;
    Ok(response.json::<Value>().await?)
}

fn data_index(metrics: &Value, field: &str) -> u64 {
    metrics["Ok"]["data_metrics"][field]["index"]
        .as_u64()
        .unwrap_or(0)
}

/// Like [`wait_for_stable_leader`], but requires the agreed leader to be a
/// different node from the isolated one.
async fn wait_for_stable_leader_not(
    clients: &[MatchEngineClient<C>],
    excluded: u64,
    deadline: Instant,
) -> anyhow::Result<u64> {
    let mut previous = None;
    loop {
        let mut leaders = Vec::new();
        for client in clients {
            if let Ok(metrics) = client.metrics().await {
                leaders.push(metrics.current_leader);
            }
        }
        let agreed = leaders.len() == clients.len()
            && leaders.iter().all(|leader| *leader == leaders[0])
            && leaders[0].is_some_and(|id| id != excluded);
        let leader = leaders[0].unwrap_or(0);
        if agreed && previous == Some(leader) {
            return Ok(leader);
        }
        previous = agreed.then_some(leader);
        anyhow::ensure!(
            Instant::now() <= deadline,
            "no stable leader other than {excluded}: {leaders:?}"
        );
        C::sleep(Duration::from_millis(500)).await;
    }
}

async fn init_voters(http: &reqwest::Client, addrs: &[TestAddr]) -> anyhow::Result<()> {
    let membership: Vec<(u64, String)> = addrs
        .iter()
        .enumerate()
        .map(|(index, addr)| (index as u64 + 1, addr.to_string()))
        .collect();
    let response = http
        .post(format!("{}/init", addrs[0].http_url()))
        .json(&membership)
        .send()
        .await?;
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    anyhow::ensure!(
        status.is_success(),
        "four-voter /init failed: {status} {body}"
    );
    Ok(())
}

#[test]
fn restarted_former_leader_with_stale_log_cannot_disrupt_quorum() {
    C::run(async {
        let temp = TempDir::new("partition-rejoin");
        let storage = StorageConfig::new(temp.path())
            .with_instance_prefix("partition-rejoin")
            .with_snapshot_interval(Duration::ZERO);
        let addrs = [ADDR1, ADDR2, ADDR3, ADDR4];

        let mut nodes = Vec::new();
        for (index, addr) in addrs.iter().enumerate() {
            nodes.push(Some(
                start_node((index + 1) as u64, *addr, &storage)
                    .await
                    .unwrap(),
            ));
        }
        let clients: Vec<MatchEngineClient<C>> = addrs
            .iter()
            .enumerate()
            .map(|(i, addr)| client((i + 1) as u64, *addr))
            .collect();

        let result = std::panic::AssertUnwindSafe(async {
            clients[0].init().await.unwrap().unwrap();
            let deadline = Instant::now() + crate::common::wait_secs(15);
            assert_eq!(1, wait_for_leader(&clients, None, deadline).await.unwrap());
            for id in 2..=4u64 {
                clients[0]
                    .add_learner((id, addrs[(id - 1) as usize].to_string()))
                    .await
                    .unwrap()
                    .unwrap();
            }
            clients[0]
                .change_membership(&BTreeSet::from([1, 2, 3, 4]))
                .await
                .unwrap()
                .unwrap();
            for i in 0..20u64 {
                place_buy(&clients[0], 100.0 - i as f64 * 0.1).await;
            }
            let deadline = Instant::now() + crate::common::wait_secs(15);
            for client in &clients {
                wait_for_sequence(client, "20", deadline).await.unwrap();
            }

            // Stop node 1 (the leader). Its WAL/vote are left untouched on
            // disk: that stale state is exactly what the restart below loads.
            nodes[0].as_ref().unwrap().raft.shutdown().await.unwrap();
            nodes[0].take().unwrap().shutdown().await.unwrap();

            let majority = &clients[1..];
            // Survivors can keep reporting the stale leader id 1 for a while;
            // require all three to agree on a leader that is actually alive.
            let deadline = Instant::now() + crate::common::wait_secs(20);
            wait_for_stable_leader(majority, 2..=4, deadline)
                .await
                .unwrap();
            // The first post-failover leader can step down before these
            // writes land on a slow runner. Use a member-aware client so the
            // write follows whichever survivor is leader at that moment,
            // rather than pinning the id observed by the agreement loop.
            let survivor_client = MatchEngineClient::<C>::with_members(
                addrs[1..]
                    .iter()
                    .enumerate()
                    .map(|(i, addr)| (i as u64 + 2, addr.to_string()))
                    .collect(),
                ClientConfig {
                    timeout: Duration::from_millis(1_000),
                    max_retries: 2,
                    max_forward_retries: 6,
                    ..Default::default()
                },
            );
            for i in 0..20u64 {
                survivor_client
                    .write(&MatchEngineRequest::place(Order::new(
                        OrderSide::Buy,
                        90.0 - i as f64 * 0.1,
                        1.0,
                        0,
                    )))
                    .await
                    .unwrap()
                    .unwrap();
            }
            let deadline = Instant::now() + crate::common::wait_secs(15);
            for client in majority {
                wait_for_sequence(client, "40", deadline).await.unwrap();
            }

            // Re-confirm the leader after the write burst: a second election
            // between the initial agreement and here would make the term
            // comparison below meaningless.
            let deadline = Instant::now() + crate::common::wait_secs(20);
            let healthy = wait_for_stable_leader(majority, 2..=4, deadline)
                .await
                .unwrap();
            let healthy_client = &clients[(healthy - 1) as usize];

            // Capture the term *before* node 1 returns. PreVote means the
            // rejoin must not bump it even though node 1 carries an older vote
            // and a shorter log.
            let term_before = healthy_client.metrics().await?.current_term;
            let applied_before = data_index(
                &raw_metrics(addrs[(healthy - 1) as usize]).await?,
                "last_applied",
            );
            let baseline_tape = event_tape(healthy_client).await;
            let baseline_orders = orders_json(healthy_client).await;

            // Restart the stale former leader on its original storage/id/addr.
            nodes[0] = Some(start_node(1, ADDR1, &storage).await.unwrap());

            // Give the rejoined node ample time to campaign if PreVote were
            // broken, then pin the term and the single-leader invariant.
            C::sleep(Duration::from_secs(15)).await;

            let deadline = Instant::now() + crate::common::wait_secs(10);
            let mut agreed_leader = None;
            while Instant::now() <= deadline {
                let mut leaders = Vec::new();
                for client in &clients {
                    if let Ok(metrics) = client.metrics().await {
                        leaders.push(metrics.current_leader);
                    }
                }
                if leaders.len() == clients.len()
                    && leaders.iter().all(|leader| *leader == leaders[0])
                    && let Some(leader) = leaders[0]
                {
                    agreed_leader = Some(leader);
                    break;
                }
                C::sleep(Duration::from_millis(100)).await;
            }
            let agreed_leader = agreed_leader.expect("cluster did not converge on one leader");
            assert_eq!(
                healthy, agreed_leader,
                "healthy leader was deposed by the rejoin"
            );

            let term_after = healthy_client.metrics().await?.current_term;
            assert_eq!(
                term_before, term_after,
                "stale node rejoined with a higher term (PreVote proof failed)"
            );

            // Node 1 is a follower, not a leader with a divergent log.
            let rejoined_metrics = clients[0].metrics().await?;
            assert_eq!(
                Some(healthy),
                rejoined_metrics.current_leader,
                "rejoined node does not follow the healthy leader"
            );
            let rejoined_metrics = raw_metrics(ADDR1).await?;
            assert!(
                data_index(&rejoined_metrics, "last_applied") >= applied_before,
                "rejoined node's applied index regressed below the pre-rejoin frontier"
            );

            let deadline = Instant::now() + crate::common::wait_secs(20);
            for client in &clients {
                wait_for_sequence(client, "40", deadline).await.unwrap();
            }
            for client in &clients {
                assert_eq!(baseline_tape, event_tape(client).await);
                assert_eq!(baseline_orders, orders_json(client).await);
            }

            // A new write commits to 41 on every node. Use the member-aware
            // client again in case leadership moved during the observation.
            let response = survivor_client
                .write(&MatchEngineRequest::place(Order::new(
                    OrderSide::Buy,
                    80.0,
                    1.0,
                    0,
                )))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(Some(40), response.data.sequence);
            let deadline = Instant::now() + crate::common::wait_secs(15);
            for client in &clients {
                wait_for_sequence(client, "41", deadline).await.unwrap();
            }
            let tape = event_tape(&clients[0]).await;
            assert_eq!(tape.len(), 41);
            for client in &clients {
                assert_eq!(tape, event_tape(client).await);
            }

            Ok::<(), anyhow::Error>(())
        })
        .catch_unwind()
        .await;

        for node in nodes.into_iter().flatten() {
            if let Err(error) = node.shutdown().await {
                eprintln!("node shutdown failed: {error}");
            }
        }
        match result {
            Ok(Ok(())) => {}
            Ok(Err(error)) => panic!("test failed: {error:?}"),
            Err(panic) => std::panic::resume_unwind(panic),
        }
    });
}

/// RAFT-E02 live-partition fidelity (debug-only hook): isolate the running
/// leader from the other three voters without stopping its process. The
/// majority elects a new leader, commits more orders, and the isolated leader
/// neither advances its applied state nor acknowledges a local write. Healing
/// the transport rejoins it under the majority's term without a term bump
/// (PreVote), and its uncommitted tail is replaced by the quorum history.
#[cfg(debug_assertions)]
#[test]
fn live_partitioned_leader_heals_without_a_term_bump_and_loses_uncommitted_write() {
    C::run(async {
        let temp = TempDir::new("partition-live");
        let storage = StorageConfig::new(temp.path())
            .with_instance_prefix("partition-live")
            .with_wal_fsync(None)
            .with_snapshot_interval(Duration::ZERO);
        let mut nodes: Vec<Option<MatchEngineNode>> = Vec::new();
        for (index, addr) in PARTITION_ADDRS.iter().enumerate() {
            nodes.push(Some(
                start_node((index + 1) as u64, *addr, &storage)
                    .await
                    .unwrap(),
            ));
        }
        let clients: Vec<MatchEngineClient<C>> = PARTITION_ADDRS
            .iter()
            .enumerate()
            .map(|(index, addr)| client((index + 1) as u64, *addr))
            .collect();
        let members: Vec<(u64, String)> = PARTITION_ADDRS
            .iter()
            .enumerate()
            .map(|(index, addr)| ((index + 1) as u64, addr.to_string()))
            .collect();

        let result = std::panic::AssertUnwindSafe(async {
            let http = reqwest::Client::builder().no_proxy().build()?;
            init_voters(&http, &PARTITION_ADDRS).await?;
            let deadline = Instant::now() + crate::common::wait_secs(20);
            let initial_leader = wait_for_stable_leader(&clients, 1..=4, deadline).await?;

            let member_client = MatchEngineClient::<C>::with_members(
                members.clone(),
                ClientConfig {
                    timeout: Duration::from_millis(1_500),
                    max_retries: 2,
                    max_forward_retries: 6,
                    ..Default::default()
                },
            );
            for i in 0..20u64 {
                member_client
                    .write(&MatchEngineRequest::place(Order::new(
                        OrderSide::Buy,
                        100.0 - i as f64 * 0.1,
                        1.0,
                        0,
                    )))
                    .await??;
            }
            let deadline = Instant::now() + crate::common::wait_secs(15);
            for client in &clients {
                wait_for_sequence(client, "20", deadline).await?;
            }

            let deadline = Instant::now() + crate::common::wait_secs(20);
            let leader = wait_for_stable_leader(&clients, 1..=4, deadline).await?;
            assert_eq!(initial_leader, leader, "leader changed before the partition");
            let old_term = clients[(leader - 1) as usize].metrics().await?.current_term;
            let old_leader_client = &clients[(leader - 1) as usize];
            let baseline_orders = orders_json(old_leader_client).await;

            println!("E02: partitioning live leader {leader} at term {old_term}");
            let partitioned = nodes[(leader - 1) as usize].as_ref().unwrap();
            partitioned.partition_raft();
            assert!(partitioned.is_raft_partitioned());

            let majority: Vec<MatchEngineClient<C>> = PARTITION_ADDRS
                .iter()
                .enumerate()
                .filter(|(index, _)| (*index + 1) as u64 != leader)
                .map(|(index, addr)| client((index + 1) as u64, *addr))
                .collect();
            let deadline = Instant::now() + crate::common::wait_secs(20);
            let new_leader = wait_for_stable_leader_not(&majority, leader, deadline).await?;
            let new_term = clients[(new_leader - 1) as usize].metrics().await?.current_term;
            assert!(
                new_term > old_term,
                "majority did not elect a higher-term leader: old {old_term}, new {new_term}"
            );
            println!("E02: majority elected leader {new_leader} at term {new_term}");

            let majority_members: Vec<(u64, String)> = PARTITION_ADDRS
                .iter()
                .enumerate()
                .filter(|(index, _)| (*index + 1) as u64 != leader)
                .map(|(index, addr)| ((index + 1) as u64, addr.to_string()))
                .collect();
            let majority_client = MatchEngineClient::<C>::with_members(
                majority_members,
                ClientConfig {
                    timeout: Duration::from_millis(1_500),
                    max_retries: 2,
                    max_forward_retries: 6,
                    ..Default::default()
                },
            );
            for i in 0..10u64 {
                majority_client
                    .write(&MatchEngineRequest::place(Order::new(
                        OrderSide::Buy,
                        90.0 - i as f64 * 0.1,
                        1.0,
                        0,
                    )))
                    .await??;
            }
            let deadline = Instant::now() + crate::common::wait_secs(15);
            for client in &majority {
                wait_for_sequence(client, "30", deadline).await?;
            }

            // The isolated old leader kept serving local reads but cannot
            // commit the majority's new entries.
            let old_sequence = old_leader_client
                .read(&"orderbook_sequence".to_string())
                .await?;
            assert_eq!(
                "20", old_sequence,
                "isolated old leader applied entries without a quorum"
            );
            assert_eq!(
                baseline_orders,
                orders_json(old_leader_client).await,
                "isolated old leader's local book changed without a quorum"
            );

            // A write sent directly to the isolated leader must not be acked.
            let isolated = MatchEngineClient::<C>::with_config(
                leader,
                PARTITION_ADDRS[(leader - 1) as usize].to_string(),
                ClientConfig {
                    timeout: Duration::from_millis(500),
                    max_retries: 0,
                    max_forward_retries: 0,
                    ..Default::default()
                },
            );
            let rejected = tokio::time::timeout(
                crate::common::wait_secs(5),
                isolated.write(&MatchEngineRequest::place(Order::new(
                    OrderSide::Buy,
                    42.0,
                    1.0,
                    0,
                ))),
            )
            .await;
            match rejected {
                Ok(Ok(Ok(response))) => {
                    panic!("isolated old leader acknowledged a write: {response:?}")
                }
                Ok(Ok(Err(error))) => println!("E02: isolated old leader rejected write: {error}"),
                Ok(Err(error)) => println!("E02: isolated old leader transport error: {error}"),
                Err(_) => println!("E02: isolated old leader write timed out as expected"),
            }
            C::sleep(Duration::from_millis(300)).await;
            assert_eq!(
                "20",
                old_leader_client
                    .read(&"orderbook_sequence".to_string())
                    .await?,
                "uncommitted write advanced the isolated leader's applied state"
            );
            assert_eq!(
                baseline_orders,
                orders_json(old_leader_client).await,
                "uncommitted write changed the isolated leader's local book"
            );

            // Stabilize the healthy leader before healing and pin its term.
            let deadline = Instant::now() + crate::common::wait_secs(20);
            let healthy = wait_for_stable_leader(&majority, 1..=4, deadline).await?;
            assert_ne!(leader, healthy);
            let term_before_heal = clients[(healthy - 1) as usize]
                .metrics()
                .await?
                .current_term;
            nodes[(leader - 1) as usize].as_ref().unwrap().heal_raft();
            assert!(
                !nodes[(leader - 1) as usize]
                    .as_ref()
                    .unwrap()
                    .is_raft_partitioned()
            );

            let deadline = Instant::now() + crate::common::wait_secs(20);
            let agreed = wait_for_stable_leader(&clients, 1..=4, deadline).await?;
            assert_eq!(
                healthy, agreed,
                "healed node deposed the healthy majority leader"
            );
            // Give the healed node time to campaign if PreVote were broken.
            C::sleep(Duration::from_secs(2)).await;
            let term_after_heal = clients[(healthy - 1) as usize]
                .metrics()
                .await?
                .current_term;
            assert_eq!(
                term_before_heal, term_after_heal,
                "healed node bumped the term (PreVote proof failed)"
            );

            let deadline = Instant::now() + crate::common::wait_secs(20);
            for client in &clients {
                wait_for_sequence(client, "30", deadline).await?;
            }
            let tape = event_tape(&clients[(healthy - 1) as usize]).await;
            assert_eq!(30, tape.len(), "healed history lost or duplicated events");
            let orders = orders_json(&clients[(healthy - 1) as usize]).await;
            for client in &clients {
                assert_eq!(tape, event_tape(client).await, "event tapes diverged");
                assert_eq!(orders, orders_json(client).await, "order books diverged");
            }
            let healed_metrics = clients[(leader - 1) as usize].metrics().await?;
            assert_eq!(
                Some(healthy),
                healed_metrics.current_leader,
                "healed node did not follow the majority leader"
            );
            // A normal post-heal write commits once on all four nodes.
            let response = member_client
                .write(&MatchEngineRequest::place(Order::new(
                    OrderSide::Buy,
                    67.0,
                    1.0,
                    0,
                )))
                .await??;
            assert_eq!(Some(30), response.data.sequence);
            let deadline = Instant::now() + crate::common::wait_secs(15);
            for client in &clients {
                wait_for_sequence(client, "31", deadline).await?;
            }
            let tape = event_tape(&clients[(healthy - 1) as usize]).await;
            assert_eq!(31, tape.len());
            for client in &clients {
                assert_eq!(tape, event_tape(client).await, "post-heal tapes diverged");
            }
            println!(
                "E02: live partition healed on leader {healthy}, term {term_after_heal} stable, sequence 31 identical on all four"
            );
            Ok::<(), anyhow::Error>(())
        })
        .catch_unwind()
        .await;

        for node in nodes.into_iter().flatten() {
            if let Err(error) = node.shutdown().await {
                eprintln!("node shutdown failed: {error}");
            }
        }
        match result {
            Ok(Ok(())) => {}
            Ok(Err(error)) => panic!("test failed: {error:?}"),
            Err(panic) => std::panic::resume_unwind(panic),
        }
    });
}
