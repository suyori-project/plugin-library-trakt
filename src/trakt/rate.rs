use reqwest::header::{HeaderMap, RETRY_AFTER};
use ring::digest::{SHA256, digest};
use serde::Deserialize;
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, UNIX_EPOCH},
};
use suyori_contracts::{
    buffa::MessageField, buffa_types::google::protobuf::Timestamp,
    suyori::plugin::v1::RateLimitBucket,
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::{
    sync::{Mutex, OwnedMutexGuard},
    time::{Instant, sleep_until},
};

/// Default API v2 rate bucket name.
pub const DEFAULT_RATE_LIMIT_BUCKET: &str = "trakt_api_v2";

/// Most recent Trakt quota and server-provided retry information.
#[derive(Debug, Clone)]
pub struct RateLimitSnapshot {
    /// Response bucket or the plugin's API bucket.
    pub bucket_name: String,
    /// Requests allowed per window.
    pub limit: u32,
    /// Remaining requests.
    pub remaining: u32,
    /// Next reset, when supplied.
    pub reset_at: Option<Timestamp>,
}

#[derive(Deserialize)]
struct Bucket {
    name: Option<String>,
    limit: u32,
    remaining: u32,
    until: Option<String>,
}

impl RateLimitSnapshot {
    /// Convert to a contract bucket.
    pub fn to_proto(&self) -> RateLimitBucket {
        RateLimitBucket {
            bucket_name: self.bucket_name.clone(),
            limit: self.limit,
            remaining: self.remaining,
            reset_at: self
                .reset_at
                .clone()
                .map(MessageField::some)
                .unwrap_or_default(),
            ..Default::default()
        }
    }

    pub(super) fn parse(headers: &HeaderMap, throttled: bool) -> Option<Self> {
        let bucket = headers
            .get("x-ratelimit")
            .and_then(|h| serde_json::from_slice::<Bucket>(h.as_bytes()).ok());
        let value = |name| headers.get(name)?.to_str().ok()?.parse::<u32>().ok();
        let limit = bucket
            .as_ref()
            .map(|b| b.limit)
            .or_else(|| value("x-ratelimit-limit"));
        if limit.is_none() && !throttled {
            return None;
        }
        let until = bucket
            .as_ref()
            .and_then(|b| b.until.as_deref())
            .and_then(|s| OffsetDateTime::parse(s, &Rfc3339).ok())
            .map(|dt| dt.unix_timestamp());
        let reset = headers
            .get(RETRY_AFTER)
            .and_then(|h| h.to_str().ok())
            .and_then(|s| {
                if let Ok(delta) = s.parse::<u32>() {
                    return Some(OffsetDateTime::now_utc().unix_timestamp() + i64::from(delta));
                }
                i64::try_from(
                    httpdate::parse_http_date(s)
                        .ok()?
                        .duration_since(UNIX_EPOCH)
                        .ok()?
                        .as_secs(),
                )
                .ok()
            })
            .or(until);
        Some(Self {
            limit: limit.unwrap_or_default(),
            remaining: if throttled {
                0
            } else {
                bucket
                    .as_ref()
                    .map(|b| b.remaining)
                    .or_else(|| value("x-ratelimit-remaining"))
                    .unwrap_or_default()
            },
            bucket_name: bucket
                .and_then(|b| b.name)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| DEFAULT_RATE_LIMIT_BUCKET.to_owned()),
            reset_at: reset.map(|seconds| Timestamp {
                seconds,
                ..Default::default()
            }),
        })
    }
}

// Serialize the read-before-append sequence per bearer, including retries from
// concurrent RPCs. Avoid retaining credentials or a lock per past account.
#[derive(Default)]
pub(crate) struct Writers(Mutex<HashMap<Vec<u8>, Arc<Mutex<WriteClock>>>>);

impl Writers {
    pub(crate) async fn acquire(&self, bearer: &str) -> OwnedMutexGuard<WriteClock> {
        let lock = {
            let mut clocks = self.0.lock().await;
            clocks.retain(|_, clock| {
                Arc::strong_count(clock) > 1
                    || clock
                        .try_lock()
                        .is_ok_and(|c| c.next.is_some_and(|t| t > Instant::now()))
            });
            clocks
                .entry(digest(&SHA256, bearer.as_bytes()).as_ref().to_vec())
                .or_default()
                .clone()
        };
        lock.lock_owned().await
    }
}

#[derive(Default)]
pub(crate) struct WriteClock {
    next: Option<Instant>,
}

impl WriteClock {
    pub(super) async fn wait(&mut self) {
        if let Some(next) = self.next {
            sleep_until(next).await;
        }
        self.next = Some(Instant::now() + Duration::from_secs(1));
    }
}
