# axum-reverse-proxy

[![CI](https://github.com/tom-lubenow/axum-reverse-proxy/actions/workflows/ci.yml/badge.svg)](https://github.com/tom-lubenow/axum-reverse-proxy/actions/workflows/ci.yml)
[![crates.io](https://img.shields.io/crates/v/axum-reverse-proxy.svg)](https://crates.io/crates/axum-reverse-proxy)
[![Documentation](https://docs.rs/axum-reverse-proxy/badge.svg)](https://docs.rs/axum-reverse-proxy)

The boring, correct reverse-proxy building block for [Axum](https://github.com/tokio-rs/axum) applications.

You already have an axum app; this crate lets it also proxy things — a backend-for-frontend, a strangler-fig migration of a legacy service, a dev server fronting another process, a small internal gateway where the routing logic is Rust code instead of a config DSL. Hand-rolling this with a hyper client is 50 lines for the happy path; this crate exists to get the long tail right for you: WebSocket upgrades, hop-by-hop header stripping, `X-Forwarded-*`, trailers (gRPC), safe retries, and load balancing.

## Scope

This is a **library, not a proxy server**. It deliberately does not compete with nginx, HAProxy, Envoy, or [Pingora](https://github.com/cloudflare/pingora) at the network edge — if you need an internet-facing proxy with DDoS hardening, graceful reloads, and an ops ecosystem, use one of those. Correspondingly out of scope: config-file formats, health checking, circuit breaking, and outlier detection. In scope: everything a proxy embedded in an axum app needs to be *correct* and safe by default.

## Features

- 🛣 Path-based routing
- 🔄 Optional retry mechanism (replays only requests that never reached the upstream)
- 📨 Header forwarding with hop-by-hop headers stripped per RFC 9110 (`te: trailers` preserved for gRPC)
- 🌐 `X-Forwarded-For` / `X-Forwarded-Host` / `X-Forwarded-Proto` and RFC 7239 `Forwarded` support
- ⏱ Optional upstream response timeout and request body size cap
- ⚙ Configurable HTTP client settings
- 🔀 Round-robin and P2C load balancing across multiple upstreams
- 🔌 Easy integration with Axum's Router
- 🧰 Custom client configuration support
- 🔒 HTTPS support with HTTP/1.1 and HTTP/2 (ALPN) upstreams
- 📦 Response trailers preserved (gRPC-compatible)
- 📋 Optional `Via` header emission and loop detection (RFC 9110 §7.6.3)
- 🔧 Full Tower middleware support

## Proxying an authorized connection

Use `proxy_request_on_stream(upstream_uri, request, stream, &policy)` when
authorization depends on the connection you actually opened. Connect to the
specific peer, recheck its identity and authorization, then pass that stream to
the proxy. This HTTP/1.1 API owns the stream and sends exactly one request: it
has no DNS lookup, connection pool, reconnect, retry, or fallback. The absolute
URI supplies Host and the final path/query; it does not select a connection.

```rust,no_run
use axum::body::Body;
use axum_reverse_proxy::{proxy_request_on_stream, ProxyPolicy};
use http::{Request, Response};
use std::net::SocketAddr;
use tokio::net::TcpStream;

async fn forward(
    req: Request<Body>,
    selected_peer: SocketAddr,
    authorize: impl FnOnce(SocketAddr) -> bool,
) -> Result<Response<Body>, Box<dyn std::error::Error + Send + Sync>> {
    let stream = TcpStream::connect(selected_peer).await?;
    // Recheck application identity (e.g. UID and IP) here, after connecting.
    if !authorize(stream.peer_addr()?) {
        return Ok(Response::builder().status(403).body(Body::empty())?);
    }
    Ok(proxy_request_on_stream(
        "http://backend.internal/final/path".parse()?,
        req, stream, &ProxyPolicy::default(),
    ).await?)
}
```

No proxy I/O occurs until the returned future is polled; request bytes may be
written immediately once it is polled. TLS is the caller's responsibility:
an HTTPS URI does not encrypt a stream. For TLS, validate certificates and
negotiate HTTP/1.1 before handing over the TLS stream. TLS handshakes themselves
write bytes, so checks that must precede *all* protocol bytes belong before TLS.
Any stream implementing Tokio AsyncRead + AsyncWrite + Unpin + Send + 'static
is accepted, including TCP, Unix sockets, TLS, and test streams. The stream
implementation must itself maintain a fixed peer identity.

Bodies remain streaming. Dropping the forwarding future or response body closes
the owned connection. Successful WebSocket upgrades transfer the connection to
a tunnel, which runs until EOF/error; half-closes drain the other direction.
Upgrade completion is bounded to five seconds. There is no tunnel idle timeout.
HTTP/2, HTTP/3, CONNECT, and RFC 8441 extended CONNECT are unsupported by this API.

WebSocket requests now use the same configured hyper client/connector and TLS
settings as ordinary requests, including clients supplied to `new_with_client`.
Configure that client/connector for HTTP/1.1 when using WebSockets; HTTP/2
WebSocket upgrades are unsupported. The ordinary client API still has its
configured pooling/retry behavior; use the stream API for per-connection
authorization. Both paths preserve the upstream accept key, selected subprotocol,
extensions, and end-to-end response headers. Raw bytes are copied without
reframing, remasking, or generating ping/pong/close frames. Hop-by-hop headers
are stripped, then Connection/Upgrade are restored for the handshake only.
Non-101 upstream responses retain their status, headers, and streaming body;
invalid 101 handshakes return 502. Handshake timeouts return 504.

## Request and tunnel lifetimes

Insert `TunnelGuard::new(owned_resource)` into request extensions from any Tower
layer. A resource can be an owned semaphore permit, a drop-based metrics guard,
or a tuple of both; it only needs `Send + 'static`. The proxy takes it before
sending upstream. Ordinary responses (including non-101 upgrade rejections)
retain it until body completion/error/drop; known-empty bodies release immediately.
A valid 101 transfers it to the tunnel task until upgrade failure, the five-second
upgrade-completion timeout, or actual tunnel teardown. Forwarding failures release
immediately. This works with pooled/custom clients and `proxy_request_on_stream`.

```rust
use axum_reverse_proxy::{TunnelGuard, TunnelCancellation};
use tokio_util::sync::CancellationToken;
# async fn attach(req: &mut http::Request<axum::body::Body>, permits: std::sync::Arc<tokio::sync::Semaphore>, shutdown: CancellationToken) {
let permit = permits.acquire_owned().await.unwrap();
req.extensions_mut().insert(TunnelGuard::new(permit));
req.extensions_mut().insert(TunnelCancellation(shutdown.clone()));
# }
```

See [the runnable Tower middleware example](examples/tunnel_lifecycle.rs) for
admission, an active-request counter, and explicit shutdown. These are
request/user resources, independent of pooled connection counts. The library
does not choose tenant identities or enforce per-tenant limits.

`TunnelGuard` clones share a single-consumption slot: the first forwarding attempt
owns the resource, and retained extension clones cannot keep it alive afterward.
Use a fresh guard for each request/attempt; put admission inside a retry layer
when each retry should acquire its own permit. If no attempt consumes it, the
last clone releases it. Drop-based observations cover normal unwinding and task
cancellation, not process aborts or forgotten values. Body completion means frames
were yielded by the proxy, not consumed by the downstream client.

`TunnelCancellation` wraps a `tokio_util::sync::CancellationToken` (enable its
`rt` feature). It only affects successful tunnels after a valid 101: it watches
both upgrade completion and copying. An already-cancelled token still allows the
HTTP handshake and immediately tears down any resulting tunnel. Ordinary
responses, upstream rejections, and response-header waits are unaffected (use
`ProxyPolicy` deadlines for those waits). Cancellation drops tunnel transports,
may discard buffered bytes, and sends no WebSocket close frame. During upgrade
waiting, hyper still owns any transport not yet handed over; dropping its upgrade
receiver causes that transport to be dropped when handover occurs. The guard
may release before that happens: zero outstanding guards is **not** proof that
all HTTP transports have closed. Bound server/connection-driver shutdown
separately if that is required. Cancellation
wins when observed ready alongside copying, but cannot recall bytes already sent
or a 101 already returned. Without cancellation, buffered bytes and half-close
draining behave as before. Dropping a 101 response does not cancel an established
tunnel. Stop admission, signal tokens if desired, and wait on caller-owned guards
for shutdown; graceful draining is not automatic.

## Installation

Run `cargo add axum-reverse-proxy` to add the library to your project.

### Cargo Features

This crate comes with a couple of optional features:

- `tls` – enables HTTPS support via `hyper-rustls` (this is on by default)
- `dns` – enables DNS-based service discovery
- `full` – enables all features (`tls` and `dns`)

To enable features explicitly in `Cargo.toml`:

```toml
[dependencies]
axum-reverse-proxy = { version = "*", features = ["dns"] }
```

## Quick Start

Here's a simple example that forwards all requests under `/api` to `httpbin.org`:

```rust
use axum::Router;
use axum_reverse_proxy::ReverseProxy;

// Create a reverse proxy that forwards requests from /api to httpbin.org
let proxy = ReverseProxy::new("/api", "https://httpbin.org");

// Convert the proxy to a router and use it in your Axum application
let app: Router = proxy.into();
```


### Load Balanced Upstreams

```rust
use axum::Router;
use axum_reverse_proxy::BalancedProxy;

let proxy = BalancedProxy::new("/api", vec!["https://api1.example.com", "https://api2.example.com"]);
let app: Router = proxy.into();
```
### Discoverable Balanced Proxy and DNS Discovery

`DiscoverableBalancedProxy` works with any [`tower::discover::Discover`] implementation to update its upstream list at runtime. The crate provides `DnsDiscovery` and `StaticDnsDiscovery` (requires the `dns` feature) for automatic resolution of hostnames.

`DnsDiscovery` periodically resolves a hostname, while `StaticDnsDiscovery` performs a single lookup at startup.

```rust,no_run
use axum::Router;
use axum_reverse_proxy::{DiscoverableBalancedProxy, DnsDiscovery, DnsDiscoveryConfig};
use std::time::Duration;

let dns_config = DnsDiscoveryConfig::new("api.example.com", 443)
    .with_https(true)
    .with_refresh_interval(Duration::from_secs(30));
let discovery = DnsDiscovery::new(dns_config).unwrap();

let proxy = DiscoverableBalancedProxy::new("/api", discovery);
proxy.start_discovery().await;

let app: Router = Router::new().nest_service("/", proxy);
```

### Proxy Policy

Forwarding behaviour is controlled per proxy with `ProxyPolicy`:

```rust
use axum_reverse_proxy::{HostBehaviour, ProxyPolicy, ReverseProxy, XForwardedFor};
use std::time::Duration;

let policy = ProxyPolicy::new()
    // Forward the client's Host header instead of the upstream authority
    .with_host_behaviour(HostBehaviour::Preserve)
    // Leave X-Forwarded-For untouched (default is Append)
    .with_x_forwarded_for(XForwardedFor::Preserve)
    // Declare the public scheme, enabling X-Forwarded-Proto and
    // proto= in the RFC 7239 Forwarded header
    .with_public_scheme("https")
    // 504 if the upstream doesn't return response headers in time
    .with_upstream_timeout(Duration::from_secs(30))
    // 413 for request bodies larger than 10 MiB
    .with_max_request_body_bytes(10 * 1024 * 1024)
    // Emit Via headers and answer 508 on request loops
    .with_via("my-proxy")
    // Upstream WebSocket connect timeout (default 5s)
    .with_websocket_connect_timeout(Duration::from_secs(10));

let proxy = ReverseProxy::new("/api", "https://api.example.com").with_policy(policy);
```

By default the proxy appends the connecting client's IP to `X-Forwarded-For`
(and sets `X-Forwarded-Host`) whenever the server was started with
`into_make_service_with_connect_info::<SocketAddr>()`; without connect info the
headers are passed through untouched.

### Retries

`RetryLayer` retries a request only when the proxy failed to *connect* to the
upstream — the request was never sent, so replay is safe for any method. A 502
returned by the upstream itself is never retried. Request bodies are buffered
(up to a configurable cap, default 2 MiB) so replays always carry the complete
body; larger bodies stream through once without retries.

```rust
use axum::Router;
use axum_reverse_proxy::{RetryLayer, ReverseProxy};

let proxy = ReverseProxy::new("/", "http://backend.example.com");
let app: Router = proxy.into();
let app = app.layer(RetryLayer::new(3));
```

### Router Extension: `proxy_route`

`ProxyRouterExt` adds proxy routes directly to a `Router`. Static string
targets are base URLs — the request path beyond the route's literal prefix is
appended — while `proxy_template` and custom `TargetResolver`s construct the
full upstream URL themselves:

```rust
use axum::Router;
use axum_reverse_proxy::{ProxyRouterExt, proxy_template};

let app: Router = Router::new()
    // /api/foo/bar -> https://api.example.com/foo/bar
    .proxy_route("/api/{*rest}", "https://api.example.com")
    // /users/42 -> https://users.example.com/42
    .proxy_route("/users/{id}", proxy_template("https://users.example.com/{id}"));
```


## Advanced Usage

### Using Tower Middleware

The proxy integrates seamlessly with Tower middleware. Common use cases include:

- Authentication and authorization
- Rate limiting
- Request validation
- Logging and tracing
- Timeouts and retries
- Caching
- Compression
- Request buffering (via tower-buffer)

Example using tower-buffer for request buffering:

```rust
use axum::Router;
use axum_reverse_proxy::ReverseProxy;
use tower::ServiceBuilder;
use tower_buffer::BufferLayer;

let proxy = ReverseProxy::new("/api", "https://api.example.com");
let app: Router = proxy.into();


// Add buffering middleware
let app = app.layer(ServiceBuilder::new().layer(BufferLayer::new(100)));
```

### Path Transform Semantics

This crate follows clear rules for joining the incoming request path with the configured base path and the upstream target:

- Base terms: `B` = configured base path, `T` = upstream target (may include a path), `P?Q` = incoming path+query.
- Trim target trailing slash: treat `T` with no trailing `/` for joining; if `T` has no path, it is treated as empty (`/` is used when necessary for URI validity).
- Boundary-aware base stripping: strip `B` only when `P` is exactly `B` or starts with `B/`. Never strip similar prefixes (e.g., `B=/api` doesn’t strip `/apiary`).
- When merged as a router, the proxy strips its matched mount only once: `/api/api/users` becomes `/api/users`. An outer Axum nest strips its own prefix separately.
- Empty remainder: if the remainder is effectively empty (e.g., `P` is `/` under a non-empty `B`), the proxy does not insert an extra slash before a query string. Example: `/base?x=1` → `T?x=1` (not `T/?x=1`).
- Join: append the remainder to `T`’s path verbatim; do not re-encode segments; preserve case and interior slashes.
- Query: append `?Q` exactly as received; the presence of a query does not force a `/` when the remainder is empty.
- Dot-segments: normalization is left to underlying HTTP stacks; the proxy does not add its own normalization.
- WebSocket: the same path+query join logic applies; upstream `ws`/`wss` schemes are normalized to `http`/`https` for the configured hyper client.

These rules are enforced by a single code path that builds the upstream URI using `http::Uri` to avoid stringly-typed errors. See tests under `tests/routing.rs` and `tests/websocket.rs` for coverage of edge cases (queries, trailing slashes, boundary stripping, mount vs fallback, and WebSocket parity).

### Preserving a proxy mount prefix

By default a proxy mounted at `/foo` forwards `/foo/bar` as `/bar` (appended to the target URL's path). To retain the mount in the upstream path, apply a policy:

```rust
use axum_reverse_proxy::{ProxyPolicy, ReverseProxy};

let proxy = ReverseProxy::new("/foo", "http://127.0.0.1:4001")
    .with_policy(ProxyPolicy::new().with_preserve_prefix(true));
// /foo/bar is forwarded as /foo/bar.
```

The same policy works with balanced and discoverable proxies (set it before starting discovery), and with `proxy_route_with_policy` for base URL targets. Prefixes stripped by an enclosing Axum `nest` are not restored.

### Migrating from 2.x

If you pass custom DNS resolver configuration, update your direct
`hickory-resolver` dependency to 0.26 to match the public types.

Non-root proxies now register routes rather than nested fallbacks. A proxy
at `/foo` wins over `/{*path}` in either merge order. It registers `/foo`,
`/foo/`, and `/foo/{*rest}` for all methods. A mount ending in `/` does not
register the slashless path. Root proxies still act as fallbacks.

Check for duplicate routes before upgrading: merging a handler for the same
path or an equivalent wildcard can now panic at router construction. More
specific static descendants (such as `/foo/health`) still work. To give
other routes priority as in 2.x, explicitly nest a fallback instead. Use a
root proxy inside the nest so Axum strips the prefix exactly once:

```rust
use axum::{Router, routing::get};
use axum_reverse_proxy::ReverseProxy;

let proxy = ReverseProxy::new("/", "http://127.0.0.1:4001");
let app: Router = Router::new()
    .route("/foo", get(|| async { "local" }))
    .nest("/foo", Router::new().fallback_service(proxy));
```

### Merging with Existing Router

You can merge the proxy with your existing Axum router:

```rust
use axum::{routing::get, Router, response::IntoResponse, extract::State};
use axum_reverse_proxy::ReverseProxy;

#[derive(Clone)]
struct AppState { foo: usize }

async fn root_handler(State(state): State<AppState>) -> impl IntoResponse {
    (axum::http::StatusCode::OK, format!("Hello, World! {}", state.foo))
}

let app: Router<AppState> = Router::new()
    .route("/", get(root_handler))
    .merge(ReverseProxy::new("/api", "https://httpbin.org"))
    .with_state(AppState { foo: 42 });
```

## RFC9110 Compliance

Hop-by-hop header handling (RFC 9110 §7.6.1) is core proxy behaviour — no
layer needed. `Via` header emission and loop detection are enabled with one
policy call:

```rust
use axum_reverse_proxy::{ProxyPolicy, ReverseProxy};

let proxy = ReverseProxy::new("/api", "https://api.example.com")
    .with_policy(ProxyPolicy::new().with_via("my-proxy"));
// Forwarded requests and responses carry "Via: 1.1 my-proxy";
// a request whose Via chain already contains "my-proxy" gets 508 Loop Detected.
```

The standalone `Rfc9110Layer` is **deprecated** (removal in 3.0): its useful
parts now live in the core proxy as described above. If you rely on its
Max-Forwards/TRACE handling, copy the layer into your project.

### Custom Client Configuration

For more control over the HTTP client behavior:

```rust
use axum_reverse_proxy::ReverseProxy;
use hyper_util::client::legacy::{Client, connect::HttpConnector};
use axum::body::Body;

let mut connector = HttpConnector::new();
connector.set_nodelay(true);
connector.enforce_http(false);
connector.set_keepalive(Some(std::time::Duration::from_secs(60)));

let client = Client::builder(hyper_util::rt::TokioExecutor::new())
    .pool_idle_timeout(std::time::Duration::from_secs(60))
    .pool_max_idle_per_host(32)
    .build(connector);

let proxy = ReverseProxy::new_with_client("/api", "https://api.example.com", client);
```

## Configuration

The default configuration includes:
- 60-second keepalive timeout
- 10-second connect timeout
- TCP nodelay enabled
- Connection pooling with 32 idle connections per host
- Automatic host header management

### TLS Configuration

By default, this library uses [rustls](https://github.com/rustls/rustls) for TLS connections, which provides a pure-Rust, secure, and modern TLS implementation.

#### Default TLS (rustls)

```toml
[dependencies]
axum-reverse-proxy = "1.0"
# or explicitly enable the default TLS feature
axum-reverse-proxy = { version = "1.0", features = ["tls"] }
```

#### Using native-tls

If you need to use the system's native TLS implementation (OpenSSL on Linux, Secure Transport on macOS, SChannel on Windows), you can opt into the `native-tls` feature:

```toml
[dependencies]
axum-reverse-proxy = { version = "1.0", features = ["native-tls"] }
```

#### Feature Combinations

- `default = ["tls"]` - Uses rustls (recommended)
- `features = ["native-tls"]` - Uses native TLS implementation
- `features = ["tls", "native-tls"]` - Both available, native-tls takes precedence
- `features = ["full"]` - Includes `tls` (rustls) and `dns` features
- `features = []` - No TLS support (HTTP only)

**Note:** When both `tls` and `native-tls` features are enabled, `native-tls` takes precedence since explicit selection of native-tls indicates a preference for the system's TLS implementation. The `native-tls` feature is a separate opt-in and is not included in the `full` feature set.

## Examples

Check out the [examples](examples/) directory for more usage examples:

- [Basic Proxy](examples/basic.rs) - Shows how to set up a basic reverse proxy with path-based routing
- [Retry Proxy](examples/retry.rs) - Demonstrates enabling retries via `RetryLayer`
- [Balanced Proxy](examples/balanced.rs) - Forward to multiple upstream servers with round-robin load balancing
- **Note:** very large requests may still need buffering depending on the body wrapper's strategy.

## Performance

Interposing the proxy costs on the order of **~11 µs per request** on loopback
(criterion, see [docs/BENCHMARKS.md](docs/BENCHMARKS.md) for numbers, method,
and the caveats that come with loopback microbenchmarks). For requests that
touch a real network, the proxy's contribution is noise.

## Minimum Supported Rust Version

The MSRV is declared in `Cargo.toml` (`rust-version = "1.88"`) and verified in
CI. Bumping it is considered a minor (not breaking) change, in line with
ecosystem convention.

## Development

### Running Tests

This project uses [cargo-nextest](https://nexte.st/) for faster test execution. To install nextest:

```bash
# Install pre-built binary (recommended)
cargo install cargo-nextest --locked
```

To run tests:

```bash
# Run the default suite, including local invalid-certificate TLS fixtures
cargo nextest run

# Optional live badssl.com checks (requires internet access)
cargo test --test badssl_integration_test -- --ignored --test-threads=1

# Run tests with all features enabled
cargo nextest run --features full

# Run doctests separately (nextest doesn't support doctests yet)
cargo test --doc
```

### CI Configuration

The CI pipeline automatically runs tests using nextest. See `.github/workflows/ci.yml` for the full configuration.

## Contributing

Contributions are welcome! Please feel free to submit a Pull Request.

## License

This project is licensed under the MIT License - see the [LICENSE](LICENSE) file for details.
