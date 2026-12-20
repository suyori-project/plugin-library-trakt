//! SDK lifecycle conformance against a loopback provider.

use axum::{Json, Router, routing::get};
use serde_json::json;
use suyori_plugin_library_trakt::{TraktConfig, build_router};
use suyori_plugin_sdk::conformance::assert_plugin_conformance;

#[tokio::test]
async fn plugin_conformance_passes_against_mock_trakt() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("loopback");
    let base = format!("http://{}", listener.local_addr().expect("address"));
    let mock = Router::new().route(
        "/genres/shows",
        get(|| async { Json(json!([{"name":"Drama","slug":"drama"}])) }),
    );
    let task = tokio::spawn(async move {
        axum::serve(listener, mock).await.expect("provider");
    });
    let cfg = TraktConfig::default()
        .with_api_base(base)
        .with_client_id("fixture");
    assert_plugin_conformance(build_router(cfg))
        .await
        .expect("SDK conformance");
    task.abort();
}

#[test]
fn callback_pins_and_file_paths_are_validated() {
    for uri in [
        "http://example.invalid/cb",
        "https://localhost/cb",
        "https://[::1]/",
        "https://127.0.0.1/cb",
        "urn:ietf:wg:oauth:2.0:oob",
        "https://example.invalid/cb#ref",
        "https://user@example.invalid/cb",
    ] {
        assert!(
            TraktConfig::default()
                .with_oauth_redirect_uri(uri)
                .validate_urls()
                .is_err()
        );
    }
    assert!(
        TraktConfig::default()
            .with_oauth_redirect_uri("https://suyori.example.invalid/auth")
            .validate_urls()
            .is_ok()
    );
    assert!(
        TraktConfig::default()
            .with_client_secret_file("/not-a-file-uri")
            .is_err()
    );
}
