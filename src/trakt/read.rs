use super::{
    TraktDomain,
    api::{Account, Result, malformed},
    model::{History, base, date, update},
    trakt_rating_to_normalized,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::digest::{Context, SHA256};
use serde_json::Value;
use std::collections::BTreeMap;
use suyori_contracts::{
    buffa::EnumValue,
    connectrpc::ConnectError,
    suyori::{common::v1::MediaDomain, plugin::v1::RemoteLibraryEntry},
};

pub(crate) struct Snapshot {
    pub(crate) entries: Vec<RemoteLibraryEntry>,
    pub(crate) watermark: String,
    pub(crate) next_page: String,
    pub(crate) size: u64,
}

fn fields(domain: TraktDomain) -> &'static [&'static str] {
    match domain {
        TraktDomain::Show => &["shows", "episodes"],
        TraktDomain::Movie => &["movies"],
    }
}

impl Account<'_> {
    pub(crate) async fn watermark(&self, domains: &[EnumValue<MediaDomain>]) -> Result<String> {
        let domains = domains
            .iter()
            .copied()
            .map(TraktDomain::from_proto)
            .collect::<Result<Vec<_>>>()?;
        let activity: Value = self.json("/sync/last_activities").await?;
        let mut best = None;
        for section in domains.into_iter().flat_map(fields) {
            for field in ["watched_at", "watchlisted_at", "rated_at", "dropped_at"] {
                let value = &activity[section][field];
                if value.is_null() {
                    continue;
                }
                let raw = value.as_str().ok_or_else(malformed)?;
                let stamp = date(raw)?;
                if best.is_none_or(|(old, _)| stamp > old) {
                    best = Some((stamp, raw));
                }
            }
        }
        if let Some((_, raw)) = best {
            return Ok(raw.to_owned());
        }
        let all = activity["all"].as_str().ok_or_else(malformed)?;
        date(all)?;
        Ok(all.to_owned())
    }

    pub(super) async fn history(&self, domain: TraktDomain) -> Result<History> {
        let mut history = History::new();
        for record in self.pages("watched", domain).await? {
            history.insert(record.key(domain)?, record.watched(domain)?);
        }
        Ok(history)
    }

    pub(crate) async fn snapshot(
        &self,
        domain: TraktDomain,
        token: &str,
        limit: u32,
    ) -> Result<Snapshot> {
        let domain_set = [domain.to_proto().into()];
        let watermark = self.watermark(&domain_set).await?;
        let mut entries: BTreeMap<_, _> = self
            .history(domain)
            .await?
            .into_iter()
            .map(|(id, w)| (id, w.entry))
            .collect();
        for listed in self.pages("watchlist", domain).await? {
            entries
                .entry(listed.key(domain)?)
                .or_insert(listed.listed(domain)?);
        }
        for record in self.pages("ratings", domain).await? {
            let id = record.key(domain)?;
            let entry = entries.entry(id).or_insert_with(|| base(domain, id));
            let score = trakt_rating_to_normalized(record.rating).ok_or_else(malformed)?;
            entry.score_normalized = Some(score);
            update(entry, record.rated_at.as_deref().ok_or_else(malformed)?)?;
        }
        if self.watermark(&domain_set).await? != watermark {
            return Err(changed());
        }

        // Only a complete, stable ratings collection can confirm that a
        // watched or watchlisted title no longer has a rating.
        for entry in entries.values_mut() {
            entry.clear_score = entry.score_normalized.is_none();
        }

        // A remote collection can change between RPCs and the service can
        // restart. Bind the offset to the caller and complete, sorted snapshot.
        let mut hash = Context::new(&SHA256);
        hash.update(self.bearer.as_bytes());
        hash.update(domain.plural().as_bytes());
        hash.update(watermark.as_bytes());
        for entry in entries.values() {
            hash.update(&serde_json::to_vec(entry).map_err(|_| malformed())?);
        }
        let tag = URL_SAFE_NO_PAD.encode(hash.finish().as_ref());
        let start = if token.is_empty() {
            0
        } else {
            let (prefix, offset) = token.split_once('.').ok_or_else(invalid_token)?;
            if prefix != tag {
                return Err(changed());
            }
            offset
                .parse::<usize>()
                .ok()
                .filter(|x| *x > 0 && *x < entries.len())
                .ok_or_else(invalid_token)?
        };
        let len = entries.len();
        let limit = if limit == 0 { 250 } else { limit.min(250) } as usize;
        let next = start + limit;
        Ok(Snapshot {
            entries: entries.into_values().skip(start).take(limit).collect(),
            size: len as u64,
            watermark,
            next_page: if next < len {
                format!("{tag}.{next}")
            } else {
                String::new()
            },
        })
    }
}

fn invalid_token() -> ConnectError {
    ConnectError::invalid_argument("Invalid Trakt page token")
}

pub(super) fn changed() -> ConnectError {
    ConnectError::aborted("Trakt library changed. Restart the snapshot")
}
