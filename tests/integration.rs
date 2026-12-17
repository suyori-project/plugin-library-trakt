//! Integration tests for `suyori-plugin-library-trakt` against a loopback mock Trakt v2 API server.

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router as AxumRouter};
use http::Uri;
use serde_json::{Value, json};
use suyori_contracts::buffa::{EnumValue, MessageField};
use suyori_contracts::connectrpc::client::{ClientConfig, ServiceTransport};
use suyori_contracts::connectrpc::{ConnectRpcService, ErrorCode, Protocol};
use suyori_contracts::suyori::common::v1::{
    EpisodeKind, EpisodeRef, ExternalId, MediaDomain, WatchStatus,
};
use suyori_contracts::suyori::plugin::v1::{
    DeleteRemoteEntriesRequest, ExchangeTrackerOAuthRequest, GetActivityWatermarkRequest,
    GetLibraryCapabilitiesRequest, GetRateLimitStatusRequest, LibraryPluginServiceClient,
    ListRemoteDeltaRequest, ListRemoteEntriesRequest, PluginServiceClient,
    RefreshTrackerOAuthRequest, RemoteLibraryEntry, StartTrackerOAuthRequest, TrackerAuthContext,
    UpsertRemoteEntriesRequest,
};
use suyori_plugin_library_trakt::{TraktConfig, build_router};
use suyori_plugin_sdk::conformance::assert_plugin_conformance;
use tokio::net::TcpListener;
use tokio::sync::Mutex;
use url::Url;

#[derive(Clone)]
struct MockTraktState {
    expected_client_id: String,
    expected_client_secret: String,
    expected_token: String,
    refreshed_token: String,
    history_payloads: Arc<Mutex<Vec<Value>>>,
    watchlist_payloads: Arc<Mutex<Vec<Value>>>,
    ratings_payloads: Arc<Mutex<Vec<Value>>>,
    history_remove_payloads: Arc<Mutex<Vec<Value>>>,
    watchlist_remove_payloads: Arc<Mutex<Vec<Value>>>,
}

async fn spawn_mock_trakt(
    expected_client_id: &str,
    expected_client_secret: &str,
    expected_token: &str,
    refreshed_token: &str,
) -> (String, MockTraktState, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback mock Trakt");
    let addr = listener.local_addr().expect("read local addr");
    let base_url = format!("http://{addr}");

    let state = MockTraktState {
        expected_client_id: expected_client_id.to_owned(),
        expected_client_secret: expected_client_secret.to_owned(),
        expected_token: expected_token.to_owned(),
        refreshed_token: refreshed_token.to_owned(),
        history_payloads: Arc::new(Mutex::new(Vec::new())),
        watchlist_payloads: Arc::new(Mutex::new(Vec::new())),
        ratings_payloads: Arc::new(Mutex::new(Vec::new())),
        history_remove_payloads: Arc::new(Mutex::new(Vec::new())),
        watchlist_remove_payloads: Arc::new(Mutex::new(Vec::new())),
    };

    let app = AxumRouter::new()
        .route("/sync/last_activities", get(mock_last_activities))
        .route("/sync/watched/shows", get(mock_watched_shows))
        .route("/sync/watchlist/shows", get(mock_watchlist_shows))
        .route("/sync/ratings/shows", get(mock_ratings_shows))
        .route("/sync/watched/movies", get(mock_watched_movies))
        .route("/sync/watchlist/movies", get(mock_watchlist_movies))
        .route("/sync/ratings/movies", get(mock_ratings_movies))
        .route("/sync/history", post(mock_sync_history))
        .route("/sync/watchlist", post(mock_sync_watchlist))
        .route("/sync/ratings", post(mock_sync_ratings))
        .route("/sync/history/remove", post(mock_sync_history_remove))
        .route("/sync/watchlist/remove", post(mock_sync_watchlist_remove))
        .route("/oauth/token", post(mock_oauth_token))
        .route("/users/settings", get(mock_user_settings))
        .with_state(state.clone());

    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    (base_url, state, handle)
}

fn trakt_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        "x-ratelimit",
        HeaderValue::from_static(
            r#"{"name":"AUTHED_API_GET_LIMIT","period":300,"limit":1000,"remaining":994,"until":"2026-01-01T00:05:00Z"}"#,
        ),
    );
    headers
}

fn check_trakt_headers(state: &MockTraktState, headers: &HeaderMap) -> bool {
    let api_version = headers
        .get("trakt-api-version")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let api_key = headers
        .get("trakt-api-key")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();

    api_version == "2"
        && api_key == state.expected_client_id
        && (auth == format!("Bearer {}", state.expected_token)
            || auth == format!("Bearer {}", state.refreshed_token))
}

async fn mock_last_activities(
    State(state): State<MockTraktState>,
    headers: HeaderMap,
) -> (StatusCode, HeaderMap, Json<Value>) {
    let resp_headers = trakt_headers();
    if !check_trakt_headers(&state, &headers) {
        return (
            StatusCode::UNAUTHORIZED,
            resp_headers,
            Json(json!({ "error": "unauthorized" })),
        );
    }

    (
        StatusCode::OK,
        resp_headers,
        Json(json!({
            "all": "2025-05-05T14:00:00Z",
            "movies": {
                "watched_at": "2025-05-04T09:00:00Z",
                "watchlisted_at": "2025-05-01T08:00:00Z"
            },
            "shows": {
                "rated_at": "2025-05-03T11:00:00Z",
                "watchlisted_at": "2025-05-02T10:00:00Z"
            },
            "episodes": {
                "watched_at": "2025-05-05T14:00:00Z"
            }
        })),
    )
}

async fn mock_watched_shows(
    State(state): State<MockTraktState>,
    headers: HeaderMap,
) -> (StatusCode, HeaderMap, Json<Value>) {
    let resp_headers = trakt_headers();
    if !check_trakt_headers(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, resp_headers, Json(json!([])));
    }

    (
        StatusCode::OK,
        resp_headers,
        Json(json!([
            {
                "plays": 3,
                "last_watched_at": "2025-05-05T14:00:00Z",
                "last_updated_at": "2025-05-05T14:00:00Z",
                "show": {
                    "title": "Severance",
                    "aired_episodes": 19,
                    "ids": { "trakt": 158947, "slug": "severance", "imdb": "tt11280740", "tmdb": 95396, "tvdb": 371980 }
                },
                "seasons": [
                    {
                        "number": 1,
                        "episodes": [
                            { "number": 1, "plays": 1, "last_watched_at": "2025-05-04T12:00:00Z" },
                            { "number": 2, "plays": 1, "last_watched_at": "2025-05-05T14:00:00Z" }
                        ]
                    },
                    {
                        "number": 0,
                        "episodes": [
                            { "number": 1, "plays": 1, "last_watched_at": "2025-05-05T13:00:00Z" }
                        ]
                    }
                ]
            },
            {
                "plays": 5,
                "last_watched_at": "2025-04-20T18:00:00Z",
                "last_updated_at": "2025-04-20T18:00:00Z",
                "show": {
                    "title": "Chernobyl",
                    "aired_episodes": 5,
                    "ids": { "trakt": 139045, "slug": "chernobyl", "imdb": "tt7366338", "tmdb": 87108, "tvdb": 360893 }
                },
                "seasons": [
                    {
                        "number": 1,
                        "episodes": [
                            { "number": 1, "plays": 1 },
                            { "number": 2, "plays": 1 },
                            { "number": 3, "plays": 1 },
                            { "number": 4, "plays": 1 },
                            { "number": 5, "plays": 1 }
                        ]
                    }
                ]
            }
        ])),
    )
}

async fn mock_watchlist_shows(
    State(state): State<MockTraktState>,
    headers: HeaderMap,
) -> (StatusCode, HeaderMap, Json<Value>) {
    let resp_headers = trakt_headers();
    if !check_trakt_headers(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, resp_headers, Json(json!([])));
    }

    (
        StatusCode::OK,
        resp_headers,
        Json(json!([
            {
                "rank": 1,
                "id": 90001,
                "listed_at": "2025-05-02T10:00:00Z",
                "show": {
                    "title": "Andor",
                    "ids": { "trakt": 141918, "slug": "andor", "tmdb": 83867 }
                }
            }
        ])),
    )
}

async fn mock_ratings_shows(
    State(state): State<MockTraktState>,
    headers: HeaderMap,
) -> (StatusCode, HeaderMap, Json<Value>) {
    let resp_headers = trakt_headers();
    if !check_trakt_headers(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, resp_headers, Json(json!([])));
    }

    (
        StatusCode::OK,
        resp_headers,
        Json(json!([
            {
                "rated_at": "2025-05-03T11:00:00Z",
                "rating": 9,
                "show": { "ids": { "trakt": 158947 } }
            },
            {
                "rated_at": "2025-04-21T10:00:00Z",
                "rating": 10,
                "show": { "ids": { "trakt": 139045 } }
            }
        ])),
    )
}

async fn mock_watched_movies(
    State(state): State<MockTraktState>,
    headers: HeaderMap,
) -> (StatusCode, HeaderMap, Json<Value>) {
    let resp_headers = trakt_headers();
    if !check_trakt_headers(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, resp_headers, Json(json!([])));
    }

    (
        StatusCode::OK,
        resp_headers,
        Json(json!([
            {
                "plays": 1,
                "last_watched_at": "2025-05-04T09:00:00Z",
                "last_updated_at": "2025-05-04T09:00:00Z",
                "movie": {
                    "title": "Dune: Part Two",
                    "ids": { "trakt": 532831, "imdb": "tt15239678", "tmdb": 693134 }
                }
            }
        ])),
    )
}

async fn mock_watchlist_movies(
    State(state): State<MockTraktState>,
    headers: HeaderMap,
) -> (StatusCode, HeaderMap, Json<Value>) {
    let resp_headers = trakt_headers();
    if !check_trakt_headers(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, resp_headers, Json(json!([])));
    }

    (
        StatusCode::OK,
        resp_headers,
        Json(json!([
            {
                "rank": 1,
                "id": 90002,
                "listed_at": "2025-05-01T08:00:00Z",
                "movie": {
                    "title": "Blade Runner 2049",
                    "ids": { "trakt": 216143, "imdb": "tt1856101", "tmdb": 335984 }
                }
            }
        ])),
    )
}

async fn mock_ratings_movies(
    State(state): State<MockTraktState>,
    headers: HeaderMap,
) -> (StatusCode, HeaderMap, Json<Value>) {
    let resp_headers = trakt_headers();
    if !check_trakt_headers(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, resp_headers, Json(json!([])));
    }

    (
        StatusCode::OK,
        resp_headers,
        Json(json!([
            {
                "rated_at": "2025-05-04T09:30:00Z",
                "rating": 9,
                "movie": { "ids": { "trakt": 532831 } }
            }
        ])),
    )
}

async fn mock_sync_history(
    State(state): State<MockTraktState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> (StatusCode, HeaderMap, Json<Value>) {
    let resp_headers = trakt_headers();
    if !check_trakt_headers(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, resp_headers, Json(json!({})));
    }
    state.history_payloads.lock().await.push(body);
    (
        StatusCode::CREATED,
        resp_headers,
        Json(
            json!({ "added": { "episodes": 2, "movies": 0 }, "not_found": { "shows": [], "movies": [] } }),
        ),
    )
}

async fn mock_sync_watchlist(
    State(state): State<MockTraktState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> (StatusCode, HeaderMap, Json<Value>) {
    let resp_headers = trakt_headers();
    if !check_trakt_headers(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, resp_headers, Json(json!({})));
    }
    state.watchlist_payloads.lock().await.push(body);
    (
        StatusCode::CREATED,
        resp_headers,
        Json(json!({ "added": { "movies": 1 }, "not_found": { "shows": [], "movies": [] } })),
    )
}

async fn mock_sync_ratings(
    State(state): State<MockTraktState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> (StatusCode, HeaderMap, Json<Value>) {
    let resp_headers = trakt_headers();
    if !check_trakt_headers(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, resp_headers, Json(json!({})));
    }
    state.ratings_payloads.lock().await.push(body);
    (
        StatusCode::CREATED,
        resp_headers,
        Json(json!({ "added": { "shows": 1 }, "not_found": { "shows": [], "movies": [] } })),
    )
}

async fn mock_sync_history_remove(
    State(state): State<MockTraktState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> (StatusCode, HeaderMap, Json<Value>) {
    let resp_headers = trakt_headers();
    if !check_trakt_headers(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, resp_headers, Json(json!({})));
    }
    state.history_remove_payloads.lock().await.push(body);
    (
        StatusCode::OK,
        resp_headers,
        Json(
            json!({ "deleted": { "shows": 1, "movies": 1 }, "not_found": { "shows": [], "movies": [] } }),
        ),
    )
}

async fn mock_sync_watchlist_remove(
    State(state): State<MockTraktState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> (StatusCode, HeaderMap, Json<Value>) {
    let resp_headers = trakt_headers();
    if !check_trakt_headers(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, resp_headers, Json(json!({})));
    }
    state.watchlist_remove_payloads.lock().await.push(body);
    (
        StatusCode::OK,
        resp_headers,
        Json(
            json!({ "deleted": { "shows": 0, "movies": 1 }, "not_found": { "shows": [], "movies": [] } }),
        ),
    )
}

async fn mock_oauth_token(
    State(state): State<MockTraktState>,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    if body.get("client_id").and_then(Value::as_str) != Some(state.expected_client_id.as_str())
        || body.get("client_secret").and_then(Value::as_str)
            != Some(state.expected_client_secret.as_str())
    {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "invalid_client" })),
        );
    }

    match body.get("grant_type").and_then(Value::as_str) {
        Some("authorization_code")
            if body.get("code").and_then(Value::as_str) == Some("trakt-auth-code") =>
        {
            (
                StatusCode::OK,
                Json(json!({
                    "access_token": state.expected_token,
                    "token_type": "bearer",
                    "expires_in": 7776000,
                    "refresh_token": "trakt-refresh-1",
                    "scope": "public",
                    "created_at": 1750000000
                })),
            )
        }
        Some("refresh_token")
            if body.get("refresh_token").and_then(Value::as_str) == Some("trakt-refresh-1") =>
        {
            (
                StatusCode::OK,
                Json(json!({
                    "access_token": state.refreshed_token,
                    "token_type": "bearer",
                    "expires_in": 7776000,
                    "refresh_token": "trakt-refresh-2",
                    "scope": "public",
                    "created_at": 1750003600
                })),
            )
        }
        _ => (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "invalid_grant" })),
        ),
    }
}

async fn mock_user_settings(
    State(state): State<MockTraktState>,
    headers: HeaderMap,
) -> (StatusCode, HeaderMap, Json<Value>) {
    let resp_headers = trakt_headers();
    if !check_trakt_headers(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, resp_headers, Json(json!({})));
    }
    (
        StatusCode::OK,
        resp_headers,
        Json(json!({
            "user": {
                "username": "trakt_tester",
                "ids": { "slug": "trakt-tester" }
            }
        })),
    )
}

fn write_temp_secret(name: &str, value: &str) -> (std::path::PathBuf, String) {
    let dir = std::env::temp_dir().join(format!(
        "suyori-lib-trakt-test-{}-{name}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let path = dir.join("secret");
    std::fs::write(&path, format!("{value}\n")).expect("write temp secret");
    let uri = format!("file://{}", path.display());
    (dir, uri)
}

#[tokio::test]
async fn plugin_conformance_passes_against_mock_trakt() {
    let (base_url, _state, handle) = spawn_mock_trakt(
        "trakt-cid",
        "trakt-secret-val",
        "trakt-token-1",
        "trakt-token-2",
    )
    .await;
    let config = TraktConfig::default()
        .with_api_base(base_url)
        .with_client_id("trakt-cid");

    assert_plugin_conformance(build_router(config))
        .await
        .expect("plugin conformance must pass");

    handle.abort();
}

#[tokio::test]
async fn trakt_partial_capabilities_watermark_pull_upsert_delete_and_oauth() {
    let (base_url, state, handle) = spawn_mock_trakt(
        "trakt-cid",
        "trakt-secret-val",
        "trakt-token-1",
        "trakt-token-2",
    )
    .await;
    let (dir, secret_uri) = write_temp_secret("oauth", "trakt-secret-val");

    let config = TraktConfig::default()
        .with_api_base(&base_url)
        .with_oauth_authorize_url(format!("{base_url}/oauth/authorize"))
        .with_client_id("trakt-cid")
        .with_client_secret_file(&secret_uri)
        .expect("read trakt oauth secret")
        .with_oauth_redirect_uri("https://suyori.example.invalid/oauth/trakt");

    // Verify SecretString redaction in Debug output.
    assert!(!format!("{config:?}").contains("trakt-secret-val"));

    let router = build_router(config);
    let svc = ConnectRpcService::new(router);
    let base_uri: Uri = "http://localhost".parse().expect("valid synthetic URI");
    let client_cfg = ClientConfig::new(base_uri).with_protocol(Protocol::Connect);

    let lib_client =
        LibraryPluginServiceClient::new(ServiceTransport::new(svc.clone()), client_cfg.clone());
    let plugin_client = PluginServiceClient::new(ServiceTransport::new(svc), client_cfg);

    // 1. Capabilities: SHOW + MOVIE only, and strictly 3 statuses (no PAUSED/REWATCHING/DROPPED)
    let caps = lib_client
        .get_library_capabilities(GetLibraryCapabilitiesRequest::default())
        .await
        .expect("capabilities")
        .into_view()
        .to_owned_message()
        .capabilities
        .into_option()
        .expect("capabilities present");
    assert_eq!(
        caps.supported_domains,
        vec![
            EnumValue::from(MediaDomain::MEDIA_DOMAIN_SHOW),
            EnumValue::from(MediaDomain::MEDIA_DOMAIN_MOVIE),
        ]
    );
    assert_eq!(
        caps.supported_statuses,
        vec![
            EnumValue::from(WatchStatus::WATCH_STATUS_WATCHING),
            EnumValue::from(WatchStatus::WATCH_STATUS_COMPLETED),
            EnumValue::from(WatchStatus::WATCH_STATUS_PLAN_TO_WATCH),
        ]
    );
    assert!(
        !caps
            .supported_statuses
            .contains(&EnumValue::from(WatchStatus::WATCH_STATUS_PAUSED))
    );
    assert!(
        !caps
            .supported_statuses
            .contains(&EnumValue::from(WatchStatus::WATCH_STATUS_REWATCHING))
    );
    assert!(
        !caps
            .supported_statuses
            .contains(&EnumValue::from(WatchStatus::WATCH_STATUS_DROPPED))
    );
    assert!(caps.supports_pull);
    assert!(caps.supports_push);
    assert!(caps.supports_delete);
    assert!(caps.supports_activity_watermark);
    assert!(caps.supports_episode_granularity);
    assert!(caps.supports_oauth_linking);
    assert!(!caps.supports_delta_cursor);
    assert_eq!(caps.score_max, 10);
    assert!((caps.score_step - 1.0).abs() < f32::EPSILON);

    let auth = TrackerAuthContext {
        account_handle: "trakt_tester".into(),
        access_token: "trakt-token-1".into(),
        ..Default::default()
    };

    // 2. Watermark (SHOW, MOVIE, and ANIME rejection)
    let wm_show = lib_client
        .get_activity_watermark(GetActivityWatermarkRequest {
            auth: MessageField::some(auth.clone()),
            domains: vec![EnumValue::from(MediaDomain::MEDIA_DOMAIN_SHOW)],
            ..Default::default()
        })
        .await
        .expect("show watermark")
        .into_view()
        .to_owned_message();
    assert_eq!(wm_show.watermark, "2025-05-05T14:00:00Z");

    let wm_movie = lib_client
        .get_activity_watermark(GetActivityWatermarkRequest {
            auth: MessageField::some(auth.clone()),
            domains: vec![EnumValue::from(MediaDomain::MEDIA_DOMAIN_MOVIE)],
            ..Default::default()
        })
        .await
        .expect("movie watermark")
        .into_view()
        .to_owned_message();
    assert_eq!(wm_movie.watermark, "2025-05-04T09:00:00Z");

    let anime_wm_err = lib_client
        .get_activity_watermark(GetActivityWatermarkRequest {
            auth: MessageField::some(auth.clone()),
            domains: vec![EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME)],
            ..Default::default()
        })
        .await
        .expect_err("ANIME watermark must fail");
    assert_eq!(anime_wm_err.code, ErrorCode::InvalidArgument);

    // 3. Pull SHOW entries (verifying episode granularity + ratings + watchlist)
    let shows_resp = lib_client
        .list_remote_entries(ListRemoteEntriesRequest {
            auth: MessageField::some(auth.clone()),
            domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_SHOW),
            ..Default::default()
        })
        .await
        .expect("list shows")
        .into_view()
        .to_owned_message();
    assert_eq!(shows_resp.entries.len(), 3);

    let severance = shows_resp
        .entries
        .iter()
        .find(|e| {
            e.external_id
                .as_option()
                .is_some_and(|id| id.value == "158947")
        })
        .expect("Severance present");
    assert_eq!(
        severance.status,
        EnumValue::from(WatchStatus::WATCH_STATUS_WATCHING)
    );
    assert_eq!(severance.progress_count, 2);
    assert_eq!(severance.watched_episodes.len(), 3);
    assert_eq!(severance.score_normalized, Some(90));
    assert!(severance.watched_episodes.iter().any(|ep| {
        ep.season_number == Some(0)
            && ep.episode_number == 1
            && ep.kind == EnumValue::from(EpisodeKind::EPISODE_KIND_SPECIAL)
    }));

    let chernobyl = shows_resp
        .entries
        .iter()
        .find(|e| {
            e.external_id
                .as_option()
                .is_some_and(|id| id.value == "139045")
        })
        .expect("Chernobyl present");
    assert_eq!(
        chernobyl.status,
        EnumValue::from(WatchStatus::WATCH_STATUS_COMPLETED)
    );
    assert_eq!(chernobyl.score_normalized, Some(100));

    let andor = shows_resp
        .entries
        .iter()
        .find(|e| {
            e.external_id
                .as_option()
                .is_some_and(|id| id.value == "141918")
        })
        .expect("Andor present");
    assert_eq!(
        andor.status,
        EnumValue::from(WatchStatus::WATCH_STATUS_PLAN_TO_WATCH)
    );

    // Pull MOVIE entries
    let movies_resp = lib_client
        .list_remote_entries(ListRemoteEntriesRequest {
            auth: MessageField::some(auth.clone()),
            domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_MOVIE),
            ..Default::default()
        })
        .await
        .expect("list movies")
        .into_view()
        .to_owned_message();
    assert_eq!(movies_resp.entries.len(), 2);

    // Delta cursor is unimplemented on Trakt v2
    let delta_err = lib_client
        .list_remote_delta(ListRemoteDeltaRequest {
            auth: MessageField::some(auth.clone()),
            domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_SHOW),
            since_cursor: "2025-05-01T00:00:00Z".into(),
            ..Default::default()
        })
        .await
        .expect_err("Trakt delta must be unimplemented");
    assert_eq!(delta_err.code, ErrorCode::Unimplemented);

    // 4. UpsertRemoteEntries: episode-granular history + watchlist + ratings + rejection of PAUSED
    let upsert = lib_client
        .upsert_remote_entries(UpsertRemoteEntriesRequest {
            auth: MessageField::some(auth.clone()),
            entries: vec![
                RemoteLibraryEntry {
                    external_id: MessageField::some(ExternalId {
                        provider: "trakt".into(),
                        domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_SHOW),
                        value: "158947".into(),
                        confidence: 1.0,
                        source_plugin_id: "library_trakt".into(),
                        ..Default::default()
                    }),
                    status: EnumValue::from(WatchStatus::WATCH_STATUS_WATCHING),
                    progress_count: 2,
                    watched_episodes: vec![
                        EpisodeRef {
                            kind: EnumValue::from(EpisodeKind::EPISODE_KIND_REGULAR),
                            season_number: Some(1),
                            episode_number: 3,
                            ..Default::default()
                        },
                        EpisodeRef {
                            kind: EnumValue::from(EpisodeKind::EPISODE_KIND_REGULAR),
                            season_number: Some(1),
                            episode_number: 4,
                            ..Default::default()
                        },
                    ],
                    score_normalized: Some(90),
                    ..Default::default()
                },
                RemoteLibraryEntry {
                    external_id: MessageField::some(ExternalId {
                        provider: "trakt".into(),
                        domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_MOVIE),
                        value: "216143".into(),
                        confidence: 1.0,
                        source_plugin_id: "library_trakt".into(),
                        ..Default::default()
                    }),
                    status: EnumValue::from(WatchStatus::WATCH_STATUS_PLAN_TO_WATCH),
                    ..Default::default()
                },
                // Unsupported PAUSED status must be rejected cleanly
                RemoteLibraryEntry {
                    external_id: MessageField::some(ExternalId {
                        provider: "trakt".into(),
                        domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_SHOW),
                        value: "999111".into(),
                        confidence: 1.0,
                        source_plugin_id: "library_trakt".into(),
                        ..Default::default()
                    }),
                    status: EnumValue::from(WatchStatus::WATCH_STATUS_PAUSED),
                    ..Default::default()
                },
            ],
            ..Default::default()
        })
        .await
        .expect("upsert")
        .into_view()
        .to_owned_message();
    assert_eq!(upsert.saved.len(), 2);
    assert_eq!(upsert.failed_external_ids, vec!["999111".to_owned()]);

    let hist = state.history_payloads.lock().await;
    assert_eq!(hist.len(), 1);
    assert_eq!(hist[0]["shows"][0]["ids"]["trakt"], 158947);
    assert_eq!(hist[0]["shows"][0]["seasons"][0]["number"], 1);
    assert_eq!(
        hist[0]["shows"][0]["seasons"][0]["episodes"][0]["number"],
        3
    );
    assert_eq!(
        hist[0]["shows"][0]["seasons"][0]["episodes"][1]["number"],
        4
    );
    drop(hist);

    let wl = state.watchlist_payloads.lock().await;
    assert_eq!(wl.len(), 1);
    assert_eq!(wl[0]["movies"][0]["ids"]["trakt"], 216143);
    drop(wl);

    let rt = state.ratings_payloads.lock().await;
    assert_eq!(rt.len(), 1);
    assert_eq!(rt[0]["shows"][0]["rating"], 9);
    drop(rt);

    // 5. DeleteRemoteEntries hits both history/remove and watchlist/remove
    let del = lib_client
        .delete_remote_entries(DeleteRemoteEntriesRequest {
            auth: MessageField::some(auth),
            external_ids: vec![
                ExternalId {
                    provider: "trakt".into(),
                    domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_SHOW),
                    value: "158947".into(),
                    confidence: 1.0,
                    source_plugin_id: "library_trakt".into(),
                    ..Default::default()
                },
                ExternalId {
                    provider: "trakt".into(),
                    domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_MOVIE),
                    value: "216143".into(),
                    confidence: 1.0,
                    source_plugin_id: "library_trakt".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        })
        .await
        .expect("delete")
        .into_view()
        .to_owned_message();
    assert_eq!(
        del.deleted_external_ids,
        vec!["158947".to_owned(), "216143".to_owned()]
    );
    assert_eq!(state.history_remove_payloads.lock().await.len(), 1);
    assert_eq!(state.watchlist_remove_payloads.lock().await.len(), 1);

    // 6. OAuth Start, Exchange, and Refresh
    let start_oauth = lib_client
        .start_tracker_o_auth(StartTrackerOAuthRequest {
            redirect_uri: "https://suyori.example.invalid/oauth/trakt".into(),
            state: "trakt-state-1".into(),
            ..Default::default()
        })
        .await
        .expect("start oauth")
        .into_view()
        .to_owned_message();
    let parsed = Url::parse(&start_oauth.authorization_url).expect("valid url");
    let q: HashMap<String, String> = parsed.query_pairs().into_owned().collect();
    assert_eq!(q.get("client_id").map(String::as_str), Some("trakt-cid"));
    assert_eq!(q.get("response_type").map(String::as_str), Some("code"));
    assert_eq!(q.get("state").map(String::as_str), Some("trakt-state-1"));

    let exchange = lib_client
        .exchange_tracker_o_auth(ExchangeTrackerOAuthRequest {
            code: "trakt-auth-code".into(),
            redirect_uri: "https://suyori.example.invalid/oauth/trakt".into(),
            ..Default::default()
        })
        .await
        .expect("exchange oauth")
        .into_view()
        .to_owned_message();
    let ex_auth = exchange.auth.into_option().expect("auth");
    assert_eq!(ex_auth.access_token, "trakt-token-1");
    assert_eq!(ex_auth.refresh_token, "trakt-refresh-1");
    assert_eq!(ex_auth.account_handle, "trakt_tester");
    assert!(ex_auth.expires_at.is_set());

    let refresh = lib_client
        .refresh_tracker_o_auth(RefreshTrackerOAuthRequest {
            refresh_token: "trakt-refresh-1".into(),
            ..Default::default()
        })
        .await
        .expect("refresh oauth")
        .into_view()
        .to_owned_message();
    let ref_auth = refresh.auth.into_option().expect("refreshed auth");
    assert_eq!(ref_auth.access_token, "trakt-token-2");
    assert_eq!(ref_auth.refresh_token, "trakt-refresh-2");
    assert_eq!(ref_auth.account_handle, "trakt_tester");
    assert!(ref_auth.expires_at.is_set());

    // 7. Trakt X-Ratelimit JSON header surfaced via GetRateLimitStatus
    let limits = plugin_client
        .get_rate_limit_status(GetRateLimitStatusRequest::default())
        .await
        .expect("rate limits")
        .into_view()
        .to_owned_message();
    assert_eq!(limits.buckets.len(), 1);
    assert_eq!(limits.buckets[0].bucket_name, "AUTHED_API_GET_LIMIT");
    assert_eq!(limits.buckets[0].limit, 1000);
    assert_eq!(limits.buckets[0].remaining, 994);
    assert!(limits.buckets[0].reset_at.is_set());

    handle.abort();
    let _ = std::fs::remove_dir_all(&dir);
}
