use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use suyori_contracts::{
    buffa::MessageField,
    buffa_types::google::protobuf::Timestamp,
    suyori::{
        common::v1::{EpisodeKind, EpisodeRef, ExternalId, WatchStatus},
        plugin::v1::RemoteLibraryEntry,
    },
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use super::{
    TRAKT_PROVIDER, TraktDomain,
    api::{Result, malformed},
};
use crate::service::PLUGIN_ID;

pub(super) type Episodes = BTreeSet<(u32, u32)>;
pub(super) type History = BTreeMap<u64, Watched>;

#[derive(Deserialize)]
pub(super) struct Record {
    #[serde(rename = "type")]
    kind: Option<String>,
    show: Option<Media>,
    movie: Option<Media>,
    id: Option<u64>,
    listed_at: Option<String>,
    pub(super) rated_at: Option<String>,
    pub(super) rating: Option<u32>,
    last_updated_at: Option<String>,
    last_watched_at: Option<String>,
    plays: Option<u64>,
    seasons: Option<Vec<Season>>,
}

#[derive(Deserialize)]
struct Media {
    ids: Ids,
    aired_episodes: Option<u32>,
}

#[derive(Deserialize)]
struct Ids {
    trakt: u64,
}

#[derive(Deserialize)]
struct Season {
    number: u32,
    episodes: Vec<Episode>,
}

#[derive(Deserialize)]
struct Episode {
    number: u32,
    plays: u64,
    last_watched_at: Option<String>,
}

pub(super) struct Watched {
    pub(super) episodes: Episodes,
    pub(super) entry: RemoteLibraryEntry,
}

pub(super) fn date(raw: &str) -> Result<OffsetDateTime> {
    OffsetDateTime::parse(raw, &Rfc3339).map_err(|_| malformed())
}

fn timestamp(value: OffsetDateTime) -> Timestamp {
    Timestamp {
        seconds: value.unix_timestamp(),
        nanos: value.nanosecond() as i32,
        ..Default::default()
    }
}

pub(super) fn update(entry: &mut RemoteLibraryEntry, raw: &str) -> Result<()> {
    let latest = timestamp(date(raw)?);
    if entry
        .updated_at
        .as_option()
        .is_none_or(|old| (old.seconds, old.nanos) < (latest.seconds, latest.nanos))
    {
        entry.updated_at = MessageField::some(latest);
    }
    Ok(())
}

pub(super) fn base(domain: TraktDomain, id: u64) -> RemoteLibraryEntry {
    RemoteLibraryEntry {
        external_id: MessageField::some(ExternalId {
            provider: TRAKT_PROVIDER.into(),
            domain: domain.to_proto().into(),
            value: id.to_string(),
            confidence: 1.,
            source_plugin_id: PLUGIN_ID.into(),
            ..Default::default()
        }),
        remote_entry_id: id.to_string(),
        ..Default::default()
    }
}

impl Record {
    pub(super) fn key(&self, domain: TraktDomain) -> Result<u64> {
        let (item, expected) = match (domain, &self.movie, &self.show) {
            (TraktDomain::Movie, Some(m), None) => (m, "movie"),
            (TraktDomain::Show, None, Some(s)) => (s, "show"),
            _ => return Err(malformed()),
        };
        if self.kind.as_deref().is_some_and(|k| k != expected) || item.ids.trakt == 0 {
            return Err(malformed());
        }
        Ok(item.ids.trakt)
    }

    pub(super) fn listed(&self, domain: TraktDomain) -> Result<RemoteLibraryEntry> {
        let mut entry = base(domain, self.key(domain)?);
        if let Some(id) = self.id {
            entry.remote_entry_id = id.to_string();
        }
        entry.status = WatchStatus::WATCH_STATUS_PLAN_TO_WATCH.into();
        update(&mut entry, self.listed_at.as_deref().ok_or_else(malformed)?)?;
        Ok(entry)
    }

    pub(super) fn watched(self, domain: TraktDomain) -> Result<Watched> {
        let mut entry = base(domain, self.key(domain)?);
        let watched = self.last_watched_at.as_deref().ok_or_else(malformed)?;
        update(&mut entry, watched)?;
        if let Some(raw) = self.last_updated_at.as_deref() {
            update(&mut entry, raw)?;
        }
        if self.plays.is_none_or(|count| count == 0) {
            return Err(malformed());
        }
        let mut episodes = Episodes::new();
        let completed = match domain {
            TraktDomain::Movie => {
                entry.progress_count = 1;
                true
            }
            TraktDomain::Show => {
                // Missing progress would turn a repeated push into a fresh play.
                for season in self.seasons.ok_or_else(malformed)? {
                    for ep in season.episodes {
                        if ep.number == 0
                            || ep.plays == 0
                            || !episodes.insert((season.number, ep.number))
                        {
                            return Err(malformed());
                        }
                        if let Some(raw) = &ep.last_watched_at {
                            update(&mut entry, raw)?;
                        }
                    }
                }
                if episodes.is_empty() {
                    return Err(malformed());
                }
                for &(season, episode) in &episodes {
                    let kind = if season == 0 {
                        EpisodeKind::EPISODE_KIND_SPECIAL
                    } else {
                        entry.progress_count += 1;
                        EpisodeKind::EPISODE_KIND_REGULAR
                    };
                    entry.watched_episodes.push(EpisodeRef {
                        kind: kind.into(),
                        season_number: Some(season),
                        episode_number: Some(episode),
                        ..Default::default()
                    });
                }
                self.show
                    .and_then(|s| s.aired_episodes)
                    .is_some_and(|total| total > 0 && entry.progress_count >= total)
            }
        };
        entry.status = if completed {
            entry.completed_at = MessageField::some(timestamp(date(watched)?));
            WatchStatus::WATCH_STATUS_COMPLETED
        } else {
            WatchStatus::WATCH_STATUS_WATCHING
        }
        .into();
        Ok(Watched { entry, episodes })
    }
}
