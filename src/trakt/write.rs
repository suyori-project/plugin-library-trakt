use super::{
    TraktDomain,
    api::{Account, Result, malformed},
    model::{Episodes, History},
    mutation::{CLEAR, Change, HISTORY, Key, LIST, RATE},
    normalized_score_to_trakt_rating,
    read::changed,
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use suyori_contracts::{
    buffa::EnumValue,
    connectrpc::ConnectError,
    suyori::{
        common::v1::{EpisodeKind, ExternalId, WatchStatus},
        plugin::v1::RemoteLibraryEntry,
    },
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use WatchStatus::{
    WATCH_STATUS_COMPLETED as COMPLETE, WATCH_STATUS_PLAN_TO_WATCH as PLAN,
    WATCH_STATUS_UNSPECIFIED as UNSET, WATCH_STATUS_WATCHING as WATCHING,
};

#[derive(Default)]
struct Mutations {
    history: Vec<Change>,
    watchlist: Vec<Change>,
    rate: Vec<Change>,
    clear: Vec<Change>,
}

fn explicit_episodes(entry: &RemoteLibraryEntry) -> Option<Episodes> {
    let mut episodes = Episodes::new();
    for episode in &entry.watched_episodes {
        let season = episode.season_number?;
        match episode.kind {
            EnumValue::Known(EpisodeKind::EPISODE_KIND_UNSPECIFIED) => {}
            EnumValue::Known(EpisodeKind::EPISODE_KIND_REGULAR) if season > 0 => {}
            EnumValue::Known(EpisodeKind::EPISODE_KIND_SPECIAL) if season == 0 => {}
            _ => return None,
        }
        let number = episode.episode_number?;
        if number == 0 {
            return None;
        }
        episodes.insert((season, number));
    }
    if episodes.is_empty() || entry.progress_count as usize > episodes.len() {
        return None;
    }
    Some(episodes)
}

fn supported(entry: &RemoteLibraryEntry, domain: TraktDomain) -> bool {
    if entry.rewatch_count != 0
        || entry.is_private
        || !entry.notes.is_empty()
        || entry.clear_notes
        || !entry.custom_lists.is_empty()
        || entry.clear_custom_lists
        || entry
            .score_normalized
            .is_some_and(|v| v > 100 || (entry.clear_score && v > 0))
    {
        return false;
    }
    match entry.status {
        EnumValue::Known(PLAN | UNSET) => {
            entry.watched_episodes.is_empty()
                && entry.progress_count == 0
                && (entry.status == PLAN || entry.score_normalized.is_some() || entry.clear_score)
        }
        EnumValue::Known(COMPLETE) if domain == TraktDomain::Movie => {
            entry.watched_episodes.is_empty() && entry.progress_count <= 1
        }
        EnumValue::Known(WATCHING | COMPLETE) if domain == TraktDomain::Show => {
            explicit_episodes(entry).is_some()
        }
        _ => false,
    }
}

impl Mutations {
    fn plan(
        &mut self,
        key: Key,
        entry: &RemoteLibraryEntry,
        history: Option<&History>,
    ) -> Result<bool> {
        let existing = history.and_then(|items| items.get(&key.1));
        if entry.status == PLAN {
            // A watchlist addition does not remove plays. Never silently
            // erase an account's history to force a status downgrade.
            if existing.is_some() {
                return Ok(false);
            }
            self.watchlist.push(Change::item(key));
        } else if entry.status != UNSET {
            let watched = entry.completed_at.as_option().map(|t| {
                OffsetDateTime::from_unix_timestamp(t.seconds)
                    .ok()?
                    .format(&Rfc3339)
                    .ok()
            });
            if matches!(watched, Some(None)) {
                return Ok(false);
            }
            let watched = watched.flatten();
            match key.0 {
                TraktDomain::Movie if existing.is_none() => {
                    self.history.push(Change::movie(key, watched.as_deref()))
                }
                TraktDomain::Show => {
                    let Some(mut episodes) = explicit_episodes(entry) else {
                        return Ok(false);
                    };
                    if let Some(previous) = existing {
                        episodes.retain(|id| !previous.episodes.contains(id));
                    }
                    self.history
                        .extend(Change::episodes(key, episodes, watched.as_deref()));
                }
                _ => {}
            }
        }
        if entry.clear_score || entry.score_normalized == Some(0) {
            self.clear.push(Change::item(key));
        } else if let Some(rating) = entry
            .score_normalized
            .and_then(normalized_score_to_trakt_rating)
        {
            self.rate.push(Change::rating(key, rating));
        }
        Ok(true)
    }
}

impl Account<'_> {
    async fn key(&self, external: &ExternalId) -> Result<Option<Key>> {
        let domain = TraktDomain::from_proto(external.domain)?;
        let id = external.value.trim();
        if id.is_empty()
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Ok(None);
        }
        let provider = external.provider.to_ascii_lowercase();
        let kind = match provider.as_str() {
            "trakt" | "trakt_id" => {
                return Ok(id
                    .parse::<u64>()
                    .ok()
                    .filter(|id| *id > 0)
                    .map(|id| (domain, id)));
            }
            "slug" | "trakt_slug" => {
                let item: Value = self.json(&format!("/{}/{id}", domain.plural())).await?;
                return Ok(Some((
                    domain,
                    item["ids"]["trakt"]
                        .as_u64()
                        .filter(|v| *v > 0)
                        .ok_or_else(malformed)?,
                )));
            }
            "imdb" | "imdb_id" => "imdb",
            "tmdb" | "tmdb_id" | "themoviedb" => "tmdb",
            "tvdb" | "tvdb_id" | "thetvdb" => "tvdb",
            _ => return Ok(None),
        };
        // Resolve aliases before the play diff. Comparing raw TMDB/Trakt
        // numbers can turn a replay of the same request into another play.
        let media = match domain {
            TraktDomain::Movie => "movie",
            TraktDomain::Show => "show",
        };
        let matches: Vec<Value> = self
            .json(&format!("/search/{kind}/{id}?type={media}&limit=2"))
            .await?;
        if matches.len() != 1 {
            return Ok(None);
        }
        let item = &matches[0];
        if item["type"] != media {
            return Err(malformed());
        }
        Ok(Some((
            domain,
            item[media]["ids"]["trakt"]
                .as_u64()
                .filter(|v| *v > 0)
                .ok_or_else(malformed)?,
        )))
    }

    pub(crate) async fn upsert(
        &self,
        entries: Vec<RemoteLibraryEntry>,
    ) -> Result<(Vec<RemoteLibraryEntry>, Vec<String>)> {
        let mut failures = Vec::new();
        let mut requested = Vec::new();
        let mut seen = BTreeSet::new();
        let mut required = BTreeSet::new();
        for entry in entries {
            let external = entry
                .external_id
                .as_option()
                .ok_or_else(|| ConnectError::invalid_argument("Missing external ID"))?;
            if TraktDomain::from_proto(external.domain).is_ok_and(|d| supported(&entry, d))
                && let Some(key) = self.key(external).await?
            {
                if !seen.insert(key) {
                    return Err(ConnectError::invalid_argument(
                        "Duplicate Trakt item in request",
                    ));
                }
                if entry.status != UNSET {
                    required.insert(key.0);
                }
                requested.push((key, entry));
            } else {
                failures.push(external.value.clone());
            }
        }
        let mut clock = self.api.writers.acquire(self.bearer).await;
        let mut histories = BTreeMap::new();
        if !required.is_empty() {
            let domains = required
                .iter()
                .map(|d| d.to_proto().into())
                .collect::<Vec<_>>();
            let before = self.watermark(&domains).await?;
            for domain in required {
                histories.insert(domain, self.history(domain).await?);
            }
            if before != self.watermark(&domains).await? {
                return Err(changed());
            }
        }
        let mut changes = Mutations::default();
        let mut rejected = BTreeSet::new();
        for (key, entry) in &requested {
            if !changes.plan(*key, entry, histories.get(&key.0))? {
                rejected.insert(*key);
            }
        }
        for (path, batch) in [
            (HISTORY, changes.history),
            (LIST, changes.watchlist),
            (RATE, changes.rate),
            (CLEAR, changes.clear),
        ] {
            self.apply(&mut clock, path, &batch, &mut rejected).await?;
        }
        let mut saved = Vec::new();
        for (key, mut item) in requested {
            if rejected.contains(&key) {
                failures.push(item.external_id.value.clone());
            } else {
                item.remote_entry_id = key.1.to_string();
                item.clear_score |= item.score_normalized == Some(0);
                item.score_normalized = item
                    .score_normalized
                    .and_then(normalized_score_to_trakt_rating)
                    .map(|v| v * 10);
                saved.push(item);
            }
        }
        Ok((saved, failures))
    }

    pub(crate) async fn delete(&self, ids: &[ExternalId]) -> Result<Vec<String>> {
        let mut requested = Vec::new();
        let mut batch = Vec::new();
        let mut seen = BTreeSet::new();
        for external in ids {
            let key = self
                .key(external)
                .await?
                .ok_or_else(|| ConnectError::invalid_argument("Unsupported Trakt ID"))?;
            if !seen.insert(key) {
                return Err(ConnectError::invalid_argument(
                    "Duplicate Trakt item in request",
                ));
            }
            requested.push((key, external.value.clone()));
            batch.push(Change::item(key));
        }
        let mut clock = self.api.writers.acquire(self.bearer).await;
        let mut failures = BTreeSet::new();
        for path in [CLEAR, "/sync/watchlist/remove", "/sync/history/remove"] {
            self.apply(&mut clock, path, &batch, &mut failures).await?;
        }
        Ok(requested
            .into_iter()
            .filter_map(|(key, id)| (!failures.contains(&key)).then_some(id))
            .collect())
    }
}
