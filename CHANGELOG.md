# Changelog


## [0.6.0] - 2026-12-16

### Changed

- **Breaking:** Support `autumn-web` 0.12. The plugin now needs `autumn-web`
  0.12. Apps on `autumn-web` 0.11 stay on 0.5.0.
- The plugin needs Pingora 0.9.1. Pingora 0.9.0 panics on each TCP
  connection with tokio 1.54 ("capacity must be greater than zero").

## [0.5.0] - 2026-12-01

### Added

- Fleet load balancing (ADR 0005). The proxy can front a fleet of Autumn
  instances, as Autumn's fleet guide asks of a load balancer.
- `health_check_path` on a route: an HTTP health check, for example
  `/ready`. `2xx` is healthy. Empty keeps the TCP check.
- `healthy_threshold` and `unhealthy_threshold`: checks in a row before
  an upstream gets or loses traffic.
- `resolve_interval_ms`: resolve upstream host names again. A new address
  gets traffic after it passes a check. A failed lookup keeps the last
  addresses.
- `fleet` and `cluster` examples. They run real Autumn processes, check
  each step, and run in CI.

## [0.4.0] - 2026-11-20

### Changed

- **Breaking:** Support `autumn-web` 0.11. The plugin now needs `autumn-web`
  0.11. Apps on `autumn-web` 0.10 stay on 0.3.0.

## [0.3.0] - 2026-11-06

### Changed

- **Breaking:** Support `autumn-web` 0.10. The plugin now needs `autumn-web`
  0.10 and Rust 1.97. Apps on `autumn-web` 0.9 stay on 0.2.0.

## 0.2.0 — 2026-10-31

### Changed

- **Breaking:** Support `autumn-web` 0.9. The plugin now needs `autumn-web`
  0.9. Apps on `autumn-web` 0.8 stay on 0.1.

## 0.1.0 — 2026-10-05

First release.

- `PingoraPlugin`: a Pingora reverse proxy on its own listener.
- Routes by host and path prefix, with prefix strip and `Host` rewrite.
- Fallback to the Autumn app, or 404.
- Round-robin and consistent-hash pools, TCP health checks, retries.
- `X-Forwarded-*` headers with a `trusted_proxies` peer list, and removal
  of other client identity headers.
- 400 for paths with dot segments (also encoded) or backslashes.
- Body, connection and per-IP connection limits.
- `pingora` health indicator, `pingora_proxy_*` metrics.
- Graceful drain on Autumn's shutdown signal.
- `[pingora]` config with profiles and env overrides.
