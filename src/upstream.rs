//! Upstream pools: discovery, selection and health checks (ADR 0005).

use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::{Hash, Hasher};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::future::BoxFuture;
use pingora_load_balancing::discovery::ServiceDiscovery;
use pingora_load_balancing::health_check::{HealthCheck, HttpHealthCheck, TcpHealthCheck};
use pingora_load_balancing::selection::{BackendIter, BackendSelection, Consistent, RoundRobin};
use pingora_load_balancing::{Backend, Backends, LoadBalancer};

use crate::config::{PingoraConfig, Route, Selection};
use crate::error::PingoraError;

/// Most candidates a selection looks at.
const MAX_ITERATIONS: usize = 256;

/// Resolves one configured upstream (`host:port`) to addresses. This is
/// the discovery seam: DNS today, other membership sources later.
pub type Resolver =
    Arc<dyn Fn(String) -> BoxFuture<'static, std::io::Result<Vec<SocketAddr>>> + Send + Sync>;

/// The system resolver.
pub fn dns() -> Resolver {
    Arc::new(|name| Box::pin(async move { Ok(tokio::net::lookup_host(name).await?.collect()) }))
}

/// Settings that all pools share.
#[derive(Debug, Clone, Copy)]
pub struct PoolOptions {
    /// Health check timeout.
    pub check_timeout: Duration,
    /// Passed checks in a row to become healthy.
    pub healthy_threshold: usize,
    /// Failed checks in a row to become unhealthy.
    pub unhealthy_threshold: usize,
    /// Health checks run. When `false`, new addresses get traffic at once.
    pub checks: bool,
}

impl PoolOptions {
    /// The options in `config`.
    pub const fn from_config(config: &PingoraConfig) -> Self {
        Self {
            check_timeout: config.health_check_timeout(),
            healthy_threshold: config.healthy_threshold,
            unhealthy_threshold: config.unhealthy_threshold,
            checks: config.health_check_interval_ms > 0,
        }
    }
}

enum Balancer {
    RoundRobin(LoadBalancer<RoundRobin>),
    Consistent(LoadBalancer<Consistent>),
}

/// Run `$body` with `$lb` bound to the inner `LoadBalancer`.
macro_rules! with_lb {
    ($balancer:expr, $lb:ident => $body:expr) => {
        match $balancer {
            Balancer::RoundRobin($lb) => $body,
            Balancer::Consistent($lb) => $body,
        }
    };
}

/// The upstreams of one route.
pub struct Pool {
    route: String,
    balancer: Balancer,
    discovery: Arc<Discovery>,
    /// Checks new addresses before they get traffic.
    probe: Box<dyn HealthCheck + Send + Sync>,
    /// New addresses, disabled, with their passed checks in a row.
    pending: Mutex<BTreeMap<SocketAddr, usize>>,
    /// One probe round at a time, so a pass counts once.
    probing: tokio::sync::Mutex<()>,
    options: PoolOptions,
}

impl std::fmt::Debug for Pool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pool")
            .field("route", &self.route)
            .field("total", &self.total())
            .finish_non_exhaustive()
    }
}

impl Pool {
    /// Resolve the upstreams of `route` with DNS and build its pool.
    ///
    /// # Errors
    ///
    /// [`PingoraError::Resolve`] when an upstream does not resolve.
    pub async fn build(route: &Route, options: PoolOptions) -> Result<Self, PingoraError> {
        Self::build_with(route, options, dns()).await
    }

    /// Like [`build`](Self::build), with `resolver`.
    ///
    /// # Errors
    ///
    /// [`PingoraError::Resolve`] when an upstream does not resolve.
    pub async fn build_with(
        route: &Route,
        options: PoolOptions,
        resolver: Resolver,
    ) -> Result<Self, PingoraError> {
        let mut by_name = Vec::with_capacity(route.upstreams.len());
        for upstream in &route.upstreams {
            let addrs = resolver(upstream.clone())
                .await
                .map_err(|e| resolve_error(route, upstream, &e.to_string()))?;
            if addrs.is_empty() {
                return Err(resolve_error(route, upstream, "no address"));
            }
            by_name.push(addrs.into_iter().collect::<BTreeSet<_>>());
        }
        let members = by_name.iter().flatten().copied().collect();
        let discovery = Arc::new(Discovery {
            route: route.name.clone(),
            upstreams: route.upstreams.clone(),
            resolver,
            state: Mutex::new(DiscoveryState {
                by_name,
                members,
                added: Vec::new(),
            }),
        });
        let check = || health_check(route, options).map_err(|e| resolve_error(route, "*", &e));
        let backends = Backends::new(Box::new(Shared(discovery.clone())));
        let balancer = match route.selection {
            Selection::RoundRobin => Balancer::RoundRobin(balancer(backends, check()?)),
            Selection::Consistent => Balancer::Consistent(balancer(backends, check()?)),
        };
        // Discovery holds the boot addresses, so this does not block.
        with_lb!(&balancer, lb => lb.update().await)
            .map_err(|e| resolve_error(route, "*", &e.to_string()))?;
        Ok(Self {
            route: route.name.clone(),
            balancer,
            discovery,
            probe: check()?,
            pending: Mutex::new(BTreeMap::new()),
            probing: tokio::sync::Mutex::new(()),
            options,
        })
    }

    /// A healthy upstream that is not in `skip`. `key` feeds the hash.
    pub fn select(&self, key: &[u8], skip: &[SocketAddr]) -> Option<SocketAddr> {
        let accept = |backend: &Backend, healthy: bool| {
            healthy
                && backend
                    .addr
                    .as_inet()
                    .is_some_and(|addr| !skip.contains(addr))
        };
        let backend = with_lb!(&self.balancer, lb => lb.select_with(key, MAX_ITERATIONS, accept))?;
        backend.addr.as_inet().copied()
    }

    /// Healthy upstreams that get traffic.
    pub fn healthy(&self) -> usize {
        let backends = self.backends();
        backends
            .get_backend()
            .iter()
            .filter(|b| backends.ready(b))
            .count()
    }

    /// All upstream addresses, after the last resolution.
    pub fn total(&self) -> usize {
        self.backends().get_backend().len()
    }

    /// Run one health check round on all upstreams.
    pub async fn check(&self) {
        self.backends().run_health_check(true).await;
        self.probe_pending().await;
    }

    /// Resolve the upstreams again. New addresses get traffic after they
    /// pass `healthy_threshold` checks, or at once when checks are off.
    pub async fn refresh(&self) {
        let result = with_lb!(&self.balancer, lb => lb.update().await);
        if let Err(error) = result {
            tracing::warn!(route = %self.route, %error, "pingora proxy: upstream discovery failed");
        }
        let added = self.discovery.take_added();
        if added.is_empty() {
            return;
        }
        tracing::info!(route = %self.route, ?added, "pingora proxy: new upstream addresses");
        if self.options.checks {
            lock(&self.pending).extend(added.into_iter().map(|addr| (addr, 0)));
            self.probe_pending().await;
        } else {
            for addr in added {
                self.backends().set_enable(&backend(addr), true);
            }
        }
    }

    /// Check new addresses. Enable each one that passes enough checks.
    async fn probe_pending(&self) {
        let _round = self.probing.lock().await;
        let members = self.backends().get_backend();
        let candidates: Vec<SocketAddr> = {
            let mut pending = lock(&self.pending);
            pending.retain(|addr, _| members.contains(&backend(*addr)));
            pending.keys().copied().collect()
        };
        if candidates.is_empty() {
            return;
        }
        let results = futures_util::future::join_all(
            candidates
                .into_iter()
                .map(|addr| async move { (addr, self.probe.check(&backend(addr)).await.is_ok()) }),
        )
        .await;
        let mut joined = Vec::new();
        let mut pending = lock(&self.pending);
        for (addr, passed) in results {
            let Some(passes) = pending.get_mut(&addr) else {
                continue;
            };
            *passes = if passed { passes.saturating_add(1) } else { 0 };
            if *passes >= self.options.healthy_threshold {
                pending.remove(&addr);
                joined.push(addr);
            }
        }
        drop(pending);
        for addr in joined {
            self.backends().set_enable(&backend(addr), true);
            tracing::info!(route = %self.route, %addr, "pingora proxy: upstream joined");
        }
    }

    fn backends(&self) -> &Backends {
        with_lb!(&self.balancer, lb => lb.backends())
    }
}

fn balancer<S>(backends: Backends, check: Box<dyn HealthCheck + Send + Sync>) -> LoadBalancer<S>
where
    S: BackendSelection + 'static,
    S::Iter: BackendIter,
{
    let mut lb = LoadBalancer::<S>::from_backends(backends);
    lb.set_health_check(check);
    lb
}

/// A TCP check, or an HTTP check when the route has a `health_check_path`.
fn health_check(
    route: &Route,
    options: PoolOptions,
) -> Result<Box<dyn HealthCheck + Send + Sync>, String> {
    let timeout = Some(options.check_timeout);
    if route.health_check_path.is_empty() {
        let mut check = TcpHealthCheck::new();
        check.peer_template.options.connection_timeout = timeout;
        check.consecutive_success = options.healthy_threshold;
        check.consecutive_failure = options.unhealthy_threshold;
        return Ok(check);
    }
    let host = if route.upstream_host.is_empty() {
        route.upstreams.first().map_or("localhost", String::as_str)
    } else {
        route.upstream_host.as_str()
    };
    let mut check = HttpHealthCheck::new(host, false);
    check.req = pingora_http::RequestHeader::build("GET", route.health_check_path.as_bytes(), None)
        .map_err(|e| e.to_string())?;
    check
        .req
        .insert_header(http::header::HOST, host)
        .map_err(|e| e.to_string())?;
    check.peer_template.options.connection_timeout = timeout;
    check.peer_template.options.read_timeout = timeout;
    check.peer_template.options.write_timeout = timeout;
    check.consecutive_success = options.healthy_threshold;
    check.consecutive_failure = options.unhealthy_threshold;
    check.validator = Some(Box::new(|response| {
        if response.status.is_success() {
            Ok(())
        } else {
            pingora_error::Error::e_explain(
                pingora_error::ErrorType::CustomCode("not 2xx", response.status.as_u16()),
                "during the http health check",
            )
        }
    }));
    Ok(Box::new(check))
}

/// What discovery found last.
struct DiscoveryState {
    /// The last good addresses of each configured upstream.
    by_name: Vec<BTreeSet<SocketAddr>>,
    /// All addresses.
    members: BTreeSet<SocketAddr>,
    /// Addresses that discovery added and the pool has not seen yet.
    added: Vec<SocketAddr>,
}

/// Resolves the configured upstreams of one route.
struct Discovery {
    route: String,
    upstreams: Vec<String>,
    resolver: Resolver,
    state: Mutex<DiscoveryState>,
}

impl Discovery {
    async fn discover(&self) -> (BTreeSet<Backend>, HashMap<u64, bool>) {
        let mut resolved = Vec::with_capacity(self.upstreams.len());
        for upstream in &self.upstreams {
            match (self.resolver)(upstream.clone()).await {
                Ok(addrs) if !addrs.is_empty() => {
                    resolved.push(Some(addrs.into_iter().collect::<BTreeSet<_>>()));
                }
                Ok(_) => {
                    tracing::warn!(route = %self.route, %upstream, "pingora proxy: upstream resolved to no address; keeping the last addresses");
                    resolved.push(None);
                }
                Err(error) => {
                    tracing::warn!(route = %self.route, %upstream, %error, "pingora proxy: cannot resolve upstream; keeping the last addresses");
                    resolved.push(None);
                }
            }
        }
        let mut state = lock(&self.state);
        for (slot, fresh) in state.by_name.iter_mut().zip(resolved) {
            if let Some(fresh) = fresh {
                *slot = fresh;
            }
        }
        let members: BTreeSet<SocketAddr> = state.by_name.iter().flatten().copied().collect();
        let added: Vec<SocketAddr> = members.difference(&state.members).copied().collect();
        state.added.extend(added.iter().copied());
        state.members.clone_from(&members);
        drop(state);
        // A new address gets no traffic before it passes a check.
        let enablement = added
            .iter()
            .map(|addr| (hash_key(&backend(*addr)), false))
            .collect();
        let backends = members.into_iter().map(backend).collect();
        (backends, enablement)
    }

    fn take_added(&self) -> Vec<SocketAddr> {
        std::mem::take(&mut lock(&self.state).added)
    }
}

/// [`Discovery`] as a Pingora [`ServiceDiscovery`].
struct Shared(Arc<Discovery>);

#[async_trait]
impl ServiceDiscovery for Shared {
    async fn discover(&self) -> pingora_error::Result<(BTreeSet<Backend>, HashMap<u64, bool>)> {
        Ok(self.0.discover().await)
    }
}

fn backend(addr: SocketAddr) -> Backend {
    Backend {
        addr: pingora_core::protocols::l4::socket::SocketAddr::Inet(addr),
        weight: 1,
        ext: http::Extensions::new(),
    }
}

/// The key Pingora uses for the enablement map.
fn hash_key(backend: &Backend) -> u64 {
    let mut hasher = DefaultHasher::new();
    backend.hash(&mut hasher);
    hasher.finish()
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn resolve_error(route: &Route, upstream: &str, reason: &str) -> PingoraError {
    PingoraError::Resolve {
        route: route.name.clone(),
        upstream: upstream.to_owned(),
        reason: reason.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn options(checks: bool) -> PoolOptions {
        PoolOptions {
            check_timeout: Duration::from_millis(200),
            healthy_threshold: 1,
            unhealthy_threshold: 1,
            checks,
        }
    }

    async fn pool(selection: Selection) -> Pool {
        let route = Route::new("r")
            .upstreams(["127.0.0.1:1001", "127.0.0.1:1002", "127.0.0.1:1003"])
            .selection(selection);
        Pool::build(&route, options(true)).await.unwrap()
    }

    /// A resolver that answers from a list the test changes. `None`
    /// fails the lookup.
    #[derive(Clone)]
    struct Fake(Arc<Mutex<Option<Vec<SocketAddr>>>>);

    impl Fake {
        fn new(addrs: &[SocketAddr]) -> Self {
            Self(Arc::new(Mutex::new(Some(addrs.to_vec()))))
        }

        fn set(&self, addrs: Option<&[SocketAddr]>) {
            *lock(&self.0) = addrs.map(<[SocketAddr]>::to_vec);
        }

        fn resolver(&self) -> Resolver {
            let fake = self.clone();
            Arc::new(move |_| {
                let answer = lock(&fake.0).clone();
                Box::pin(
                    async move { answer.ok_or_else(|| std::io::Error::other("lookup failed")) },
                )
            })
        }
    }

    /// A listener that accepts connections, and its address.
    async fn live() -> (tokio::net::TcpListener, SocketAddr) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        (listener, addr)
    }

    /// An address with no listener.
    fn dead() -> SocketAddr {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap()
    }

    async fn fake_pool(fake: &Fake, options: PoolOptions) -> Pool {
        let route = Route::new("r").upstream("app.internal:3000");
        Pool::build_with(&route, options, fake.resolver())
            .await
            .unwrap()
    }

    fn picks(pool: &Pool) -> HashSet<SocketAddr> {
        (0..16).filter_map(|_| pool.select(b"k", &[])).collect()
    }

    #[tokio::test]
    async fn consistent_keys_spread_and_stay() {
        let pool = pool(Selection::Consistent).await;
        let mut picks = HashSet::new();
        for client in 0..64 {
            let key = format!("10.0.0.{client}");
            let first = pool.select(key.as_bytes(), &[]).unwrap();
            for _ in 0..3 {
                assert_eq!(pool.select(key.as_bytes(), &[]), Some(first), "{key}");
            }
            picks.insert(first);
        }
        assert_eq!(picks.len(), 3, "keys use all upstreams");
    }

    #[tokio::test]
    async fn select_skips_tried_upstreams() {
        for selection in [Selection::RoundRobin, Selection::Consistent] {
            let pool = pool(selection).await;
            let first = pool.select(b"k", &[]).unwrap();
            let second = pool.select(b"k", &[first]).unwrap();
            assert_ne!(first, second);
            let third = pool.select(b"k", &[first, second]).unwrap();
            assert!(pool.select(b"k", &[first, second, third]).is_none());
            assert_eq!(pool.total(), 3);
            assert_eq!(pool.healthy(), 3, "healthy before the first check");
        }
    }

    #[tokio::test]
    async fn empty_resolution_is_an_error() {
        let route = Route::new("r").upstream("no-such-host.invalid:80");
        let error = Pool::build(&route, options(true)).await.unwrap_err();
        assert!(error.to_string().contains("route `r`"), "{error}");

        let fake = Fake::new(&[]);
        let error = Pool::build_with(&route, options(true), fake.resolver())
            .await
            .unwrap_err();
        assert!(error.to_string().contains("no address"), "{error}");
    }

    #[tokio::test]
    async fn refresh_adds_a_live_address_after_a_check() {
        let (_a, a) = live().await;
        let (_b, b) = live().await;
        let fake = Fake::new(&[a]);
        let pool = fake_pool(&fake, options(true)).await;
        assert_eq!(picks(&pool), HashSet::from([a]));

        fake.set(Some(&[a, b]));
        pool.refresh().await;
        assert_eq!(pool.total(), 2);
        assert_eq!(pool.healthy(), 2, "b passed its first check");
        assert_eq!(picks(&pool), HashSet::from([a, b]));
    }

    #[tokio::test]
    async fn refresh_keeps_a_dead_new_address_out() {
        let (_a, a) = live().await;
        let gone = dead();
        let fake = Fake::new(&[a]);
        let pool = fake_pool(&fake, options(true)).await;

        fake.set(Some(&[a, gone]));
        pool.refresh().await;
        assert_eq!(pool.total(), 2);
        assert_eq!(pool.healthy(), 1, "a dead address gets no traffic");
        for _ in 0..3 {
            pool.check().await;
            assert_eq!(picks(&pool), HashSet::from([a]));
        }

        // It joins when it comes up.
        let _listener = tokio::net::TcpListener::bind(gone).await.unwrap();
        pool.check().await;
        assert_eq!(pool.healthy(), 2);
        assert_eq!(picks(&pool), HashSet::from([a, gone]));
    }

    #[tokio::test]
    async fn refresh_removes_an_address_and_keeps_the_last_on_failure() {
        let (_a, a) = live().await;
        let (_b, b) = live().await;
        let fake = Fake::new(&[a, b]);
        let pool = fake_pool(&fake, options(true)).await;
        assert_eq!(pool.total(), 2);

        fake.set(Some(&[b]));
        pool.refresh().await;
        assert_eq!(pool.total(), 1);
        assert_eq!(picks(&pool), HashSet::from([b]));

        for answer in [None, Some(&[][..])] {
            fake.set(answer);
            pool.refresh().await;
            assert_eq!(pool.total(), 1, "a failed lookup keeps {b}");
            assert_eq!(picks(&pool), HashSet::from([b]));
        }
    }

    #[tokio::test]
    async fn without_checks_a_new_address_gets_traffic_at_once() {
        let a = dead();
        let b = dead();
        let fake = Fake::new(&[a]);
        let pool = fake_pool(&fake, options(false)).await;
        fake.set(Some(&[a, b]));
        pool.refresh().await;
        assert_eq!(pool.healthy(), 2);
        assert_eq!(picks(&pool), HashSet::from([a, b]));
    }

    #[tokio::test]
    async fn a_new_address_needs_healthy_threshold_passes() {
        let (_a, a) = live().await;
        let (_b, b) = live().await;
        let fake = Fake::new(&[a]);
        let mut opts = options(true);
        opts.healthy_threshold = 2;
        let pool = fake_pool(&fake, opts).await;

        fake.set(Some(&[a, b]));
        pool.refresh().await;
        assert_eq!(pool.healthy(), 1, "one pass of two");
        pool.check().await;
        assert_eq!(pool.healthy(), 2);
    }

    #[tokio::test]
    async fn an_address_that_leaves_while_pending_is_forgotten() {
        let (_a, a) = live().await;
        let gone = dead();
        let fake = Fake::new(&[a]);
        let pool = fake_pool(&fake, options(true)).await;
        fake.set(Some(&[a, gone]));
        pool.refresh().await;
        assert_eq!(lock(&pool.pending).len(), 1);
        fake.set(Some(&[a]));
        pool.refresh().await;
        pool.check().await;
        assert!(lock(&pool.pending).is_empty());
        assert_eq!(pool.total(), 1);
        assert!(format!("{pool:?}").contains("total: 1"));
    }
}
