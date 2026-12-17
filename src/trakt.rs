//! Trakt API v2 & OAuth 2.0 protocol client supporting `SHOW` and `MOVIE` domains.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use serde_json::{Map, Value, json};
use suyori_contracts::buffa::{EnumValue, MessageField};
use suyori_contracts::buffa_types::google::protobuf::Timestamp;
use suyori_contracts::suyori::common::v1::{
    EpisodeKind, EpisodeRef, ExternalId, MediaDomain, WatchStatus,
};
use suyori_contracts::suyori::plugin::v1::{RateLimitBucket, RemoteLibraryEntry};
use thiserror::Error;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use tokio::sync::RwLock;
use url::Url;

use crate::config::TraktConfig;
use crate::service::PLUGIN_ID;

/// Default rate-limit bucket identifier reported in `GetRateLimitStatus`.
pub const DEFAULT_RATE_LIMIT_BUCKET: &str = "trakt_api_v2";
/// Canonical provider namespace identifier used in `ExternalId.provider`.
pub const TRAKT_PROVIDER: &str = "trakt";
/// Trakt API protocol version header value.
pub const TRAKT_API_VERSION: &str = "2";

/// Live Trakt HTTP rate-limit snapshot parsed from `X-Ratelimit` or standard headers.
#[derive(Debug, Clone)]
pub struct RateLimitSnapshot {
    /// Bucket name (from Trakt's `X-Ratelimit` JSON `name` field or default).
    pub bucket_name: String,
    /// Request quota per window.
    pub limit: u32,
    /// Remaining requests in the current window.
    pub remaining: u32,
    /// Optional window reset timestamp.
    pub reset_at: Option<Timestamp>,
}

impl RateLimitSnapshot {
    /// Convert to Suyori's Protobuf [`RateLimitBucket`].
    pub fn to_proto(&self) -> RateLimitBucket {
        RateLimitBucket {
            bucket_name: self.bucket_name.clone(),
            limit: self.limit,
            remaining: self.remaining,
            reset_at: self
                .reset_at
                .clone()
                .map(MessageField::some)
                .unwrap_or_else(MessageField::none),
            ..Default::default()
        }
    }
}

/// Errors raised while communicating with Trakt v2 REST or OAuth endpoints.
#[derive(Debug, Error)]
pub enum TraktError {
    /// Caller supplied invalid input.
    #[error("invalid Trakt request parameter: {0}")]
    InvalidArgument(String),

    /// Missing or invalid authentication context.
    #[error("Trakt authentication required or rejected: {0}")]
    Unauthenticated(String),

    /// Required plugin configuration is missing (e.g., `TRAKT_CLIENT_ID` or client secret).
    #[error("Trakt plugin precondition not met: {0}")]
    FailedPrecondition(String),

    /// Upstream Trakt rate limit exceeded (HTTP 429).
    #[error("Trakt rate limit exceeded: {0}")]
    RateLimited(String),

    /// Upstream HTTP or JSON decoding error.
    #[error("Trakt upstream error: {0}")]
    Upstream(String),
}

/// Supported Trakt media domains (`SHOW` and `MOVIE` only; `ANIME` is rejected).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TraktDomain {
    /// Non-anime TV shows (`/sync/watched/shows`, `/sync/watchlist/shows`).
    Show,
    /// Non-anime movies (`/sync/watched/movies`, `/sync/watchlist/movies`).
    Movie,
}

impl TraktDomain {
    /// Convert a Suyori [`MediaDomain`] into a [`TraktDomain`].
    pub fn from_proto(domain: EnumValue<MediaDomain>) -> Result<Self, TraktError> {
        match domain {
            EnumValue::Known(MediaDomain::MEDIA_DOMAIN_SHOW) => Ok(Self::Show),
            EnumValue::Known(MediaDomain::MEDIA_DOMAIN_MOVIE) => Ok(Self::Movie),
            _ => Err(TraktError::InvalidArgument(
                "library_trakt only supports MEDIA_DOMAIN_SHOW and MEDIA_DOMAIN_MOVIE".into(),
            )),
        }
    }

    /// Convert back to Suyori's [`MediaDomain`].
    pub const fn to_proto(self) -> MediaDomain {
        match self {
            Self::Show => MediaDomain::MEDIA_DOMAIN_SHOW,
            Self::Movie => MediaDomain::MEDIA_DOMAIN_MOVIE,
        }
    }
}

#[derive(Debug, Deserialize)]
struct FlexibleId(Value);

impl FlexibleId {
    fn as_id_string(&self) -> Option<String> {
        match &self.0 {
            Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_owned()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
struct TraktLastActivities {
    #[serde(default)]
    all: Option<String>,
    #[serde(default)]
    movies: Option<TraktActivityTimestamps>,
    #[serde(default)]
    episodes: Option<TraktActivityTimestamps>,
    #[serde(default)]
    shows: Option<TraktActivityTimestamps>,
}

#[derive(Debug, Default, Deserialize)]
struct TraktActivityTimestamps {
    #[serde(default)]
    watched_at: Option<String>,
    #[serde(default)]
    collected_at: Option<String>,
    #[serde(default)]
    rated_at: Option<String>,
    #[serde(default)]
    watchlisted_at: Option<String>,
    #[serde(default)]
    paused_at: Option<String>,
    #[serde(default)]
    hidden_at: Option<String>,
}

impl TraktActivityTimestamps {
    fn all_timestamps(&self) -> impl Iterator<Item = &str> {
        [
            self.watched_at.as_deref(),
            self.collected_at.as_deref(),
            self.rated_at.as_deref(),
            self.watchlisted_at.as_deref(),
            self.paused_at.as_deref(),
            self.hidden_at.as_deref(),
        ]
        .into_iter()
        .flatten()
    }
}

#[derive(Debug, Default, Deserialize)]
struct TraktIds {
    #[serde(default)]
    trakt: Option<FlexibleId>,
    #[serde(default)]
    slug: Option<FlexibleId>,
    #[serde(default)]
    imdb: Option<FlexibleId>,
    #[serde(default)]
    tmdb: Option<FlexibleId>,
    #[serde(default)]
    tvdb: Option<FlexibleId>,
}

#[derive(Debug, Default, Deserialize)]
struct TraktShowObject {
    #[serde(default)]
    aired_episodes: Option<u32>,
    #[serde(default)]
    ids: TraktIds,
}

#[derive(Debug, Default, Deserialize)]
struct TraktMovieObject {
    #[serde(default)]
    ids: TraktIds,
}

#[derive(Debug, Deserialize)]
struct TraktWatchedShow {
    #[serde(default)]
    last_watched_at: Option<String>,
    #[serde(default)]
    last_updated_at: Option<String>,
    show: TraktShowObject,
    #[serde(default)]
    seasons: Vec<TraktWatchedSeason>,
}

#[derive(Debug, Deserialize)]
struct TraktWatchedSeason {
    number: u32,
    #[serde(default)]
    episodes: Vec<TraktWatchedEpisode>,
}

#[derive(Debug, Deserialize)]
struct TraktWatchedEpisode {
    number: u32,
    #[serde(default)]
    last_watched_at: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TraktWatchedMovie {
    #[serde(default)]
    last_watched_at: Option<String>,
    #[serde(default)]
    last_updated_at: Option<String>,
    movie: TraktMovieObject,
}

#[derive(Debug, Deserialize)]
struct TraktWatchlistItem {
    #[serde(default)]
    id: Option<FlexibleId>,
    #[serde(default)]
    listed_at: Option<String>,
    #[serde(default)]
    show: Option<TraktShowObject>,
    #[serde(default)]
    movie: Option<TraktMovieObject>,
}

#[derive(Debug, Deserialize)]
struct TraktRatingItem {
    rating: u32,
    #[serde(default)]
    rated_at: Option<String>,
    #[serde(default)]
    show: Option<TraktShowObject>,
    #[serde(default)]
    movie: Option<TraktMovieObject>,
}

#[derive(Debug, Default, Deserialize)]
struct TraktSyncResponse {
    #[serde(default)]
    not_found: Option<TraktNotFound>,
}

#[derive(Debug, Default, Deserialize)]
struct TraktNotFound {
    #[serde(default)]
    shows: Vec<TraktNotFoundItem>,
    #[serde(default)]
    movies: Vec<TraktNotFoundItem>,
}

#[derive(Debug, Default, Deserialize)]
struct TraktNotFoundItem {
    #[serde(default)]
    ids: TraktIds,
}

#[derive(Debug, Default, Deserialize)]
struct TraktUserSettingsResponse {
    #[serde(default)]
    user: Option<TraktUserNode>,
}

#[derive(Debug, Default, Deserialize)]
struct TraktUserNode {
    #[serde(default)]
    username: Option<String>,
    #[serde(default)]
    ids: Option<TraktUserIds>,
}

#[derive(Debug, Default, Deserialize)]
struct TraktUserIds {
    #[serde(default)]
    slug: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TraktRateLimitHeader {
    #[serde(default)]
    name: Option<String>,
    limit: u32,
    remaining: u32,
    #[serde(default)]
    until: Option<String>,
}

/// Trakt OAuth 2.0 token response payload.
#[derive(Debug, Deserialize)]
pub struct TraktOAuthTokenResponse {
    /// Bearer access token issued by Trakt.
    pub access_token: String,
    /// Optional refresh token for rotation.
    #[serde(default)]
    pub refresh_token: Option<String>,
    /// Token lifetime in seconds.
    #[serde(default)]
    pub expires_in: Option<u64>,
    /// Optional Unix epoch timestamp when token was created.
    #[serde(default)]
    pub created_at: Option<i64>,
}

/// Probe Trakt API v2 reachability for `PluginService::HealthCheck`.
pub async fn probe_health(
    client: &reqwest::Client,
    config: &TraktConfig,
    rate_limit: &RwLock<Option<RateLimitSnapshot>>,
) -> Result<(), TraktError> {
    let url = format!(
        "{}/sync/last_activities",
        config.api_base.trim_end_matches('/')
    );
    let mut req = client
        .get(&url)
        .header(reqwest::header::ACCEPT, "application/json")
        .header("trakt-api-version", TRAKT_API_VERSION);
    if let Some(client_id) = config
        .client_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        req = req.header("trakt-api-key", client_id);
    }

    let response = req
        .send()
        .await
        .map_err(|err| TraktError::Upstream(format!("Trakt health probe failed: {err}")))?;

    record_rate_limit(response.headers(), rate_limit).await;

    let status = response.status();
    if status.is_success() || status.as_u16() == 401 || status.as_u16() == 403 {
        return Ok(());
    }
    if status.as_u16() == 429 {
        return Err(TraktError::RateLimited(
            "Trakt API returned HTTP 429 during health probe".into(),
        ));
    }
    Err(TraktError::Upstream(format!(
        "Trakt health probe returned HTTP {}",
        status.as_u16()
    )))
}

/// Fetch activity watermark from `GET /sync/last_activities`, scoped to requested domains.
pub async fn fetch_activity_watermark(
    client: &reqwest::Client,
    config: &TraktConfig,
    access_token: &str,
    domains: &[EnumValue<MediaDomain>],
    rate_limit: &RwLock<Option<RateLimitSnapshot>>,
) -> Result<String, TraktError> {
    let client_id = require_client_id(config)?;
    let token = require_access_token(access_token)?;

    let mut requested = Vec::new();
    for &d in domains {
        requested.push(TraktDomain::from_proto(d)?);
    }

    let url = format!(
        "{}/sync/last_activities",
        config.api_base.trim_end_matches('/')
    );
    let response = trakt_get(client, &url, client_id, token)
        .send()
        .await
        .map_err(|err| {
            TraktError::Upstream(format!("Trakt /sync/last_activities failed: {err}"))
        })?;

    record_rate_limit(response.headers(), rate_limit).await;
    let body: TraktLastActivities = decode_json_response(response, "/sync/last_activities").await?;

    if requested.is_empty() {
        let mut candidates: Vec<&str> = Vec::new();
        if let Some(all) = body.all.as_deref() {
            candidates.push(all);
        }
        if let Some(m) = body.movies.as_ref() {
            candidates.extend(m.all_timestamps());
        }
        if let Some(s) = body.shows.as_ref() {
            candidates.extend(s.all_timestamps());
        }
        if let Some(e) = body.episodes.as_ref() {
            candidates.extend(e.all_timestamps());
        }
        return Ok(latest_iso_timestamp(candidates.into_iter())
            .map(|(_, raw)| raw)
            .unwrap_or_default());
    }

    let mut candidates: Vec<&str> = Vec::new();
    for domain in requested {
        match domain {
            TraktDomain::Movie => {
                if let Some(m) = body.movies.as_ref() {
                    candidates.extend(m.all_timestamps());
                }
            }
            TraktDomain::Show => {
                if let Some(s) = body.shows.as_ref() {
                    candidates.extend(s.all_timestamps());
                }
                if let Some(e) = body.episodes.as_ref() {
                    candidates.extend(e.all_timestamps());
                }
            }
        }
    }

    if let Some((_, best)) = latest_iso_timestamp(candidates.into_iter()) {
        return Ok(best);
    }

    Ok(body.all.unwrap_or_default())
}

/// Pull watched, watchlist, and optional ratings entries for `SHOW` or `MOVIE`.
pub async fn fetch_domain_entries(
    client: &reqwest::Client,
    config: &TraktConfig,
    access_token: &str,
    domain: TraktDomain,
    rate_limit: &RwLock<Option<RateLimitSnapshot>>,
) -> Result<(Vec<RemoteLibraryEntry>, String), TraktError> {
    let client_id = require_client_id(config)?;
    let token = require_access_token(access_token)?;

    match domain {
        TraktDomain::Show => fetch_show_entries(client, config, client_id, token, rate_limit).await,
        TraktDomain::Movie => {
            fetch_movie_entries(client, config, client_id, token, rate_limit).await
        }
    }
}

async fn fetch_show_entries(
    client: &reqwest::Client,
    config: &TraktConfig,
    client_id: &str,
    token: &str,
    rate_limit: &RwLock<Option<RateLimitSnapshot>>,
) -> Result<(Vec<RemoteLibraryEntry>, String), TraktError> {
    let base = config.api_base.trim_end_matches('/');

    let watched_url = format!("{base}/sync/watched/shows?extended=full");
    let watched_resp = trakt_get(client, &watched_url, client_id, token)
        .send()
        .await
        .map_err(|err| TraktError::Upstream(format!("Trakt /sync/watched/shows failed: {err}")))?;
    record_rate_limit(watched_resp.headers(), rate_limit).await;
    let watched_shows: Vec<TraktWatchedShow> =
        decode_json_response(watched_resp, "/sync/watched/shows").await?;

    let watchlist_url = format!("{base}/sync/watchlist/shows");
    let watchlist_resp = trakt_get(client, &watchlist_url, client_id, token)
        .send()
        .await
        .map_err(|err| {
            TraktError::Upstream(format!("Trakt /sync/watchlist/shows failed: {err}"))
        })?;
    record_rate_limit(watchlist_resp.headers(), rate_limit).await;
    let watchlist_shows: Vec<TraktWatchlistItem> =
        decode_json_response(watchlist_resp, "/sync/watchlist/shows").await?;

    let ratings = fetch_optional_ratings(client, base, "shows", client_id, token, rate_limit).await;

    let mut entries_by_key: BTreeMap<String, RemoteLibraryEntry> = BTreeMap::new();
    let mut watermark_candidates = Vec::new();

    for item in watched_shows {
        let Some((provider, id_val)) = primary_external_id(&item.show.ids) else {
            continue;
        };

        let mut watched_episodes = Vec::new();
        let mut regular_count: u32 = 0;
        let mut episode_timestamps = Vec::new();

        for season in &item.seasons {
            let kind = if season.number == 0 {
                EpisodeKind::EPISODE_KIND_SPECIAL
            } else {
                EpisodeKind::EPISODE_KIND_REGULAR
            };
            for ep in &season.episodes {
                if season.number > 0 {
                    regular_count = regular_count.saturating_add(1);
                }
                if let Some(ts) = ep.last_watched_at.as_deref() {
                    episode_timestamps.push(ts.to_owned());
                }
                watched_episodes.push(EpisodeRef {
                    kind: EnumValue::from(kind),
                    season_number: Some(season.number),
                    episode_number: ep.number,
                    ..Default::default()
                });
            }
        }

        let status = match item.show.aired_episodes {
            Some(total) if total > 0 && regular_count >= total => {
                WatchStatus::WATCH_STATUS_COMPLETED
            }
            _ => WatchStatus::WATCH_STATUS_WATCHING,
        };

        let rating_info = ratings.get(&id_val);
        let score_normalized = rating_info.and_then(|(r, _)| trakt_rating_to_normalized(Some(*r)));

        let mut ts_candidates: Vec<&str> = Vec::new();
        if let Some(ts) = item.last_updated_at.as_deref() {
            ts_candidates.push(ts);
        }
        if let Some(ts) = item.last_watched_at.as_deref() {
            ts_candidates.push(ts);
        }
        if let Some((_, Some(ts))) = rating_info {
            ts_candidates.push(ts.as_str());
        }
        for ts in &episode_timestamps {
            ts_candidates.push(ts.as_str());
        }

        let latest = latest_iso_timestamp(ts_candidates.into_iter());
        let updated_at = match &latest {
            Some((dt, raw)) => {
                watermark_candidates.push(raw.clone());
                MessageField::some(Timestamp {
                    seconds: dt.unix_timestamp(),
                    nanos: 0,
                    ..Default::default()
                })
            }
            None => MessageField::none(),
        };

        let completed_at = if status == WatchStatus::WATCH_STATUS_COMPLETED {
            item.last_watched_at
                .as_deref()
                .and_then(parse_iso_timestamp)
                .map(|dt| Timestamp {
                    seconds: dt.unix_timestamp(),
                    nanos: 0,
                    ..Default::default()
                })
                .map(MessageField::some)
                .unwrap_or_else(MessageField::none)
        } else {
            MessageField::none()
        };

        let progress_count = if regular_count > 0 {
            regular_count
        } else {
            u32::try_from(watched_episodes.len()).unwrap_or(u32::MAX)
        };

        entries_by_key.insert(
            id_val.clone(),
            RemoteLibraryEntry {
                external_id: MessageField::some(ExternalId {
                    provider: provider.to_owned(),
                    domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_SHOW),
                    value: id_val.clone(),
                    confidence: 1.0,
                    source_plugin_id: PLUGIN_ID.to_owned(),
                    ..Default::default()
                }),
                status: EnumValue::from(status),
                progress_count,
                watched_episodes,
                rewatch_count: 0,
                score_normalized,
                started_at: MessageField::none(),
                completed_at,
                updated_at,
                notes: String::new(),
                is_private: false,
                custom_lists: Vec::new(),
                remote_entry_id: id_val,
                ..Default::default()
            },
        );
    }

    for item in watchlist_shows {
        let Some(show) = item.show.as_ref() else {
            continue;
        };
        let Some((provider, id_val)) = primary_external_id(&show.ids) else {
            continue;
        };
        if entries_by_key.contains_key(&id_val) {
            continue;
        }

        let rating_info = ratings.get(&id_val);
        let score_normalized = rating_info.and_then(|(r, _)| trakt_rating_to_normalized(Some(*r)));

        let latest = latest_iso_timestamp(
            [
                item.listed_at.as_deref(),
                rating_info.and_then(|(_, ts)| ts.as_deref()),
            ]
            .into_iter()
            .flatten(),
        );
        let updated_at = match &latest {
            Some((dt, raw)) => {
                watermark_candidates.push(raw.clone());
                MessageField::some(Timestamp {
                    seconds: dt.unix_timestamp(),
                    nanos: 0,
                    ..Default::default()
                })
            }
            None => MessageField::none(),
        };

        let remote_entry_id = item
            .id
            .as_ref()
            .and_then(FlexibleId::as_id_string)
            .unwrap_or_else(|| id_val.clone());

        entries_by_key.insert(
            id_val.clone(),
            RemoteLibraryEntry {
                external_id: MessageField::some(ExternalId {
                    provider: provider.to_owned(),
                    domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_SHOW),
                    value: id_val,
                    confidence: 1.0,
                    source_plugin_id: PLUGIN_ID.to_owned(),
                    ..Default::default()
                }),
                status: EnumValue::from(WatchStatus::WATCH_STATUS_PLAN_TO_WATCH),
                progress_count: 0,
                watched_episodes: Vec::new(),
                rewatch_count: 0,
                score_normalized,
                started_at: MessageField::none(),
                completed_at: MessageField::none(),
                updated_at,
                notes: String::new(),
                is_private: false,
                custom_lists: Vec::new(),
                remote_entry_id,
                ..Default::default()
            },
        );
    }

    let watermark = latest_iso_timestamp(watermark_candidates.iter().map(String::as_str))
        .map(|(_, raw)| raw)
        .unwrap_or_default();

    Ok((entries_by_key.into_values().collect(), watermark))
}

async fn fetch_movie_entries(
    client: &reqwest::Client,
    config: &TraktConfig,
    client_id: &str,
    token: &str,
    rate_limit: &RwLock<Option<RateLimitSnapshot>>,
) -> Result<(Vec<RemoteLibraryEntry>, String), TraktError> {
    let base = config.api_base.trim_end_matches('/');

    let watched_url = format!("{base}/sync/watched/movies");
    let watched_resp = trakt_get(client, &watched_url, client_id, token)
        .send()
        .await
        .map_err(|err| TraktError::Upstream(format!("Trakt /sync/watched/movies failed: {err}")))?;
    record_rate_limit(watched_resp.headers(), rate_limit).await;
    let watched_movies: Vec<TraktWatchedMovie> =
        decode_json_response(watched_resp, "/sync/watched/movies").await?;

    let watchlist_url = format!("{base}/sync/watchlist/movies");
    let watchlist_resp = trakt_get(client, &watchlist_url, client_id, token)
        .send()
        .await
        .map_err(|err| {
            TraktError::Upstream(format!("Trakt /sync/watchlist/movies failed: {err}"))
        })?;
    record_rate_limit(watchlist_resp.headers(), rate_limit).await;
    let watchlist_movies: Vec<TraktWatchlistItem> =
        decode_json_response(watchlist_resp, "/sync/watchlist/movies").await?;

    let ratings =
        fetch_optional_ratings(client, base, "movies", client_id, token, rate_limit).await;

    let mut entries_by_key: BTreeMap<String, RemoteLibraryEntry> = BTreeMap::new();
    let mut watermark_candidates = Vec::new();

    for item in watched_movies {
        let Some((provider, id_val)) = primary_external_id(&item.movie.ids) else {
            continue;
        };

        let rating_info = ratings.get(&id_val);
        let score_normalized = rating_info.and_then(|(r, _)| trakt_rating_to_normalized(Some(*r)));

        let latest = latest_iso_timestamp(
            [
                item.last_updated_at.as_deref(),
                item.last_watched_at.as_deref(),
                rating_info.and_then(|(_, ts)| ts.as_deref()),
            ]
            .into_iter()
            .flatten(),
        );
        let updated_at = match &latest {
            Some((dt, raw)) => {
                watermark_candidates.push(raw.clone());
                MessageField::some(Timestamp {
                    seconds: dt.unix_timestamp(),
                    nanos: 0,
                    ..Default::default()
                })
            }
            None => MessageField::none(),
        };

        let completed_at = item
            .last_watched_at
            .as_deref()
            .and_then(parse_iso_timestamp)
            .map(|dt| Timestamp {
                seconds: dt.unix_timestamp(),
                nanos: 0,
                ..Default::default()
            })
            .map(MessageField::some)
            .unwrap_or_else(MessageField::none);

        entries_by_key.insert(
            id_val.clone(),
            RemoteLibraryEntry {
                external_id: MessageField::some(ExternalId {
                    provider: provider.to_owned(),
                    domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_MOVIE),
                    value: id_val.clone(),
                    confidence: 1.0,
                    source_plugin_id: PLUGIN_ID.to_owned(),
                    ..Default::default()
                }),
                status: EnumValue::from(WatchStatus::WATCH_STATUS_COMPLETED),
                progress_count: 1,
                watched_episodes: Vec::new(),
                rewatch_count: 0,
                score_normalized,
                started_at: MessageField::none(),
                completed_at,
                updated_at,
                notes: String::new(),
                is_private: false,
                custom_lists: Vec::new(),
                remote_entry_id: id_val,
                ..Default::default()
            },
        );
    }

    for item in watchlist_movies {
        let Some(movie) = item.movie.as_ref() else {
            continue;
        };
        let Some((provider, id_val)) = primary_external_id(&movie.ids) else {
            continue;
        };
        if entries_by_key.contains_key(&id_val) {
            continue;
        }

        let rating_info = ratings.get(&id_val);
        let score_normalized = rating_info.and_then(|(r, _)| trakt_rating_to_normalized(Some(*r)));

        let latest = latest_iso_timestamp(
            [
                item.listed_at.as_deref(),
                rating_info.and_then(|(_, ts)| ts.as_deref()),
            ]
            .into_iter()
            .flatten(),
        );
        let updated_at = match &latest {
            Some((dt, raw)) => {
                watermark_candidates.push(raw.clone());
                MessageField::some(Timestamp {
                    seconds: dt.unix_timestamp(),
                    nanos: 0,
                    ..Default::default()
                })
            }
            None => MessageField::none(),
        };

        let remote_entry_id = item
            .id
            .as_ref()
            .and_then(FlexibleId::as_id_string)
            .unwrap_or_else(|| id_val.clone());

        entries_by_key.insert(
            id_val.clone(),
            RemoteLibraryEntry {
                external_id: MessageField::some(ExternalId {
                    provider: provider.to_owned(),
                    domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_MOVIE),
                    value: id_val,
                    confidence: 1.0,
                    source_plugin_id: PLUGIN_ID.to_owned(),
                    ..Default::default()
                }),
                status: EnumValue::from(WatchStatus::WATCH_STATUS_PLAN_TO_WATCH),
                progress_count: 0,
                watched_episodes: Vec::new(),
                rewatch_count: 0,
                score_normalized,
                started_at: MessageField::none(),
                completed_at: MessageField::none(),
                updated_at,
                notes: String::new(),
                is_private: false,
                custom_lists: Vec::new(),
                remote_entry_id,
                ..Default::default()
            },
        );
    }

    let watermark = latest_iso_timestamp(watermark_candidates.iter().map(String::as_str))
        .map(|(_, raw)| raw)
        .unwrap_or_default();

    Ok((entries_by_key.into_values().collect(), watermark))
}

async fn fetch_optional_ratings(
    client: &reqwest::Client,
    base: &str,
    segment: &str,
    client_id: &str,
    token: &str,
    rate_limit: &RwLock<Option<RateLimitSnapshot>>,
) -> BTreeMap<String, (u32, Option<String>)> {
    let url = format!("{base}/sync/ratings/{segment}");
    let Ok(resp) = trakt_get(client, &url, client_id, token).send().await else {
        return BTreeMap::new();
    };
    record_rate_limit(resp.headers(), rate_limit).await;
    if !resp.status().is_success() {
        return BTreeMap::new();
    }
    let Ok(items) = resp.json::<Vec<TraktRatingItem>>().await else {
        return BTreeMap::new();
    };

    let mut out = BTreeMap::new();
    for item in items {
        let ids = if segment == "shows" {
            item.show.as_ref().map(|s| &s.ids)
        } else {
            item.movie.as_ref().map(|m| &m.ids)
        };
        if let Some((_, id_val)) = ids.and_then(primary_external_id) {
            out.insert(id_val, (item.rating, item.rated_at));
        }
    }
    out
}

/// Push library updates to Trakt via `/sync/history`, `/sync/watchlist`, and `/sync/ratings`.
pub async fn upsert_entries(
    client: &reqwest::Client,
    config: &TraktConfig,
    access_token: &str,
    entries: &[RemoteLibraryEntry],
    rate_limit: &RwLock<Option<RateLimitSnapshot>>,
) -> Result<(Vec<RemoteLibraryEntry>, Vec<String>), TraktError> {
    let client_id = require_client_id(config)?;
    let token = require_access_token(access_token)?;

    let mut history_shows = Vec::new();
    let mut history_movies = Vec::new();
    let mut watchlist_shows = Vec::new();
    let mut watchlist_movies = Vec::new();
    let mut rating_shows = Vec::new();
    let mut rating_movies = Vec::new();

    let mut accepted = Vec::new();
    let mut failed_external_ids = Vec::new();

    for entry in entries {
        let Some(ext) = entry.external_id.as_option() else {
            tracing::warn!("skipping Trakt upsert entry without external_id");
            failed_external_ids.push(String::new());
            continue;
        };

        let Ok(domain) = TraktDomain::from_proto(ext.domain) else {
            tracing::warn!(
                external_id = %ext.value,
                "skipping Trakt upsert entry with unsupported MediaDomain"
            );
            failed_external_ids.push(ext.value.clone());
            continue;
        };

        let Some(ids_obj) = external_id_to_trakt_ids(ext) else {
            tracing::warn!(
                provider = %ext.provider,
                external_id = %ext.value,
                "skipping Trakt upsert entry with unrecognized external_id"
            );
            failed_external_ids.push(ext.value.clone());
            continue;
        };

        let status = match entry.status {
            EnumValue::Known(s) => s,
            EnumValue::Unknown(_) => {
                failed_external_ids.push(ext.value.clone());
                continue;
            }
        };

        // Strictly reject unsupported statuses (PAUSED, REWATCHING, DROPPED).
        if !matches!(
            status,
            WatchStatus::WATCH_STATUS_UNSPECIFIED
                | WatchStatus::WATCH_STATUS_WATCHING
                | WatchStatus::WATCH_STATUS_COMPLETED
                | WatchStatus::WATCH_STATUS_PLAN_TO_WATCH
        ) {
            tracing::warn!(
                external_id = %ext.value,
                status = ?status,
                "Trakt does not natively support this WatchStatus; rejecting entry push"
            );
            failed_external_ids.push(ext.value.clone());
            continue;
        }

        let mapped_rating = entry
            .score_normalized
            .and_then(normalized_score_to_trakt_rating);

        if status == WatchStatus::WATCH_STATUS_UNSPECIFIED && mapped_rating.is_none() {
            failed_external_ids.push(ext.value.clone());
            continue;
        }

        match status {
            WatchStatus::WATCH_STATUS_PLAN_TO_WATCH => {
                let item = json!({ "ids": ids_obj });
                match domain {
                    TraktDomain::Show => watchlist_shows.push(item),
                    TraktDomain::Movie => watchlist_movies.push(item),
                }
            }
            WatchStatus::WATCH_STATUS_COMPLETED | WatchStatus::WATCH_STATUS_WATCHING => {
                let watched_at = entry
                    .completed_at
                    .as_option()
                    .or_else(|| entry.updated_at.as_option())
                    .and_then(timestamp_to_rfc3339);

                match domain {
                    TraktDomain::Movie => {
                        let mut obj = Map::new();
                        obj.insert("ids".to_owned(), ids_obj.clone());
                        if let Some(ts) = watched_at {
                            obj.insert("watched_at".to_owned(), Value::String(ts));
                        }
                        history_movies.push(Value::Object(obj));
                    }
                    TraktDomain::Show => {
                        let mut obj = Map::new();
                        obj.insert("ids".to_owned(), ids_obj.clone());

                        let seasons_json = build_trakt_seasons_payload(
                            &entry.watched_episodes,
                            entry.progress_count,
                            status,
                            watched_at.as_deref(),
                        );
                        if let Some(seasons) = seasons_json {
                            obj.insert("seasons".to_owned(), Value::Array(seasons));
                        } else if let Some(ts) = watched_at {
                            obj.insert("watched_at".to_owned(), Value::String(ts));
                        }
                        history_shows.push(Value::Object(obj));
                    }
                }
            }
            WatchStatus::WATCH_STATUS_UNSPECIFIED => {}
            _ => {}
        }

        if let Some(rating) = mapped_rating {
            let item = json!({
                "rating": rating,
                "ids": ids_obj,
            });
            match domain {
                TraktDomain::Show => rating_shows.push(item),
                TraktDomain::Movie => rating_movies.push(item),
            }
        }

        accepted.push((ext.value.clone(), entry.clone()));
    }

    let base = config.api_base.trim_end_matches('/');
    let mut not_found_ids = BTreeSet::new();

    if !history_shows.is_empty() || !history_movies.is_empty() {
        let body = build_media_batch(history_shows, history_movies);
        let url = format!("{base}/sync/history");
        let response = trakt_post(client, &url, client_id, token)
            .json(&body)
            .send()
            .await
            .map_err(|err| TraktError::Upstream(format!("Trakt /sync/history failed: {err}")))?;
        record_rate_limit(response.headers(), rate_limit).await;
        let parsed: TraktSyncResponse =
            decode_optional_json_response(response, "/sync/history").await?;
        collect_not_found_ids(parsed.not_found.as_ref(), &mut not_found_ids);
    }

    if !watchlist_shows.is_empty() || !watchlist_movies.is_empty() {
        let body = build_media_batch(watchlist_shows, watchlist_movies);
        let url = format!("{base}/sync/watchlist");
        let response = trakt_post(client, &url, client_id, token)
            .json(&body)
            .send()
            .await
            .map_err(|err| TraktError::Upstream(format!("Trakt /sync/watchlist failed: {err}")))?;
        record_rate_limit(response.headers(), rate_limit).await;
        let parsed: TraktSyncResponse =
            decode_optional_json_response(response, "/sync/watchlist").await?;
        collect_not_found_ids(parsed.not_found.as_ref(), &mut not_found_ids);
    }

    if !rating_shows.is_empty() || !rating_movies.is_empty() {
        let body = build_media_batch(rating_shows, rating_movies);
        let url = format!("{base}/sync/ratings");
        let response = trakt_post(client, &url, client_id, token)
            .json(&body)
            .send()
            .await
            .map_err(|err| TraktError::Upstream(format!("Trakt /sync/ratings failed: {err}")))?;
        record_rate_limit(response.headers(), rate_limit).await;
        let parsed: TraktSyncResponse =
            decode_optional_json_response(response, "/sync/ratings").await?;
        collect_not_found_ids(parsed.not_found.as_ref(), &mut not_found_ids);
    }

    let mut saved = Vec::new();
    for (id_val, entry) in accepted {
        if not_found_ids.contains(&id_val) {
            failed_external_ids.push(id_val);
        } else {
            saved.push(entry);
        }
    }

    Ok((saved, failed_external_ids))
}

/// Remove entries from Trakt history and watchlist via `/sync/history/remove` and `/sync/watchlist/remove`.
pub async fn delete_entries(
    client: &reqwest::Client,
    config: &TraktConfig,
    access_token: &str,
    external_ids: &[ExternalId],
    rate_limit: &RwLock<Option<RateLimitSnapshot>>,
) -> Result<Vec<String>, TraktError> {
    let client_id = require_client_id(config)?;
    let token = require_access_token(access_token)?;

    let mut shows = Vec::new();
    let mut movies = Vec::new();
    let mut requested = Vec::new();

    for ext in external_ids {
        let domain = TraktDomain::from_proto(ext.domain)?;
        let Some(ids_obj) = external_id_to_trakt_ids(ext) else {
            return Err(TraktError::InvalidArgument(format!(
                "unsupported external_id `{}:{}` for Trakt delete",
                ext.provider, ext.value
            )));
        };
        let item = json!({ "ids": ids_obj });
        match domain {
            TraktDomain::Show => shows.push(item),
            TraktDomain::Movie => movies.push(item),
        }
        requested.push(ext.value.clone());
    }

    if shows.is_empty() && movies.is_empty() {
        return Ok(Vec::new());
    }

    let body = build_media_batch(shows, movies);
    let base = config.api_base.trim_end_matches('/');

    let hist_resp = trakt_post(
        client,
        &format!("{base}/sync/history/remove"),
        client_id,
        token,
    )
    .json(&body)
    .send()
    .await
    .map_err(|err| TraktError::Upstream(format!("Trakt /sync/history/remove failed: {err}")))?;
    record_rate_limit(hist_resp.headers(), rate_limit).await;
    let hist_parsed: TraktSyncResponse =
        decode_optional_json_response(hist_resp, "/sync/history/remove").await?;

    let wl_resp = trakt_post(
        client,
        &format!("{base}/sync/watchlist/remove"),
        client_id,
        token,
    )
    .json(&body)
    .send()
    .await
    .map_err(|err| TraktError::Upstream(format!("Trakt /sync/watchlist/remove failed: {err}")))?;
    record_rate_limit(wl_resp.headers(), rate_limit).await;
    let wl_parsed: TraktSyncResponse =
        decode_optional_json_response(wl_resp, "/sync/watchlist/remove").await?;

    let mut hist_nf = BTreeSet::new();
    collect_not_found_ids(hist_parsed.not_found.as_ref(), &mut hist_nf);
    let mut wl_nf = BTreeSet::new();
    collect_not_found_ids(wl_parsed.not_found.as_ref(), &mut wl_nf);

    // An item is considered not found only if absent from both history and watchlist.
    Ok(requested
        .into_iter()
        .filter(|val| !(hist_nf.contains(val) && wl_nf.contains(val)))
        .collect())
}

/// Build a Trakt OAuth 2.0 authorization URL.
pub fn build_oauth_authorize_url(
    config: &TraktConfig,
    redirect_uri: &str,
    state: &str,
) -> Result<String, TraktError> {
    let client_id = require_client_id(config)?;
    if redirect_uri.trim().is_empty() {
        return Err(TraktError::InvalidArgument(
            "redirect_uri must not be empty".into(),
        ));
    }

    let mut url = Url::parse(&config.oauth_authorize_url).map_err(|err| {
        TraktError::FailedPrecondition(format!("invalid oauth_authorize_url: {err}"))
    })?;
    {
        let mut pairs = url.query_pairs_mut();
        pairs.append_pair("response_type", "code");
        pairs.append_pair("client_id", client_id);
        pairs.append_pair("redirect_uri", redirect_uri);
        if !state.trim().is_empty() {
            pairs.append_pair("state", state);
        }
    }
    Ok(url.into())
}

/// Exchange a Trakt OAuth 2.0 authorization code for access and refresh tokens.
pub async fn exchange_oauth_code(
    client: &reqwest::Client,
    config: &TraktConfig,
    code: &str,
    redirect_uri: &str,
) -> Result<TraktOAuthTokenResponse, TraktError> {
    let client_id = require_client_id(config)?;
    let client_secret = config.client_secret.as_ref().ok_or_else(|| {
        TraktError::FailedPrecondition(
            "TRAKT_CLIENT_SECRET_FILE must be configured for OAuth token exchange".into(),
        )
    })?;
    if code.trim().is_empty() {
        return Err(TraktError::InvalidArgument("code must not be empty".into()));
    }
    if redirect_uri.trim().is_empty() {
        return Err(TraktError::InvalidArgument(
            "redirect_uri must not be empty".into(),
        ));
    }

    let token_url = config.effective_oauth_token_url();
    let response = client
        .post(&token_url)
        .header(reqwest::header::ACCEPT, "application/json")
        .json(&json!({
            "code": code,
            "client_id": client_id,
            "client_secret": client_secret.expose(),
            "redirect_uri": redirect_uri,
            "grant_type": "authorization_code",
        }))
        .send()
        .await
        .map_err(|err| TraktError::Upstream(format!("Trakt OAuth token exchange failed: {err}")))?;

    decode_oauth_token_response(response).await
}

/// Rotate an expired Trakt OAuth 2.0 access token using a refresh token.
pub async fn refresh_oauth_token(
    client: &reqwest::Client,
    config: &TraktConfig,
    refresh_token: &str,
) -> Result<TraktOAuthTokenResponse, TraktError> {
    let client_id = require_client_id(config)?;
    let client_secret = config.client_secret.as_ref().ok_or_else(|| {
        TraktError::FailedPrecondition(
            "TRAKT_CLIENT_SECRET_FILE must be configured for OAuth token refresh".into(),
        )
    })?;
    if refresh_token.trim().is_empty() {
        return Err(TraktError::InvalidArgument(
            "refresh_token must not be empty".into(),
        ));
    }

    let token_url = config.effective_oauth_token_url();
    let response = client
        .post(&token_url)
        .header(reqwest::header::ACCEPT, "application/json")
        .json(&json!({
            "refresh_token": refresh_token,
            "client_id": client_id,
            "client_secret": client_secret.expose(),
            "redirect_uri": config.oauth_redirect_uri,
            "grant_type": "refresh_token",
        }))
        .send()
        .await
        .map_err(|err| TraktError::Upstream(format!("Trakt OAuth token refresh failed: {err}")))?;

    decode_oauth_token_response(response).await
}

/// Best-effort lookup of the Trakt user's username via `GET /users/settings`.
pub async fn fetch_user_handle(
    client: &reqwest::Client,
    config: &TraktConfig,
    access_token: &str,
    rate_limit: &RwLock<Option<RateLimitSnapshot>>,
) -> Option<String> {
    let client_id = config
        .client_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let url = format!("{}/users/settings", config.api_base.trim_end_matches('/'));
    let response = trakt_get(client, &url, client_id, access_token)
        .send()
        .await
        .ok()?;
    record_rate_limit(response.headers(), rate_limit).await;
    if !response.status().is_success() {
        return None;
    }
    let settings: TraktUserSettingsResponse = response.json().await.ok()?;
    let user = settings.user?;
    user.username
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            user.ids
                .and_then(|ids| ids.slug)
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        })
}

/// Convert Trakt OAuth token expiration metadata into a UTC Protobuf `Timestamp`.
pub fn token_expires_at(token: &TraktOAuthTokenResponse) -> Option<Timestamp> {
    let delta = token.expires_in?;
    let base_secs = match token.created_at {
        Some(ts) if ts > 0 => u64::try_from(ts).ok()?,
        _ => SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
    };
    Some(Timestamp {
        seconds: i64::try_from(base_secs.saturating_add(delta)).unwrap_or(i64::MAX),
        nanos: 0,
        ..Default::default()
    })
}

/// Scale a Trakt 1..=10 user rating into Suyori's normalized 0..=100 score.
pub fn trakt_rating_to_normalized(rating: Option<u32>) -> Option<u32> {
    match rating {
        Some(r) if (1..=10).contains(&r) => Some(r * 10),
        _ => None,
    }
}

/// Scale Suyori's normalized 0..=100 score into Trakt's 1..=10 integer rating.
pub fn normalized_score_to_trakt_rating(score_normalized: u32) -> Option<u32> {
    if score_normalized == 0 {
        return None;
    }
    let clamped = score_normalized.min(100);
    let scaled = ((clamped as f32) / 10.0).round() as u32;
    Some(scaled.clamp(1, 10))
}

fn build_trakt_seasons_payload(
    watched_episodes: &[EpisodeRef],
    progress_count: u32,
    status: WatchStatus,
    watched_at: Option<&str>,
) -> Option<Vec<Value>> {
    let mut by_season: BTreeMap<u32, BTreeSet<u32>> = BTreeMap::new();
    for ep in watched_episodes {
        let season_num = ep.season_number.unwrap_or(1);
        by_season
            .entry(season_num)
            .or_default()
            .insert(ep.episode_number);
    }

    if by_season.is_empty() && status == WatchStatus::WATCH_STATUS_WATCHING && progress_count > 0 {
        let eps = by_season.entry(1).or_default();
        for num in 1..=progress_count {
            eps.insert(num);
        }
    }

    if by_season.is_empty() {
        return None;
    }

    let seasons = by_season
        .into_iter()
        .map(|(season_num, episodes)| {
            let ep_values: Vec<Value> = episodes
                .into_iter()
                .map(|ep_num| {
                    let mut m = Map::new();
                    m.insert("number".to_owned(), Value::from(ep_num));
                    if let Some(ts) = watched_at {
                        m.insert("watched_at".to_owned(), Value::from(ts));
                    }
                    Value::Object(m)
                })
                .collect();
            json!({
                "number": season_num,
                "episodes": ep_values,
            })
        })
        .collect();

    Some(seasons)
}

fn build_media_batch(shows: Vec<Value>, movies: Vec<Value>) -> Value {
    let mut map = Map::new();
    if !shows.is_empty() {
        map.insert("shows".to_owned(), Value::Array(shows));
    }
    if !movies.is_empty() {
        map.insert("movies".to_owned(), Value::Array(movies));
    }
    Value::Object(map)
}

fn primary_external_id(ids: &TraktIds) -> Option<(&'static str, String)> {
    let candidates = [
        (TRAKT_PROVIDER, ids.trakt.as_ref()),
        ("imdb", ids.imdb.as_ref()),
        ("tmdb", ids.tmdb.as_ref()),
        ("tvdb", ids.tvdb.as_ref()),
        ("slug", ids.slug.as_ref()),
    ];
    for (provider, maybe_id) in candidates {
        if let Some(id) = maybe_id.and_then(FlexibleId::as_id_string) {
            return Some((provider, id));
        }
    }
    None
}

fn external_id_to_trakt_ids(ext: &ExternalId) -> Option<Value> {
    let trimmed = ext.value.trim();
    if trimmed.is_empty() {
        return None;
    }

    let key = match ext.provider.trim().to_ascii_lowercase().as_str() {
        "trakt" | "trakt_id" => "trakt",
        "slug" | "trakt_slug" => "slug",
        "imdb" | "imdb_id" => "imdb",
        "tmdb" | "tmdb_id" | "themoviedb" => "tmdb",
        "tvdb" | "tvdb_id" | "thetvdb" => "tvdb",
        _ => return None,
    };

    let val = if matches!(key, "trakt" | "tmdb" | "tvdb") {
        if let Ok(num) = trimmed.parse::<i64>() {
            Value::from(num)
        } else {
            Value::from(trimmed.to_owned())
        }
    } else {
        Value::from(trimmed.to_owned())
    };

    let mut map = Map::new();
    map.insert(key.to_owned(), val);
    Some(Value::Object(map))
}

fn collect_not_found_ids(not_found: Option<&TraktNotFound>, out: &mut BTreeSet<String>) {
    let Some(nf) = not_found else {
        return;
    };
    for item in nf.shows.iter().chain(nf.movies.iter()) {
        for maybe_id in [
            item.ids.trakt.as_ref(),
            item.ids.slug.as_ref(),
            item.ids.imdb.as_ref(),
            item.ids.tmdb.as_ref(),
            item.ids.tvdb.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            if let Some(id) = maybe_id.as_id_string() {
                out.insert(id);
            }
        }
    }
}

fn trakt_get(
    client: &reqwest::Client,
    url: &str,
    client_id: &str,
    access_token: &str,
) -> reqwest::RequestBuilder {
    client
        .get(url)
        .header(reqwest::header::ACCEPT, "application/json")
        .header("trakt-api-version", TRAKT_API_VERSION)
        .header("trakt-api-key", client_id)
        .bearer_auth(access_token)
}

fn trakt_post(
    client: &reqwest::Client,
    url: &str,
    client_id: &str,
    access_token: &str,
) -> reqwest::RequestBuilder {
    client
        .post(url)
        .header(reqwest::header::ACCEPT, "application/json")
        .header("trakt-api-version", TRAKT_API_VERSION)
        .header("trakt-api-key", client_id)
        .bearer_auth(access_token)
}

fn require_client_id(config: &TraktConfig) -> Result<&str, TraktError> {
    config
        .client_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            TraktError::FailedPrecondition(
                "TRAKT_CLIENT_ID must be configured for Trakt API v2 requests".into(),
            )
        })
}

fn require_access_token(token: &str) -> Result<&str, TraktError> {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return Err(TraktError::Unauthenticated(
            "access_token is required for Trakt sync RPCs".into(),
        ));
    }
    Ok(trimmed)
}

async fn decode_oauth_token_response(
    response: reqwest::Response,
) -> Result<TraktOAuthTokenResponse, TraktError> {
    let status = response.status();
    if status.as_u16() == 400 || status.as_u16() == 401 {
        return Err(TraktError::Unauthenticated(format!(
            "Trakt OAuth token request rejected (HTTP {})",
            status.as_u16()
        )));
    }
    if status.as_u16() == 429 {
        return Err(TraktError::RateLimited(
            "Trakt OAuth token endpoint rate limited".into(),
        ));
    }
    if !status.is_success() {
        return Err(TraktError::Upstream(format!(
            "Trakt OAuth token endpoint returned HTTP {}",
            status.as_u16()
        )));
    }

    response
        .json::<TraktOAuthTokenResponse>()
        .await
        .map_err(|err| TraktError::Upstream(format!("invalid Trakt OAuth token JSON: {err}")))
}

async fn decode_json_response<T: for<'de> Deserialize<'de>>(
    response: reqwest::Response,
    endpoint: &str,
) -> Result<T, TraktError> {
    check_http_status(response.status(), endpoint)?;
    response
        .json::<T>()
        .await
        .map_err(|err| TraktError::Upstream(format!("invalid JSON from Trakt {endpoint}: {err}")))
}

async fn decode_optional_json_response<T: for<'de> Deserialize<'de> + Default>(
    response: reqwest::Response,
    endpoint: &str,
) -> Result<T, TraktError> {
    check_http_status(response.status(), endpoint)?;
    let bytes = response.bytes().await.map_err(|err| {
        TraktError::Upstream(format!("failed to read Trakt {endpoint} body: {err}"))
    })?;
    if bytes.is_empty() {
        return Ok(T::default());
    }
    serde_json::from_slice(&bytes)
        .map_err(|err| TraktError::Upstream(format!("invalid JSON from Trakt {endpoint}: {err}")))
}

fn check_http_status(status: reqwest::StatusCode, endpoint: &str) -> Result<(), TraktError> {
    if status.is_success() {
        return Ok(());
    }
    match status.as_u16() {
        401 | 403 => Err(TraktError::Unauthenticated(format!(
            "Trakt {endpoint} rejected credentials (HTTP {})",
            status.as_u16()
        ))),
        429 => Err(TraktError::RateLimited(format!(
            "Trakt {endpoint} rate limited (HTTP 429)"
        ))),
        code => Err(TraktError::Upstream(format!(
            "Trakt {endpoint} returned HTTP {code}"
        ))),
    }
}

fn parse_iso_timestamp(raw: &str) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(raw.trim(), &Rfc3339).ok()
}

fn timestamp_to_rfc3339(ts: &Timestamp) -> Option<String> {
    OffsetDateTime::from_unix_timestamp(ts.seconds)
        .ok()?
        .format(&Rfc3339)
        .ok()
}

fn latest_iso_timestamp<'a>(
    candidates: impl Iterator<Item = &'a str>,
) -> Option<(OffsetDateTime, String)> {
    let mut best: Option<(OffsetDateTime, String)> = None;
    for raw in candidates {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(dt) = parse_iso_timestamp(trimmed) {
            let replace = match &best {
                Some((best_dt, _)) => dt > *best_dt,
                None => true,
            };
            if replace {
                best = Some((dt, trimmed.to_owned()));
            }
        }
    }
    best
}

async fn record_rate_limit(
    headers: &reqwest::header::HeaderMap,
    rate_limit: &RwLock<Option<RateLimitSnapshot>>,
) {
    if let Some(snapshot) = parse_rate_limit_headers(headers) {
        *rate_limit.write().await = Some(snapshot);
    }
}

fn parse_rate_limit_headers(headers: &reqwest::header::HeaderMap) -> Option<RateLimitSnapshot> {
    // Trakt's canonical JSON header: X-Ratelimit: {"name":...,"limit":1000,"remaining":999,"until":"..."}
    if let Some(raw) = headers.get("x-ratelimit").and_then(|v| v.to_str().ok())
        && let Ok(parsed) = serde_json::from_str::<TraktRateLimitHeader>(raw)
    {
        let reset_at = parsed
            .until
            .as_deref()
            .and_then(parse_iso_timestamp)
            .map(|dt| Timestamp {
                seconds: dt.unix_timestamp(),
                nanos: 0,
                ..Default::default()
            });
        let bucket_name = parsed
            .name
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_RATE_LIMIT_BUCKET.to_owned());
        return Some(RateLimitSnapshot {
            bucket_name,
            limit: parsed.limit,
            remaining: parsed.remaining,
            reset_at,
        });
    }

    let limit = headers
        .get("x-ratelimit-limit")?
        .to_str()
        .ok()?
        .trim()
        .parse::<u32>()
        .ok()?;
    let remaining = headers
        .get("x-ratelimit-remaining")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(0);
    let reset_at = headers
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .map(|delta| {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            Timestamp {
                seconds: i64::try_from(now.saturating_add(delta)).unwrap_or(i64::MAX),
                nanos: 0,
                ..Default::default()
            }
        });

    Some(RateLimitSnapshot {
        bucket_name: DEFAULT_RATE_LIMIT_BUCKET.to_owned(),
        limit,
        remaining,
        reset_at,
    })
}
