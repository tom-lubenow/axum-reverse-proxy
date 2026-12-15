#[cfg(any(feature = "tls", feature = "native-tls"))]
#[cfg(test)]
mod tests {
    use axum::{Router, routing::get};
    use bytes::Bytes;
    use http_body_util::{BodyExt, Empty};
    use hyper::{Request, StatusCode};
    use hyper_util::client::legacy::Client;
    use hyper_util::rt::TokioExecutor;
    use std::net::SocketAddr;
    use std::sync::Arc;
    use tokio::net::TcpListener;
    use tower::ServiceExt;

    #[cfg(feature = "native-tls")]
    use axum_reverse_proxy::create_dangerous_native_tls_connector;
    #[cfg(all(feature = "tls", not(feature = "native-tls")))]
    use axum_reverse_proxy::create_dangerous_rustls_config;

    #[derive(Clone, Copy, Debug)]
    enum Fixture {
        SelfSigned,
        Expired,
        WrongHost,
        UntrustedRoot,
    }

    async fn start_https_test_server(
        fixture: Fixture,
    ) -> (SocketAddr, tokio::task::JoinHandle<()>) {
        // The local TLS fixture uses tokio-rustls even when only native-tls
        // is enabled for the proxy (the optional direct rustls dep is absent).
        use tokio_rustls::{
            TlsAcceptor,
            rustls::{
                self,
                pki_types::{CertificateDer, PrivateKeyDer},
            },
        };

        use rcgen::{BasicConstraints, CertificateParams, IsCa, KeyPair, date_time_ymd};
        let host = if matches!(fixture, Fixture::WrongHost) {
            "wrong.example"
        } else {
            "localhost"
        };
        let mut params = CertificateParams::new(vec![host.to_owned()]).unwrap();
        let key = KeyPair::generate().unwrap();
        let mut chain = Vec::<CertificateDer<'static>>::new();
        if matches!(fixture, Fixture::Expired) {
            params.not_after = date_time_ymd(2001, 1, 1);
        }
        if matches!(fixture, Fixture::UntrustedRoot) {
            let mut ca = CertificateParams::default();
            ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
            ca.distinguished_name
                .push(rcgen::DnType::CommonName, "Test Root");
            let ca_key = KeyPair::generate().unwrap();
            let root = ca.self_signed(&ca_key).unwrap();
            chain.push(params.signed_by(&key, &root, &ca_key).unwrap().into());
            chain.push(root.into());
        } else {
            chain.push(params.self_signed(&key).unwrap().into());
        }
        let key_der = PrivateKeyDer::try_from(key.serialize_der()).unwrap();

        let mut config = rustls::ServerConfig::builder_with_provider(
            rustls::crypto::CryptoProvider::get_default()
                .cloned()
                .unwrap_or_else(|| rustls::crypto::aws_lc_rs::default_provider().into()),
        )
        .with_safe_default_protocol_versions()
        .expect("supported TLS protocol versions")
        .with_no_client_auth()
        .with_single_cert(chain, key_der)
        .unwrap();

        // Set ALPN protocols for HTTP/1.1
        config.alpn_protocols = vec![b"http/1.1".to_vec()];

        let acceptor = TlsAcceptor::from(Arc::new(config));

        let app = Router::new().route("/", get(|| async { "Hello from self-signed HTTPS server" }));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let handle = tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let acceptor = acceptor.clone();
                let app = app.clone();

                tokio::spawn(async move {
                    if let Ok(stream) = acceptor.accept(stream).await {
                        let _ = hyper::server::conn::http1::Builder::new()
                            .serve_connection(
                                hyper_util::rt::TokioIo::new(stream),
                                hyper::service::service_fn(move |req| {
                                    let app = app.clone();
                                    async move { app.oneshot(req).await }
                                }),
                            )
                            .await;
                    }
                });
            }
        });

        (addr, handle)
    }

    #[tokio::test]
    async fn dangerous_client_accepts_self_signed() {
        assert_dangerous_accepts(Fixture::SelfSigned).await;
    }

    #[tokio::test]
    async fn dangerous_client_accepts_expired() {
        assert_dangerous_accepts(Fixture::Expired).await;
    }

    #[tokio::test]
    async fn dangerous_client_accepts_wrong_host() {
        assert_dangerous_accepts(Fixture::WrongHost).await;
    }

    #[tokio::test]
    async fn dangerous_client_accepts_untrusted_root() {
        assert_dangerous_accepts(Fixture::UntrustedRoot).await;
    }

    #[cfg(all(feature = "tls", not(feature = "native-tls")))]
    async fn assert_dangerous_accepts(fixture: Fixture) {
        let (addr, server_handle) = start_https_test_server(fixture).await;

        // Create dangerous rustls config
        let tls_config = create_dangerous_rustls_config();

        // Build HTTPS connector with dangerous config
        let https = hyper_rustls::HttpsConnectorBuilder::new()
            .with_tls_config(tls_config)
            .https_or_http()
            .enable_http1()
            .build();

        // Create client
        let client: Client<_, Empty<Bytes>> = Client::builder(TokioExecutor::new()).build(https);

        // Make request to self-signed server - should succeed with dangerous config
        let uri = format!("https://localhost:{}/", addr.port());
        let response = client
            .request(Request::get(uri).body(Empty::<Bytes>::new()).unwrap())
            .await
            .expect("Request should succeed with dangerous config");

        assert_eq!(response.status(), StatusCode::OK);

        let body = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(body, "Hello from self-signed HTTPS server");

        server_handle.abort();
    }

    #[tokio::test]
    #[cfg(all(feature = "tls", not(feature = "native-tls")))]
    async fn test_normal_rustls_rejects_self_signed_cert() {
        // Start HTTPS server with self-signed certificate
        let (addr, server_handle) = start_https_test_server(Fixture::SelfSigned).await;

        // Create normal rustls config (with proper verification)
        let tls_config = rustls::ClientConfig::builder_with_provider(
            rustls::crypto::CryptoProvider::get_default()
                .cloned()
                .unwrap_or_else(|| rustls::crypto::aws_lc_rs::default_provider().into()),
        )
        .with_safe_default_protocol_versions()
        .expect("supported TLS protocol versions")
        .with_root_certificates(rustls::RootCertStore::empty())
        .with_no_client_auth();

        // Build HTTPS connector with normal config
        let https = hyper_rustls::HttpsConnectorBuilder::new()
            .with_tls_config(tls_config)
            .https_or_http()
            .enable_http1()
            .build();

        // Create client
        let client: Client<_, Empty<Bytes>> = Client::builder(TokioExecutor::new()).build(https);

        // Make request to self-signed server - should fail with normal config
        let uri = format!("https://localhost:{}/", addr.port());
        let result = client
            .request(Request::get(uri).body(Empty::<Bytes>::new()).unwrap())
            .await;

        // Should fail due to certificate verification
        assert!(result.is_err(), "Request should fail with normal config");

        server_handle.abort();
    }

    #[cfg(feature = "native-tls")]
    async fn assert_dangerous_accepts(fixture: Fixture) {
        let (addr, server_handle) = start_https_test_server(fixture).await;

        // Create dangerous native-tls connector
        let tls = create_dangerous_native_tls_connector()
            .expect("Failed to create dangerous TLS connector");

        // Create HTTP connector
        let mut http = hyper_util::client::legacy::connect::HttpConnector::new();
        http.enforce_http(false);

        // Convert to tokio connector
        let tls = tokio_native_tls::TlsConnector::from(tls);

        // Create HTTPS connector
        let https = hyper_tls::HttpsConnector::from((http, tls));

        // Create client
        let client: Client<_, Empty<Bytes>> = Client::builder(TokioExecutor::new()).build(https);

        // Make request to self-signed server - should succeed with dangerous config
        let uri = format!("https://localhost:{}/", addr.port());
        let response = client
            .request(Request::get(uri).body(Empty::<Bytes>::new()).unwrap())
            .await
            .expect("Request should succeed with dangerous config");

        assert_eq!(response.status(), StatusCode::OK);

        let body = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(body, "Hello from self-signed HTTPS server");

        server_handle.abort();
    }

    #[tokio::test]
    #[cfg(feature = "native-tls")]
    async fn test_normal_native_tls_rejects_self_signed_cert() {
        // Start HTTPS server with self-signed certificate
        let (addr, server_handle) = start_https_test_server(Fixture::SelfSigned).await;

        // Create normal native-tls connector (with proper verification)
        let tls = native_tls::TlsConnector::new().expect("Failed to create TLS connector");

        // Create HTTP connector
        let mut http = hyper_util::client::legacy::connect::HttpConnector::new();
        http.enforce_http(false);

        // Convert to tokio connector
        let tls = tokio_native_tls::TlsConnector::from(tls);

        // Create HTTPS connector
        let https = hyper_tls::HttpsConnector::from((http, tls));

        // Create client
        let client: Client<_, Empty<Bytes>> = Client::builder(TokioExecutor::new()).build(https);

        // Make request to self-signed server - should fail with normal config
        let uri = format!("https://localhost:{}/", addr.port());
        let result = client
            .request(Request::get(uri).body(Empty::<Bytes>::new()).unwrap())
            .await;

        // Should fail due to certificate verification
        assert!(result.is_err(), "Request should fail with normal config");

        server_handle.abort();
    }

    #[test]
    #[cfg(all(feature = "tls", not(feature = "native-tls")))]
    fn test_dangerous_rustls_config_properties() {
        // Test that the dangerous config has expected properties
        let config = create_dangerous_rustls_config();

        // Config was created successfully - the dangerous verifier is installed
        drop(config);
    }

    #[test]
    #[cfg(feature = "native-tls")]
    fn test_dangerous_native_tls_connector_creation() {
        // Test that we can create a dangerous native-tls connector
        let connector = create_dangerous_native_tls_connector()
            .expect("Failed to create dangerous TLS connector");

        // We can't easily test the internal state of native-tls,
        // but we verified it accepts self-signed certs in the integration test above
        drop(connector);
    }
}
