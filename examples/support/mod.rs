//! Shared parts of the `fleet` and `cluster` examples.
//!
//! Each example is one binary with three roles. The `EXAMPLE_ROLE`
//! environment variable picks the role:
//!
//! - empty: the driver. It starts the other roles as child processes,
//!   sends traffic, checks the result and exits `0` or `1`.
//! - `gateway`: an Autumn app with the Pingora plugin. All proxy settings
//!   come from `AUTUMN_PINGORA__*` variables, as in production.
//! - `node`: the example's own Autumn instance.
//!
//! Child processes get ports that the driver picks, so two runs (or CI
//! jobs) on one host do not collide.

#![allow(dead_code, clippy::missing_panics_doc, clippy::missing_errors_doc)]

use std::collections::BTreeMap;
use std::future::Future;
use std::net::SocketAddr;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use autumn_plugin_pingora::PingoraPlugin;

/// The environment variable that picks the role.
pub const ROLE: &str = "EXAMPLE_ROLE";

/// The role of this process.
#[must_use]
pub fn role() -> String {
    std::env::var(ROLE).unwrap_or_default()
}

/// The gateway's own Autumn route.
#[autumn_web::get("/")]
async fn gateway_index() -> &'static str {
    "gateway\n"
}

/// Run the gateway role: an Autumn app with a Pingora proxy in front of
/// the nodes. The driver passes the routes in `AUTUMN_PINGORA__ROUTES`.
pub async fn run_gateway() {
    Box::pin(
        autumn_web::app()
            .routes(autumn_web::routes![gateway_index])
            .plugin(PingoraPlugin::new().public())
            .run(),
    )
    .await;
}

/// A free local port. The listener closes before the child binds it.
pub fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .map_or_else(
            |error| fail(&format!("no free port: {error}")),
            |addr| addr.port(),
        )
}

/// Print `message` and exit with code 1. `exit` runs no drops: drop
/// every [`Proc`] first.
pub fn fail(message: &str) -> ! {
    eprintln!("\nFAILED: {message}");
    std::process::exit(1);
}

/// A child process of this example. Dropping it kills the child.
pub struct Proc {
    /// A short name for the log.
    pub name: String,
    child: Child,
}

impl Proc {
    /// Start this binary in `role`, with `env`.
    pub fn spawn(name: &str, role: &str, env: &[(&str, String)]) -> Self {
        let exe =
            std::env::current_exe().unwrap_or_else(|error| fail(&format!("current_exe: {error}")));
        let mut command = Command::new(exe);
        command
            .env(ROLE, role)
            // Quiet logs. Set `EXAMPLE_LOG=info` to see the children.
            .env(
                "AUTUMN_LOG__LEVEL",
                std::env::var("EXAMPLE_LOG").unwrap_or_else(|_| "warn".to_owned()),
            );
        for (key, value) in env {
            command.env(key, value);
        }
        let child = command
            .spawn()
            .unwrap_or_else(|error| fail(&format!("cannot start {name}: {error}")));
        Self {
            name: name.to_owned(),
            child,
        }
    }

    /// Send SIGTERM, as an orchestrator does at a deploy or a scale-down.
    pub fn terminate(&self) {
        let status = Command::new("kill")
            .args(["-TERM", &self.child.id().to_string()])
            .status();
        if !status.is_ok_and(|s| s.success()) {
            fail(&format!("cannot send SIGTERM to {}", self.name));
        }
    }

    /// Wait up to `limit` for the child to exit. `true` when it exited.
    pub async fn exited(&mut self, limit: Duration) -> bool {
        let start = Instant::now();
        while start.elapsed() < limit {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        false
    }
}

impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// An HTTP client that does not keep connections, so each request shows
/// the current pool.
pub fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .pool_max_idle_per_host(0)
        .build()
        .unwrap_or_else(|error| fail(&format!("client: {error}")))
}

/// Retry `probe` until it gives `true` or `limit` passes.
pub async fn eventually<F, Fut>(limit: Duration, mut probe: F) -> bool
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let start = Instant::now();
    while start.elapsed() < limit {
        if probe().await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

/// The gateway's processes and addresses.
pub struct Gateway {
    /// The proxy listener.
    pub proxy: SocketAddr,
    /// The gateway's Autumn app (actuator, metrics).
    pub app: SocketAddr,
    /// The process.
    pub proc: Proc,
}

impl Gateway {
    /// Start a gateway with one route `app` to `upstreams` that checks
    /// `GET /ready`.
    pub fn start(upstreams: &[SocketAddr]) -> Self {
        let proxy = SocketAddr::from(([127, 0, 0, 1], free_port()));
        let app = SocketAddr::from(([127, 0, 0, 1], free_port()));
        let list = upstreams
            .iter()
            .map(|addr| format!("\"{addr}\""))
            .collect::<Vec<_>>()
            .join(", ");
        let routes =
            format!(r#"[{{ name = "app", upstreams = [{list}], health_check_path = "/ready" }}]"#);
        let proc = Proc::spawn(
            "gateway",
            "gateway",
            &[
                ("AUTUMN_SERVER__PORT", app.port().to_string()),
                ("AUTUMN_SERVER__SHUTDOWN_TIMEOUT_SECS", "5".to_owned()),
                ("AUTUMN_PINGORA__SHUTDOWN_GRACE_MS", "3000".to_owned()),
                ("AUTUMN_PINGORA__BIND", proxy.to_string()),
                ("AUTUMN_PINGORA__FALLBACK", "none".to_owned()),
                ("AUTUMN_PINGORA__HEALTH_CHECK_INTERVAL_MS", "200".to_owned()),
                ("AUTUMN_PINGORA__HEALTH_CHECK_TIMEOUT_MS", "500".to_owned()),
                ("AUTUMN_PINGORA__ROUTES", routes),
            ],
        );
        Self { proxy, app, proc }
    }

    /// A URL on the proxy.
    #[must_use]
    pub fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.proxy)
    }

    /// `pingora_proxy_upstreams_healthy{route="app"}` from the gateway's
    /// Prometheus endpoint.
    pub async fn healthy(&self, client: &reqwest::Client) -> Option<usize> {
        let text = client
            .get(format!("http://{}/actuator/prometheus", self.app))
            .send()
            .await
            .ok()?
            .text()
            .await
            .ok()?;
        text.lines()
            .find_map(|line| line.strip_prefix(r#"pingora_proxy_upstreams_healthy{route="app"} "#))
            .and_then(|value| value.trim().parse().ok())
    }

    /// Wait until `want` upstreams are healthy.
    pub async fn wait_healthy(&self, client: &reqwest::Client, want: usize) -> bool {
        eventually(Duration::from_secs(30), || async {
            self.healthy(client).await == Some(want)
        })
        .await
    }
}

/// Print one step of the driver.
pub fn step(text: &str) {
    println!("==> {text}");
}

/// Print a count per node.
pub fn show(counts: &BTreeMap<String, usize>) {
    for (node, count) in counts {
        println!("    {node:<8} {count:>4}");
    }
}

/// Turn `false` into an error with `message`.
pub fn ensure(ok: bool, message: impl Into<String>) -> Result<(), String> {
    if ok { Ok(()) } else { Err(message.into()) }
}

/// Exit `0` on `Ok`, or print the error and exit `1`. The driver's
/// processes are already dropped (and killed) when this runs.
pub fn finish(result: Result<(), String>) {
    match result {
        Ok(()) => println!("\nPASSED"),
        Err(message) => fail(&message),
    }
}
