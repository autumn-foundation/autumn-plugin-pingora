//! A [Pingora](https://github.com/cloudflare/pingora) reverse proxy for
//! [Autumn](https://autumn-web.app).
//!
//! ```rust,ignore
//! use autumn_plugin_pingora::{PingoraPlugin, Route};
//!
//! #[autumn_web::main]
//! async fn main() {
//!     autumn_web::app()
//!         .routes(routes![index])
//!         .plugin(PingoraPlugin::new().route(
//!             Route::new("billing").path_prefix("/billing").upstream("10.0.0.7:8080"),
//!         ))
//!         .run()
//!         .await;
//! }
//! ```
//!
//! The proxy has its own listener. The default is `127.0.0.1:8080` in
//! `dev` and `test`, and `0.0.0.0:8080` in other profiles. The proxy sends
//! matched requests to the route's upstream pool. It sends all other
//! requests to the Autumn app. It adds:
//!
//! - round-robin or consistent-hash load balancing,
//! - TCP or HTTP (`/ready`) health checks and connect retries,
//! - DNS re-resolution, for a fleet of Autumn instances,
//! - `X-Forwarded-*` headers,
//! - body and connection limits,
//! - a `pingora` indicator in `/actuator/health`,
//! - `pingora_proxy_*` metrics in `/actuator/prometheus`,
//! - graceful drain on Autumn's shutdown signal.
//!
//! See [`PingoraConfig`] for the `[pingora]` section of `autumn.toml`.

#![forbid(unsafe_code)]

mod config;
mod error;
mod forwarded;
mod health;
mod lifecycle;
mod metrics;
mod plugin;
mod proxy;
mod router;
mod server;
mod upstream;

pub use config::{
    ConfigError, DEFAULT_PORT, DEFAULT_SECTION, Fallback, MAX_CONNECTIONS_LIMIT, MAX_THRESHOLD,
    PingoraConfig, Resolved, Route, Selection,
};
pub use error::PingoraError;
pub use lifecycle::{Lifecycle, LifecycleCell, LifecycleEvent};
pub use plugin::{PLUGIN_NAME, PingoraPlugin};
pub use server::{PingoraHandle, UpstreamHealth};

/// Compiles the Rust snippets of the README as doctests.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
pub struct ReadmeDoctests;
