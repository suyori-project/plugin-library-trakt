//! End-to-end ConnectRPC checks against the independent Trakt executable.
#[path = "support/push.rs"]
mod push;
#[path = "support/read.rs"]
mod read;
#[path = "support/wire.rs"]
mod wire;

use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use ring::digest::{SHA256, digest};
use serde_json::{Value, json};
use url::Url;
use wire::Wire;
const SHOW: &str = "MEDIA_DOMAIN_SHOW";
const MOVIE: &str = "MEDIA_DOMAIN_MOVIE";
const STAMP: &str = "2026-07-03T09:00:00Z";
const REDIRECT: &str = "https://example.invalid/auth/trakt?flow=callback";

fn activity(w: &Wire) {
    w.queue(
        200,
        json!({"all":STAMP,"movies":{"watched_at":STAMP},
        "episodes":{"watched_at":STAMP},"shows":{"rated_at":"2026-07-02T10:00:00Z"}}),
    );
}

fn watched() -> Value {
    serde_json::from_str(include_str!("fixtures/watched-shows.json")).expect("public capture")
}

fn movie(id: u64) -> Value {
    json!({"movie":{"ids":{"trakt":id}},"plays":1,"last_watched_at":STAMP})
}

fn key(domain: &str, id: u64) -> Value {
    json!({"provider":"trakt","domain":domain,"value":id.to_string()})
}

#[tokio::test]
async fn lifecycle_statuses_and_recovery_are_remote() {
    let w = Wire::new().await;
    assert_eq!(
        w.rpc("GetManifest", json!({})).await["manifest"]["id"],
        "library_trakt"
    );
    let cap = &w.rpc("GetLibraryCapabilities", json!({})).await["capabilities"];
    assert_eq!(cap["supportedDomains"], json!([SHOW, MOVIE]));
    assert_eq!(
        cap["supportedStatuses"],
        json!([
            "WATCH_STATUS_WATCHING",
            "WATCH_STATUS_COMPLETED",
            "WATCH_STATUS_PLAN_TO_WATCH"
        ])
    );
    assert_eq!(cap["supportsEpisodeGranularity"], true);
    assert_eq!(cap["supportsOauthLinking"], true);
    assert_eq!(cap["nativeIdProvider"], "trakt");
    assert_eq!(
        cap["supportedIdProviders"],
        json!([
            "trakt",
            "trakt_id",
            "imdb",
            "tmdb",
            "tvdb",
            "trakt_slug",
            "slug",
            "themoviedb",
            "thetvdb",
            "imdb_id",
            "tmdb_id",
            "tvdb_id"
        ])
    );
    for (status, state) in [
        (200, "HEALTH_STATE_HEALTHY"),
        (401, "HEALTH_STATE_UNHEALTHY"),
        (403, "HEALTH_STATE_UNHEALTHY"),
        (429, "HEALTH_STATE_DEGRADED"),
        (503, "HEALTH_STATE_UNHEALTHY"),
        (200, "HEALTH_STATE_HEALTHY"),
    ] {
        w.queue(status, json!([{"slug":"drama","name":"Drama"}]));
        assert_eq!(w.rpc("HealthCheck", json!({})).await["state"], state);
    }
    assert!(
        w.calls()
            .iter()
            .all(|c| c.path == "/genres/shows" && c.profile == "anonymous")
    );
    for (status, code) in [
        (401, "unauthenticated"),
        (403, "permission_denied"),
        (422, "invalid_argument"),
        (429, "resource_exhausted"),
        (503, "unavailable"),
    ] {
        w.queue(status, json!({"error":"provider details"}));
        let out = w.library("GetActivityWatermark", json!({})).await;
        assert_eq!(out["code"], code);
        assert!(!out.to_string().contains("provider details"));
        if status == 429 {
            let rate = w.rpc("GetRateLimitStatus", json!({})).await;
            assert!(rate["buckets"][0]["resetAt"].is_string());
        }
    }
    activity(&w);
    assert_eq!(
        w.library("GetActivityWatermark", json!({"domains":[SHOW]}))
            .await["watermark"],
        STAMP
    );
    let rate = w.rpc("GetRateLimitStatus", json!({})).await;
    assert_eq!(rate["buckets"][0]["remaining"], 488);
    assert_eq!(rate["buckets"][0]["bucketName"], "AUTHED_API_GET_LIMIT");
    assert!(
        w.calls()
            .iter()
            .all(|c| c.path == "/sync/last_activities" && c.profile == "a")
    );
    assert_eq!(
        w.rpc("GetActivityWatermark", json!({})).await["code"],
        "unauthenticated"
    );
    assert_eq!(
        w.library(
            "GetActivityWatermark",
            json!({"domains":["MEDIA_DOMAIN_ANIME"]})
        )
        .await["code"],
        "invalid_argument"
    );
    assert!(w.calls().is_empty());
}

fn grant(profile: &str) -> Value {
    json!({"token_type":"bearer","expires_in":86400,"created_at":1782981600,
        "access_token":profile,"refresh_token":format!("next-{profile}")})
}

#[tokio::test]
async fn pkce_is_per_flow_and_survives_a_restart_and_reverse_callbacks() {
    let mut w = Wire::new().await;
    let mut flows = Vec::new();
    for profile in ["alice", "bob"] {
        let state = format!("state-{profile}");
        let start = w
            .rpc(
                "StartTrackerOAuth",
                json!({"state":state,"redirectUri":REDIRECT}),
            )
            .await;
        let url =
            Url::parse(start["authorizationUrl"].as_str().expect("authorization")).expect("URL");
        let query = url
            .query_pairs()
            .into_owned()
            .collect::<std::collections::HashMap<_, _>>();
        assert_eq!(query["response_type"], "code");
        assert_eq!(query["client_id"], "fixture");
        assert_eq!(query["redirect_uri"], REDIRECT);
        assert_eq!(query["state"], state);
        assert_eq!(query["code_challenge_method"], "S256");
        let context = start["flowContext"]
            .as_str()
            .expect("opaque context")
            .to_owned();
        let verifier = STANDARD.decode(&context).expect("encoded context");
        assert_eq!(verifier.len(), 43);
        assert!(
            query["code_challenge"] == URL_SAFE_NO_PAD.encode(digest(&SHA256, &verifier).as_ref())
        );
        assert!(
            !url.as_str()
                .contains(std::str::from_utf8(&verifier).expect("PKCE"))
        );
        flows.push((profile, context, verifier));
    }
    assert!(flows[0].1 != flows[1].1);
    w.restart().await;
    for (profile, context, verifier) in flows.into_iter().rev() {
        w.queue(200, grant(profile));
        w.queue(200, json!({"user":{"username":profile}}));
        let exchanged = w
            .rpc(
                "ExchangeTrackerOAuth",
                json!({"code":"callback","redirectUri":REDIRECT,"flowContext":context}),
            )
            .await;
        assert!(exchanged["auth"]["accountHandle"] == profile);
        let calls = w.calls();
        assert_eq!(calls[0].path, "/oauth/token");
        assert_eq!(calls[0].data["redirect_uri"], REDIRECT);
        assert_eq!(calls[0].data["grant_type"], "authorization_code");
        assert!(
            calls[0].data["code_verifier"]
                .as_str()
                .is_some_and(|s| s.as_bytes() == verifier)
        );
        assert_eq!(calls[1].path, "/users/settings");
        assert_eq!(calls[1].profile, if profile == "alice" { "a" } else { "b" });
    }
    w.queue(200, grant("rotated"));
    let refresh = w
        .rpc(
            "RefreshTrackerOAuth",
            json!({"refreshToken":"original","redirectUri":REDIRECT}),
        )
        .await;
    assert!(
        refresh["auth"]["accessToken"] == "rotated"
            && refresh["auth"]["refreshToken"] == "next-rotated"
    );
    assert!(refresh["auth"]["expiresAt"].is_string());
    let calls = w.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].path, "/oauth/token");
    assert_eq!(calls[0].data["grant_type"], "refresh_token");
    assert_eq!(calls[0].data["redirect_uri"], REDIRECT);
    assert!(calls[0].data.get("code_verifier").is_none());
}

#[tokio::test]
async fn oauth_rejects_missing_context_or_unregistered_redirects() {
    let w = Wire::new().await;
    for (rpc, body) in [
        ("StartTrackerOAuth", json!({"redirectUri":REDIRECT})),
        (
            "StartTrackerOAuth",
            json!({"redirectUri":"https://localhost/cb","state":"flow"}),
        ),
        (
            "ExchangeTrackerOAuth",
            json!({"code":"value","redirectUri":REDIRECT}),
        ),
        ("RefreshTrackerOAuth", json!({"refreshToken":"value"})),
        (
            "RefreshTrackerOAuth",
            json!({"refreshToken":"value","redirectUri":"urn:ietf:wg:oauth:2.0:oob"}),
        ),
    ] {
        assert_eq!(w.rpc(rpc, body).await["code"], "invalid_argument");
    }
    assert!(w.calls().is_empty());
    w.queue(400, json!({"error":"invalid_grant"}));
    let input = json!({"refreshToken":"value","redirectUri":REDIRECT});
    assert_eq!(
        w.rpc("RefreshTrackerOAuth", input.clone()).await["code"],
        "unauthenticated"
    );
    w.queue(
        200,
        json!({"token_type":"bearer","expires_in":3600,"access_token":"partial"}),
    );
    assert_eq!(
        w.rpc("RefreshTrackerOAuth", input).await["code"],
        "unavailable"
    );
    assert_eq!(w.calls().len(), 2);
}
