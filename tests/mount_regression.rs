use axum::{
    Router,
    body::Body,
    http::{Method, Request},
    routing::get,
};
use axum_reverse_proxy::{BalancedProxy, ProxyPolicy, ReverseProxy};
use http_body_util::BodyExt;
use tokio::net::TcpListener;
use tower::ServiceExt;

async fn upstream() -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new()
        .fallback(|req: Request<Body>| async move { format!("{} {}", req.method(), req.uri()) });
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}/target"), task)
}

async fn request(app: Router, method: Method, uri: &str) -> String {
    let response = app
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 200, "request {uri}");
    String::from_utf8(
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap()
}

#[tokio::test]
async fn catchall_and_mount_paths() {
    let (target, server) = upstream().await;
    for reverse_order in [false, true] {
        for preserve in [false, true] {
            let proxy: Router = ReverseProxy::new("/foo", &target)
                .with_policy(ProxyPolicy::new().with_preserve_prefix(preserve))
                .into();
            let routes = Router::new()
                .route("/{*path}", get(|| async { "hello" }))
                .route("/foo/sibling", get(|| async { "sibling" }));
            let app = if reverse_order {
                proxy.merge(routes)
            } else {
                routes.merge(proxy)
            };
            let cases = if preserve {
                vec![
                    ("/foo", "GET /target/foo"),
                    ("/foo/", "GET /target/foo/"),
                    ("/foo/foo/bar?x=1", "GET /target/foo/foo/bar?x=1"),
                ]
            } else {
                vec![
                    ("/foo", "GET /target"),
                    ("/foo/", "GET /target"),
                    ("/foo/foo/bar?x=1", "GET /target/foo/bar?x=1"),
                ]
            };
            for (uri, expected) in cases {
                assert_eq!(request(app.clone(), Method::GET, uri).await, expected);
            }
            assert_eq!(
                request(app.clone(), Method::POST, "/foo/bar").await,
                if preserve {
                    "POST /target/foo/bar"
                } else {
                    "POST /target/bar"
                }
            );
            assert_eq!(
                request(app.clone(), Method::GET, "/foo/sibling").await,
                "sibling"
            );
            assert_eq!(request(app, Method::GET, "/other").await, "hello");
        }
    }
    server.abort();
}

#[tokio::test]
async fn dynamic_and_outer_mounts_and_balancing() {
    let (target, server) = upstream().await;
    for preserve in [false, true] {
        let proxy: Router = BalancedProxy::new("/foo/{id}".to_owned(), vec![target.clone()])
            .with_policy(ProxyPolicy::new().with_preserve_prefix(preserve))
            .into();
        let app = Router::new().nest("/outer", proxy);
        assert_eq!(
            request(app, Method::GET, "/outer/foo/123/foo/bar?q=1").await,
            if preserve {
                "GET /target/foo/123/foo/bar?q=1"
            } else {
                "GET /target/foo/bar?q=1"
            }
        );
    }
    server.abort();
}

#[tokio::test]
async fn trailing_mount_and_raw_paths() {
    let (target, server) = upstream().await;
    let app = Router::new()
        .route("/{*path}", get(|| async { "hello" }))
        .merge(ReverseProxy::new("/foo/", &target))
        .merge(ReverseProxy::new("/a//b", &target));
    for (path, expected) in [
        ("/foo", "hello"),
        ("/foo/", "GET /target"),
        ("/foo/a%2Fb//c?q=%2F", "GET /target/a%2Fb//c?q=%2F"),
        ("/a//b/test", "GET /target/test"),
        ("/foobar", "hello"),
    ] {
        assert_eq!(request(app.clone(), Method::GET, path).await, expected);
    }
    server.abort();
}

#[tokio::test]
async fn base_url_routes_and_root_fallback() {
    use axum_reverse_proxy::ProxyRouterExt;
    let (target, server) = upstream().await;
    let app = Router::new()
        .proxy_route_with_policy(
            "/foo/{*rest}",
            target.clone(),
            ProxyPolicy::new().with_preserve_prefix(true),
        )
        .merge(ReverseProxy::new("/", &target));
    assert_eq!(
        request(app.clone(), Method::GET, "/foo/bar?q=1").await,
        "GET /target/foo/bar?q=1"
    );
    assert_eq!(
        request(app, Method::GET, "/other").await,
        "GET /target/other"
    );
    server.abort();
}
