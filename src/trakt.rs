//! Trakt API v2 protocol helpers for shows and movies.

use suyori_contracts::{
    buffa::EnumValue, connectrpc::ConnectError, suyori::common::v1::MediaDomain,
};

pub(crate) mod api;
mod model;
mod mutation;
pub(crate) mod oauth;
mod pages;
mod rate;
pub(crate) mod read;
pub(crate) mod write;

pub use rate::{DEFAULT_RATE_LIMIT_BUCKET, RateLimitSnapshot};

/// Canonical provider namespace identifier used in `ExternalId.provider`.
pub const TRAKT_PROVIDER: &str = "trakt";
/// Trakt API protocol version header value.
pub const TRAKT_API_VERSION: &str = "2";

/// Supported Trakt media domains (`SHOW` and `MOVIE` only; `ANIME` is rejected).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum TraktDomain {
    /// Non-anime TV shows (`/sync/watched/shows`, `/sync/watchlist/shows`).
    Show,
    /// Non-anime movies (`/sync/watched/movies`, `/sync/watchlist/movies`).
    Movie,
}

impl TraktDomain {
    /// Convert a Suyori [`MediaDomain`] into a [`TraktDomain`].
    pub fn from_proto(domain: EnumValue<MediaDomain>) -> Result<Self, ConnectError> {
        match domain {
            EnumValue::Known(MediaDomain::MEDIA_DOMAIN_SHOW) => Ok(Self::Show),
            EnumValue::Known(MediaDomain::MEDIA_DOMAIN_MOVIE) => Ok(Self::Movie),
            _ => Err(ConnectError::invalid_argument(
                "library_trakt only supports MEDIA_DOMAIN_SHOW and MEDIA_DOMAIN_MOVIE",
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

impl TraktDomain {
    fn plural(self) -> &'static str {
        match self {
            Self::Show => "shows",
            Self::Movie => "movies",
        }
    }
}

/// Scale a Trakt 1–10 rating to the contract's 0–100 scale.
pub fn trakt_rating_to_normalized(rating: Option<u32>) -> Option<u32> {
    rating
        .filter(|value| (1..=10).contains(value))
        .map(|value| value * 10)
}

/// Round to a Trakt whole number, reserving zero for a clear.
pub fn normalized_score_to_trakt_rating(score: u32) -> Option<u32> {
    (1..=100)
        .contains(&score)
        .then(|| ((score + 5) / 10).max(1))
}
