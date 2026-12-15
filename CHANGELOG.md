# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [3.0.0] - 2026-12-15

### Changed

- **Breaking:** Non-root proxy routers register explicit routes for all methods
  instead of nested fallbacks. This fixes catch-all handlers winning over
  proxy mounts (#125). Duplicate routes can now panic when merged. See the
  README migration example for keeping fallback priority. Root mounts remain
  fallbacks.
- DNS configuration now uses Hickory 0.26 types instead of 0.25. Updated
  the locked TLS and random-number dependencies to patched releases.
- Static and refreshing DNS discovery now bracket IPv6 addresses to prevent
  invalid upstream URIs and discovery task panics.
- Merged proxies strip their mount only once, including repeated prefixes.

### Added

- `ProxyPolicy::with_preserve_prefix(true)` forwards the matched mount as
  part of the upstream path (#126). Stripping remains the default. Applies
  to regular and balanced proxies and base URL targets in `ProxyRouterExt`.

## [2.4.0] - 2026-11-01

### Added

- Request-extension `TunnelGuard` retains owned permits/metrics through ordinary
  response bodies or actual upgraded tunnel teardown, with single-consumption
  clone semantics.
- Optional `TunnelCancellation` cancels upgrade completion and active byte tunnels.
  Includes an admission/counter/shutdown middleware example and lifecycle tests
  for both custom-client and caller-connected stream forwarding.

### Fixed

- Without TLS features, the default connector rejects HTTPS targets instead of
  silently sending plaintext. Custom connectors remain caller-controlled.
- Native-TLS-only test builds use the TLS fixture's rustls re-export rather than
  requiring the proxy's optional rustls dependency.

## [2.3.0] - 2026-10-31

### Added

- `proxy_request_on_stream`: one HTTP/1.1 request over a caller-authorized
  stream, without connecting, pooling, retrying, or falling back. Supports
  streaming bodies and WebSocket upgrades.

### Fixed

- WebSockets now use the configured hyper client/connector and its TLS settings.
  Upgraded connections copy bytes transparently, preserving negotiated
  subprotocols, extensions, buffered bytes, and half-close semantics.
- WebSocket requests use the shared forwarding policy and hop-by-hop header
  sanitation. Upstream non-101 responses are forwarded instead of replaced by
  502; handshake timeouts return 504. Invalid 101 handshakes still return 502.

## [2.2.0] - 2026-08-28

### Added

- `ProxyPolicy::with_via(pseudonym)` — core `Via` header emission
  (RFC 9110 §7.6.3) on forwarded requests and returned responses, plus
  pseudonym-based loop detection answering `508 Loop Detected`. This replaces
  the useful part of the now-deprecated `Rfc9110Layer`.
- `DiscoverableBalancedProxy::new` and `new_with_strategy` convenience
  constructors using the crate's standard HTTP client — previously a client
  always had to be built by hand (the README even showed a constructor that
  didn't exist).
- `docs/DESIGN.md` — decision records, including why the custom P2C balancer
  is retained instead of adopting `tower::balance` (readiness-model mismatch;
  the selection math has been unit-tested since 2.1).
- Regression test verifying `Expect: 100-continue` requests pass through the
  proxy without hanging and with the full body delivered.

### Deprecated

- `Rfc9110Layer`, `Rfc9110Config` (removal in 3.0). Hop-by-hop stripping has
  been core behaviour since 2.0; Via emission and loop detection are now
  `ProxyPolicy::with_via`. Max-Forwards/TRACE handling has no replacement —
  copy the layer into your project if you rely on it.

## [2.1.0] - 2026-08-28

This release repositions the project (see the rewritten README: a library for
embedding proxy behaviour in axum apps, explicitly not an edge-proxy server),
hardens the trust infrastructure, and finishes more of the proxy-correctness
long tail. No breaking changes.

### Added

- `ProxyPolicy::with_public_scheme` — declares the scheme the proxy is
  publicly served over, enabling `X-Forwarded-Proto` and `proto=` in the
  RFC 7239 `Forwarded` header.
- RFC 7239 `Forwarded` support: under `XForwardedFor::Append` the proxy
  appends its `for=` element (with `host=`/`proto=` on the first element;
  IPv6 addresses bracketed and quoted per spec).
- `ProxyPolicy::with_upstream_timeout` — deadline for upstream response
  headers; expiry returns `504 Gateway Timeout` (with a `ProxyError`
  extension). Response bodies stream without a deadline.
- `ProxyPolicy::with_max_request_body_bytes` — request body cap: `413 Payload
  Too Large` for oversized declared lengths, mid-stream cutoff for chunked
  bodies that exceed it.
- `CONNECT` requests are now rejected explicitly with `501 Not Implemented`
  instead of being nonsensically forwarded.

### Fixed

- HTTP/2 clients under `HostBehaviour::Preserve`: the `:authority`
  pseudo-header (surfaced in the request URI) is now materialized as the
  upstream `Host` header and used for `X-Forwarded-Host`/`Forwarded`
  fallbacks. Previously h2 requests silently fell back to the upstream
  authority because no `Host` header exists.

### Infrastructure

- Declared MSRV (`rust-version = "1.88"`), verified by a dedicated CI job.
- CI now runs `cargo-semver-checks` against the last published release and a
  five-way feature-combination matrix.
- Property tests (proptest) for the URI-transform and path-joining logic —
  the code where both 2.0 path bugs lived.
- Unit tests for the P2C selection math and EWMA decay, which previously had
  none.
- A no-proxy baseline benchmark and `docs/BENCHMARKS.md` with measured
  per-request overhead and honest caveats.
- `CONTRIBUTING.md` and issue templates; the README now states the project's
  scope explicitly (and no longer aspires to compete with nginx).

## [2.0.0] - 2026-08-28

This release fixes several correctness and security bugs and makes the proxy's
defaults safe. Some fixes change observable behaviour, hence the major bump.

### Fixed

- **`RetryLayer` no longer replays truncated or empty request bodies.**
  Previously the retry buffer only held the bytes the failed attempt happened
  to read — a connect failure replayed an *empty* body while keeping the
  original `Content-Length`. Bodies are now buffered in full (up to a
  configurable cap, default 2 MiB) before the first attempt; larger bodies are
  forwarded once without retries.
- **`RetryLayer` no longer retries genuine upstream 502s or non-idempotent
  requests unsafely.** Retries now happen only when the proxy failed to
  *connect* to the upstream (detected via the new `ProxyError` response
  extension) — a case where the request was never sent and replay is safe for
  any method.
- **`proxy_route` with a static string target no longer drops the request
  path.** `proxy_route("/api/{*rest}", "https://api.example.com")` now forwards
  `/api/foo` to `https://api.example.com/foo` (as documented) instead of
  sending every request to the target's root path. Static string targets are
  base URLs; `proxy_template` and custom resolvers are used verbatim (see
  `TargetResolver::is_base_url`).
- **`DnsDiscoveryConfig::with_resolver_opts` is now applied.** Previously the
  options were silently ignored, and a custom `resolver_config` was only used
  when options were *also* set. Each is now honoured independently.
- **`DnsDiscovery`'s stream no longer risks a lost wakeup** when a clone holds
  the internal receiver lock.
- **P2C load metrics can no longer be attributed to the wrong endpoint.**
  Metrics now travel with each discovered endpoint instead of being tracked by
  vector index, so removals/replacements mid-list no longer shift another
  endpoint's pending-request count or EWMA onto the wrong upstream. A
  `Change::Insert` for an existing key now replaces the endpoint (per tower's
  `Discover` contract) instead of leaking the old one.
- **`start_discovery` is now idempotent** — calling it twice no longer spawns
  competing discovery tasks that duplicate endpoints. It also takes `&self`.
- **Invalid `ReverseProxy` targets now panic at construction, not per
  request.** The target URI is parsed once in `new`/`new_with_client` (with a
  clear message) instead of being re-parsed — and potentially panicking —
  inside request handling.
- **The RFC9110 layer's TRACE echo no longer reflects credentials.**
  `Max-Forwards: 0` TRACE responses are now `message/http` formatted and
  exclude `Authorization`, `Proxy-Authorization`, `Cookie`, and `Set-Cookie`
  (RFC 9110 §9.3.8). Previously the full request `Debug` output — including
  credentials — was echoed to the client.
- **WebSocket close frames are forwarded verbatim** — the peer now sees the
  original close code and reason instead of an empty close.

### Changed (breaking)

- **Hop-by-hop headers are stripped by default** in both directions
  (RFC 9110 §7.6.1): `Connection` and everything it nominates, `Keep-Alive`,
  `Proxy-Connection`, `TE`, `Trailer`, `Transfer-Encoding`, `Upgrade`.
  `te: trailers` is preserved so gRPC keeps working. The `Rfc9110Layer` is no
  longer required for this.
- **`X-Forwarded-For` is appended by default** (and `X-Forwarded-Host` set)
  when the client address is available via
  `into_make_service_with_connect_info::<SocketAddr>()`. Opt out with
  `ProxyPolicy::with_x_forwarded_for(XForwardedFor::Preserve)`.
- **`ProxyPolicy` is now `#[non_exhaustive]`** — construct it with
  `ProxyPolicy::new()` and the `with_*` builder methods instead of a struct
  literal. New fields: `x_forwarded_for`, `websocket_connect_timeout`.
- **Error responses no longer leak upstream error details.** Synthesized 502
  bodies are generic; the underlying error is logged and available
  programmatically via the `ProxyError` response extension. Failed WebSocket
  upgrades now return 502 (was 500) with a generic body.
- **The RFC9110 layer no longer copies `Max-Forwards` onto responses** (not
  part of the spec), and the undocumented "firewall mode" (which replaced the
  configured pseudonym with the literal `1.1 firewall` when
  `combine_via = false`) is removed.
- `ReverseProxy::new` / `new_with_client` accept independently-typed `path` and
  `target` arguments (previously both had to be the same `Into<String>` type).
- `RetryLayer` buffers request bodies before the first attempt (see Fixed);
  streaming-through behaviour is retained only for bodies above the cap.

### Added

- `ProxyError` response extension carrying the upstream failure message and
  whether it was a connect error (`is_connect()`).
- `XForwardedFor` policy enum (`Append` / `Preserve`).
- `ProxyPolicy::with_websocket_connect_timeout` (previously hardcoded to 5s).
- `ProxyRouterExt::proxy_route_with_client` to share a client/connection pool
  across proxy routes.
- `TargetResolver::is_base_url` (default `false`) controlling path appending.
- `RetryLayer::with_max_buffer_bytes` to tune the replay buffer cap.
- `BalancedProxy::with_policy` and `DiscoverableBalancedProxy::with_policy`.
- HTTP/2 (ALPN) support for TLS upstream connections (rustls feature).
- Response trailers are preserved, making gRPC proxying possible.

## [1.4.0] and earlier

See the git history.
