use crate::proxy::ReverseProxy;
use axum::routing::Router;
use hyper_util::client::legacy::connect::Connect;

/// Enables conversion from a `ReverseProxy` into an Axum `Router`.
///
/// This implementation allows the reverse proxy to be easily integrated into an Axum
/// application. It handles:
///
/// - Path-based routing using the configured base path
/// - All methods on the mount and its descendants; root mounts are fallbacks
///
/// # Panics
///
/// As with other Axum routes, merging duplicate or conflicting patterns can
/// panic. A mount at `/foo` registers `/foo`, `/foo/`, and `/foo/{*rest}`.
///
/// # Example
///
/// ```rust
/// use axum::Router;
/// use axum_reverse_proxy::ReverseProxy;
///
/// let proxy = ReverseProxy::new("/api", "https://api.example.com");
/// let app: Router = proxy.into();
/// ```
impl<C, S> From<ReverseProxy<C>> for Router<S>
where
    C: Connect + Clone + Send + Sync + 'static,
    S: Send + Sync + Clone + 'static,
{
    fn from(proxy: ReverseProxy<C>) -> Self {
        mount(proxy.path().to_string(), proxy)
    }
}

use crate::balanced_proxy::{BalancedProxy, DiscoverableBalancedProxy};

impl<C, S> From<BalancedProxy<C>> for Router<S>
where
    C: Connect + Clone + Send + Sync + 'static,
    S: Send + Sync + Clone + 'static,
{
    fn from(proxy: BalancedProxy<C>) -> Self {
        mount(proxy.path().to_string(), proxy)
    }
}

impl<C, D, S> From<DiscoverableBalancedProxy<C, D>> for Router<S>
where
    C: Connect + Clone + Send + Sync + 'static,
    D: tower::discover::Discover + Clone + Send + Sync + 'static,
    D::Service: Into<String> + Send,
    D::Key: Clone + std::fmt::Debug + Send + Sync + std::hash::Hash,
    D::Error: std::fmt::Debug + Send,
    S: Send + Sync + Clone + 'static,
{
    fn from(proxy: DiscoverableBalancedProxy<C, D>) -> Self {
        mount(proxy.path().to_string(), proxy)
    }
}

// Register concrete routes so Axum gives the mount precedence over catch-alls.
// Unlike `nest`, route_service leaves the URI relative to any *outer* nest.
#[derive(Clone)]
pub(crate) struct MountSegments(pub usize);

fn mount<S, T>(path: String, service: T) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
    T: tower::Service<
            axum::http::Request<axum::body::Body>,
            Response = axum::http::Response<axum::body::Body>,
            Error = std::convert::Infallible,
        > + Clone
        + Send
        + Sync
        + 'static,
    T::Future: Send + 'static,
{
    if path.is_empty() || path == "/" {
        return Router::new().fallback_service(service);
    }
    // Keep empty segments: /foo//bar is a different mount from /foo/bar.
    // Count separators in the pattern, not bytes: captures may vary in length.
    let base = path.strip_suffix('/').unwrap_or(&path);
    let segments = base.matches('/').count();
    let mut router = Router::new().route_service(&path, service.clone());
    if !path.ends_with('/') {
        router = router.route_service(&format!("{path}/"), service.clone());
    }
    router
        .route_service(&format!("{base}/{{*__proxy_mount_rest}}"), service)
        .route_layer(axum::Extension(MountSegments(segments)))
}
