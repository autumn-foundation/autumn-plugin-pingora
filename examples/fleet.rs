//! A fleet of Autumn instances behind the Pingora gateway: a rolling
//! drain with zero failed requests.
//!
//! ```text
//! cargo run --example fleet
//! ```
//!
//! The example starts three Autumn instances (`node-a` to `node-c`) and a
//! gateway, each as its own process. The gateway checks `GET /ready` on
//! each node, as Autumn's fleet guide asks of a load balancer. Then:
//!
//! 1. Traffic spreads over the three nodes.
//! 2. `node-b` gets SIGTERM while traffic runs. Autumn answers 503 on
//!    `/ready` at once, waits `prestop_grace_secs`, then closes. The
//!    gateway sees the 503 and stops sending to `node-b` before it closes.
//!    No request fails.
//! 3. `node-b` starts again. It joins after it passes a check.
//!
//! The example exits `0` when every step passes, so CI runs it. Set
//! `EXAMPLE_LOG=info` to see the logs of the child processes.

mod support;

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use support::{Gateway, Proc, ensure, step};

/// The node's name, from `NODE_NAME`.
#[autumn_web::get("/")]
async fn whoami() -> String {
    std::env::var("NODE_NAME").unwrap_or_default()
}

/// Start the Autumn instance `name` on `addr`.
fn start_node(name: &str, addr: SocketAddr) -> Proc {
    Proc::spawn(
        name,
        "node",
        &[
            ("NODE_NAME", name.to_owned()),
            ("AUTUMN_SERVER__PORT", addr.port().to_string()),
            // Dev sets 0. The gateway needs time to see `/ready` = 503:
            // one check interval (200 ms) and some room.
            (
                "AUTUMN_SERVER__PRESTOP_GRACE_SECS",
                PRESTOP_GRACE.as_secs().to_string(),
            ),
            ("AUTUMN_SERVER__SHUTDOWN_TIMEOUT_SECS", "3".to_owned()),
        ],
    )
}

/// Send `n` requests through the gateway. Count the answers per node.
async fn spread(
    client: &reqwest::Client,
    gateway: &Gateway,
    n: usize,
) -> Result<BTreeMap<String, usize>, String> {
    let mut counts = BTreeMap::new();
    for _ in 0..n {
        let response = client
            .get(gateway.url("/"))
            .send()
            .await
            .map_err(|e| format!("request failed: {e}"))?;
        ensure(
            response.status().is_success(),
            format!("status {}", response.status()),
        )?;
        let node = response.text().await.map_err(|e| e.to_string())?;
        *counts.entry(node).or_insert(0) += 1;
    }
    Ok(counts)
}

/// Time from SIGTERM to the end of the prestop grace.
const PRESTOP_GRACE: Duration = Duration::from_secs(2);

/// The result of the traffic that runs during the drain.
#[derive(Default)]
struct Load {
    ok: usize,
    failed: Vec<String>,
    by_node: BTreeMap<String, usize>,
    /// When each node answered last.
    last: BTreeMap<String, Instant>,
}

/// Send requests one after another until `stop`.
async fn load(client: reqwest::Client, url: String, stop: Arc<AtomicBool>) -> Load {
    let mut load = Load::default();
    while !stop.load(Ordering::SeqCst) {
        match client.get(&url).send().await {
            Ok(response) if response.status().is_success() => {
                load.ok += 1;
                let node = response.text().await.unwrap_or_default();
                *load.by_node.entry(node.clone()).or_insert(0) += 1;
                load.last.insert(node, Instant::now());
            }
            Ok(response) => load.failed.push(format!("status {}", response.status())),
            Err(error) => load.failed.push(error.to_string()),
        }
    }
    load
}

async fn drive() -> Result<(), String> {
    let client = support::client();
    let names = ["node-a", "node-b", "node-c"];
    let addrs: Vec<SocketAddr> = names
        .iter()
        .map(|_| SocketAddr::from(([127, 0, 0, 1], support::free_port())))
        .collect();

    step("start three Autumn instances and the gateway");
    let mut nodes: Vec<Proc> = names
        .iter()
        .zip(&addrs)
        .map(|(name, addr)| start_node(name, *addr))
        .collect();
    let gateway = Gateway::start(&addrs);
    ensure(
        gateway.wait_healthy(&client, 3).await,
        "the gateway did not see three ready nodes",
    )?;
    println!(
        "    gateway on http://{}, all three nodes ready",
        gateway.proxy
    );

    step("30 requests spread over the fleet (round robin)");
    let counts = spread(&client, &gateway, 30).await?;
    support::show(&counts);
    ensure(
        counts.len() == 3 && counts.values().all(|&n| n == 10),
        format!("want 10 per node, have {counts:?}"),
    )?;

    step("SIGTERM node-b while traffic runs");
    let stop = Arc::new(AtomicBool::new(false));
    let traffic = tokio::spawn(load(client.clone(), gateway.url("/"), stop.clone()));
    tokio::time::sleep(Duration::from_millis(500)).await;
    let sigterm = Instant::now();
    nodes[1].terminate();
    ensure(
        gateway.wait_healthy(&client, 2).await,
        "the gateway kept node-b after its /ready went to 503",
    )?;
    println!("    the gateway removed node-b (its /ready answers 503)");
    ensure(
        nodes[1].exited(Duration::from_secs(15)).await,
        "node-b did not exit",
    )?;
    println!("    node-b drained and exited");
    tokio::time::sleep(Duration::from_millis(500)).await;
    stop.store(true, Ordering::SeqCst);
    let load = traffic.await.map_err(|e| e.to_string())?;
    support::show(&load.by_node);
    println!("    {} requests, {} failed", load.ok, load.failed.len());
    ensure(
        load.failed.is_empty(),
        format!("requests failed during the drain: {:?}", load.failed),
    )?;
    ensure(load.ok > 0, "no traffic ran during the drain")?;
    // The point of `/ready` checks: node-b leaves the pool while it still
    // serves, not when its listener closes. A TCP check keeps it for the
    // whole grace.
    let last_b = load
        .last
        .get("node-b")
        .map_or(Duration::ZERO, |at| at.saturating_duration_since(sigterm));
    println!(
        "    node-b got its last request {} ms after SIGTERM; its listener closed after {} ms",
        last_b.as_millis(),
        PRESTOP_GRACE.as_millis()
    );
    ensure(
        last_b < PRESTOP_GRACE / 2,
        "node-b got traffic for most of its prestop grace",
    )?;

    step("restart node-b: it joins after it passes a check");
    nodes[1] = start_node("node-b", addrs[1]);
    ensure(
        gateway.wait_healthy(&client, 3).await,
        "node-b did not join again",
    )?;
    let counts = spread(&client, &gateway, 30).await?;
    support::show(&counts);
    ensure(
        counts.get("node-b") == Some(&10),
        format!("want 10 on node-b, have {counts:?}"),
    )?;
    Ok(())
}

#[autumn_web::main]
async fn main() {
    match support::role().as_str() {
        "gateway" => support::run_gateway().await,
        "node" => {
            Box::pin(autumn_web::app().routes(autumn_web::routes![whoami]).run()).await;
        }
        _ => support::finish(drive().await),
    }
}
