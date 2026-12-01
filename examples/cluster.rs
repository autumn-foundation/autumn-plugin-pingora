//! An Autumn cluster behind the Pingora gateway: one counter, many nodes.
//!
//! ```text
//! cargo run --example cluster
//! ```
//!
//! The example starts three Autumn nodes with embedded clustering
//! (`[cluster]`, gossip with HMAC frames) and a gateway in front of them.
//! Each node counts hits in a cluster-wide counter. The gateway spreads
//! the hits, and the cluster sums them. Then:
//!
//! 1. The nodes find each other: each one sees three members.
//! 2. 30 hits go through the gateway. Each node serves some of them.
//!    Every node then reports 30.
//! 3. `node-c` gets SIGTERM. The gateway removes it (`/ready` = 503), and
//!    the cluster removes it (it sends a leave). The total stays 30.
//! 4. 10 more hits go to the two nodes that are left. Both report 40.
//!
//! The example exits `0` when every step passes, so CI runs it. Set
//! `EXAMPLE_LOG=info` to see the logs of the child processes.

mod support;

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::time::Duration;

use autumn_web::cluster::ClusterHandle;
use autumn_web::extract::State;
use autumn_web::prelude::*;
use serde_json::{Value, json};
use support::{Gateway, Proc, ensure, eventually, step};

/// The shared secret. Use a real secret from the environment in
/// production.
const SECRET: &str = "example-only-cluster-secret-0123456789";

/// The counter name.
const HITS: &str = "hits";

fn handle_of(state: &AppState) -> AutumnResult<std::sync::Arc<ClusterHandle>> {
    state
        .extension::<ClusterHandle>()
        .ok_or_else(|| AutumnError::internal_server_error_msg("cluster is not enabled"))
}

fn report(cluster: &ClusterHandle) -> Json<Value> {
    Json(json!({
        "node": cluster.node_id(),
        "members": cluster.members().len(),
        "hits": cluster.counter(HITS).get(),
    }))
}

/// Count one hit, cluster-wide.
#[post("/hits")]
async fn hit(State(state): State<AppState>) -> AutumnResult<Json<Value>> {
    let cluster = handle_of(&state)?;
    cluster.counter(HITS).increment();
    Ok(report(&cluster))
}

/// This node's view: its members and the total.
#[get("/hits")]
async fn hits(State(state): State<AppState>) -> AutumnResult<Json<Value>> {
    let cluster = handle_of(&state)?;
    Ok(report(&cluster))
}

/// A node: its HTTP address and its cluster address.
struct Node {
    name: &'static str,
    http: SocketAddr,
    gossip: SocketAddr,
}

fn start_node(node: &Node, seed: SocketAddr) -> Proc {
    Proc::spawn(
        node.name,
        "node",
        &[
            ("AUTUMN_SERVER__PORT", node.http.port().to_string()),
            ("AUTUMN_SERVER__PRESTOP_GRACE_SECS", "1".to_owned()),
            ("AUTUMN_SERVER__SHUTDOWN_TIMEOUT_SECS", "3".to_owned()),
            ("AUTUMN_CLUSTER__ENABLED", "true".to_owned()),
            ("AUTUMN_CLUSTER__SECRET", SECRET.to_owned()),
            ("AUTUMN_CLUSTER__NODE_ID", node.name.to_owned()),
            ("AUTUMN_CLUSTER__BIND_ADDR", node.gossip.to_string()),
            ("AUTUMN_CLUSTER__SEED_PEERS", seed.to_string()),
            ("AUTUMN_CLUSTER__PUSH_INTERVAL_MS", "100".to_owned()),
            ("AUTUMN_CLUSTER__SUSPICION_TIMEOUT_MS", "1000".to_owned()),
        ],
    )
}

/// A node's own view, read from the node, not through the gateway.
async fn view(client: &reqwest::Client, node: &Node) -> Option<Value> {
    client
        .get(format!("http://{}/hits", node.http))
        .send()
        .await
        .ok()?
        .text()
        .await
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
}

/// Wait until each of `nodes` reports `members` and `hits`.
async fn converge(client: &reqwest::Client, nodes: &[&Node], members: u64, hits: u64) -> bool {
    eventually(Duration::from_secs(30), || async {
        for node in nodes {
            let Some(view) = view(client, node).await else {
                return false;
            };
            if view["members"] != members || view["hits"] != hits {
                return false;
            }
        }
        true
    })
    .await
}

/// Send `n` hits through the gateway. Count the serving node of each.
async fn send_hits(
    client: &reqwest::Client,
    gateway: &Gateway,
    n: usize,
) -> Result<BTreeMap<String, usize>, String> {
    let mut served = BTreeMap::new();
    for _ in 0..n {
        let text = client
            .post(gateway.url("/hits"))
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|e| format!("hit failed: {e}"))?
            .text()
            .await
            .map_err(|e| e.to_string())?;
        let body: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        let node = body["node"].as_str().unwrap_or_default().to_owned();
        *served.entry(node).or_insert(0) += 1;
    }
    Ok(served)
}

async fn print_views(client: &reqwest::Client, nodes: &[&Node]) {
    for node in nodes {
        if let Some(view) = view(client, node).await {
            println!(
                "    {:<8} members {}  hits {}",
                node.name, view["members"], view["hits"]
            );
        }
    }
}

async fn drive() -> Result<(), String> {
    let client = support::client();
    let local = |port| SocketAddr::from(([127, 0, 0, 1], port));
    let nodes: Vec<Node> = ["node-a", "node-b", "node-c"]
        .into_iter()
        .map(|name| Node {
            name,
            http: local(support::free_port()),
            gossip: local(support::free_port()),
        })
        .collect();

    step("start three Autumn cluster nodes and the gateway");
    // Each node seeds from node-a. node-a seeds from node-b. One
    // direction is enough; both make start-up quicker.
    let mut procs: Vec<Proc> = nodes
        .iter()
        .map(|node| {
            let seed = if node.name == "node-a" {
                nodes[1].gossip
            } else {
                nodes[0].gossip
            };
            start_node(node, seed)
        })
        .collect();
    let gateway = Gateway::start(&nodes.iter().map(|n| n.http).collect::<Vec<_>>());
    ensure(
        gateway.wait_healthy(&client, 3).await,
        "the gateway did not see three ready nodes",
    )?;
    let all: Vec<&Node> = nodes.iter().collect();
    ensure(
        converge(&client, &all, 3, 0).await,
        "the nodes did not find each other",
    )?;
    print_views(&client, &all).await;

    step("30 hits through the gateway");
    let served = send_hits(&client, &gateway, 30).await?;
    for (node, count) in &served {
        println!("    {node:<8} served {count}");
    }
    ensure(
        served.len() == 3,
        format!("want 3 serving nodes, have {served:?}"),
    )?;
    ensure(
        converge(&client, &all, 3, 30).await,
        "the nodes did not agree on 30 hits",
    )?;
    println!("    every node counts 30:");
    print_views(&client, &all).await;

    step("SIGTERM node-c");
    procs[2].terminate();
    ensure(
        gateway.wait_healthy(&client, 2).await,
        "the gateway kept node-c",
    )?;
    ensure(
        procs[2].exited(Duration::from_secs(15)).await,
        "node-c did not exit",
    )?;
    let left: Vec<&Node> = nodes.iter().take(2).collect();
    ensure(
        converge(&client, &left, 2, 30).await,
        "the cluster did not drop node-c, or lost hits",
    )?;
    println!("    the gateway and the cluster removed node-c; the total stays:");
    print_views(&client, &left).await;

    step("10 more hits go to the two nodes that are left");
    let served = send_hits(&client, &gateway, 10).await?;
    ensure(
        !served.contains_key("node-c"),
        format!("node-c served a hit after it left: {served:?}"),
    )?;
    ensure(
        converge(&client, &left, 2, 40).await,
        "the nodes did not agree on 40 hits",
    )?;
    print_views(&client, &left).await;
    Ok(())
}

#[autumn_web::main]
async fn main() {
    match support::role().as_str() {
        "gateway" => support::run_gateway().await,
        "node" => {
            Box::pin(
                autumn_web::app()
                    .routes(autumn_web::routes![hit, hits])
                    .run(),
            )
            .await;
        }
        _ => support::finish(drive().await),
    }
}
