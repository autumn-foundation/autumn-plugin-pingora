# ADR 0005 — Fleet load balancing

Status: accepted.

## Context

Autumn's fleet guide (`autumn deploy` with `[deploy] hosts`) puts several
Autumn hosts behind "a load balancer you own". It sets a contract for that
load balancer:

1. Check `GET /ready`, never `/live`, and never only TCP. On SIGTERM an
   Autumn app answers 503 on `/ready` at once. It keeps its listener open
   for `prestop_grace_secs`, then drains. A TCP check sees an open port
   for the whole grace and keeps sending new traffic.
2. Take a host out of rotation within the grace: check interval ×
   unhealthy threshold.
3. Add and remove backends yourself. `autumn deploy` does not.

The plugin already used `pingora-load-balancing` for selection and TCP
checks. It resolved host names once, at boot. Static backends in Pingora
are healthy until a check fails, so a new backend gets traffic before its
first check.

```mermaid
sequenceDiagram
    participant O as Orchestrator
    participant N as Autumn node
    participant G as Gateway (this plugin)
    O->>N: SIGTERM
    N-->>N: /ready = 503
    G->>N: GET /ready (each interval)
    N-->>G: 503
    G-->>G: node unhealthy: no new requests
    Note over N: prestop_grace_secs
    N-->>N: listener closes, in-flight requests finish
```

## Decision

- **HTTP health checks per route.** `health_check_path = "/ready"` sends
  `GET` with `Host: upstream_host` (or the first upstream). `2xx` is
  healthy. Empty keeps the TCP check. A route can front a non-Autumn
  service that has no `/ready`.
- **Thresholds.** `healthy_threshold` and `unhealthy_threshold` (1 to
  100, default 1) map to Pingora's `consecutive_success` and
  `consecutive_failure`.
- **DNS re-resolution.** `resolve_interval_ms` (default `0`: boot only)
  runs Pingora's `ServiceDiscovery` again. Rules:
  - A name that fails or resolves to nothing keeps its last addresses. A
    DNS blip never empties a pool.
  - A new address starts **disabled**. The pool checks it and enables it
    after `healthy_threshold` passes. With checks off, it starts enabled.
  - A removed address leaves the pool at once.
- **One discovery seam.** `upstream::Resolver` maps one configured
  upstream to addresses. DNS is the only implementation now. Other
  membership sources (Autumn cluster membership, a peer-to-peer overlay)
  can plug in there later without a change to selection or checks.

## Consequences

- To follow the fleet contract, set `health_check_path = "/ready"` and keep
  `health_check_interval_ms × unhealthy_threshold` well under the nodes'
  `prestop_grace_secs`.
- Defaults keep the 0.4 behavior: TCP checks, resolve at boot.
- The `fleet` and `cluster` examples run real Autumn processes in CI. The
  `fleet` example fails when a TCP check is used: the drained node then
  gets traffic for the whole grace.
- Weights (canary), a least-connections selection and a public discovery
  trait are follow-ups.
