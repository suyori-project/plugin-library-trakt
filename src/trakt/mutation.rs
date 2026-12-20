use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

use super::{
    TraktDomain,
    api::{Account, Result, WriteClock, malformed},
    model::Episodes,
};

pub(super) const HISTORY: &str = "/sync/history";
pub(super) const LIST: &str = "/sync/watchlist";
pub(super) const RATE: &str = "/sync/ratings";
pub(super) const CLEAR: &str = "/sync/ratings/remove";
pub(super) const LIMIT: usize = 100;
pub(super) type Key = (TraktDomain, u64);

pub(super) struct Change {
    key: Key,
    units: usize,
    data: Value,
}

impl Change {
    pub(super) fn item(key: Key) -> Self {
        Self {
            key,
            units: 1,
            data: json!({"ids":{"trakt":key.1}}),
        }
    }

    pub(super) fn rating(key: Key, score: u32) -> Self {
        let mut item = Self::item(key);
        item.data["rating"] = Value::from(score);
        item
    }

    pub(super) fn movie(key: Key, watched: Option<&str>) -> Self {
        let mut item = Self::item(key);
        set_time(&mut item.data, watched);
        item
    }

    pub(super) fn episodes(key: Key, missing: Episodes, watched: Option<&str>) -> Vec<Self> {
        let mut changes = Vec::new();
        for chunk in missing.into_iter().collect::<Vec<_>>().chunks(LIMIT) {
            let mut by_season = BTreeMap::<u32, Vec<Value>>::new();
            for &(season, episode) in chunk {
                let mut value = json!({"number":episode});
                set_time(&mut value, watched);
                by_season.entry(season).or_default().push(value);
            }
            let mut item = Self::item(key);
            item.units = chunk.len();
            item.data["seasons"] = Value::Array(
                by_season
                    .into_iter()
                    .map(|(season, episodes)| json!({"number":season,"episodes":episodes}))
                    .collect(),
            );
            changes.push(item);
        }
        changes
    }
}

fn set_time(item: &mut Value, stamp: Option<&str>) {
    if let Some(value) = stamp {
        item["watched_at"] = Value::from(value);
    }
}

impl Account<'_> {
    pub(super) async fn apply(
        &self,
        clock: &mut WriteClock,
        path: &str,
        changes: &[Change],
        failures: &mut BTreeSet<Key>,
    ) -> Result<()> {
        let mut rest = changes;
        while !rest.is_empty() {
            let mut count = 0;
            let len = rest
                .iter()
                .take_while(|item| {
                    count += item.units;
                    count <= LIMIT
                })
                .count();
            let (batch, tail) = rest.split_at(len);
            rest = tail;
            let pending = batch
                .iter()
                .filter(|item| !failures.contains(&item.key))
                .collect::<Vec<_>>();
            if pending.is_empty() {
                continue;
            }
            let mut body = json!({});
            for domain in [TraktDomain::Movie, TraktDomain::Show] {
                let data = pending
                    .iter()
                    .filter(|item| item.key.0 == domain)
                    .map(|item| item.data.clone())
                    .collect::<Vec<_>>();
                if !data.is_empty() {
                    body[domain.plural()] = Value::Array(data);
                }
            }
            let report = self.post(path, &body, clock).await?;
            inspect(path, &pending, &report, failures)?;
        }
        Ok(())
    }
}

fn inspect(
    path: &str,
    pending: &[&Change],
    report: &Value,
    failures: &mut BTreeSet<Key>,
) -> Result<()> {
    let missing = report["not_found"].as_object().ok_or_else(malformed)?;
    let removing = path.ends_with("/remove");
    let summary = if removing { "deleted" } else { "added" };
    if !report[summary].is_object() {
        return Err(malformed());
    }
    for (kind, entries) in missing {
        for item in entries.as_array().ok_or_else(malformed)? {
            let Some(domain) = (match kind.as_str() {
                "shows" => Some(TraktDomain::Show),
                "movies" => Some(TraktDomain::Movie),
                _ => None,
            }) else {
                // An episode-level rejection without its parent cannot be
                // safely attributed to one of several shows in this batch.
                failures.extend(pending.iter().map(|p| p.key));
                return Ok(());
            };
            let id = item["ids"]["trakt"].as_u64().ok_or_else(malformed)?;
            let key = (domain, id);
            if !pending.iter().any(|item| item.key == key) {
                return Err(malformed());
            }
            failures.insert(key);
        }
    }
    for domain in [TraktDomain::Movie, TraktDomain::Show] {
        let used = pending
            .iter()
            .filter(|item| item.key.0 == domain && !failures.contains(&item.key))
            .map(|item| item.units)
            .sum::<usize>();
        if used == 0 {
            continue;
        }
        let field = if domain == TraktDomain::Show && path.starts_with(HISTORY) {
            "episodes"
        } else {
            domain.plural()
        };
        let applied = report[summary][field].as_u64().ok_or_else(malformed)?;
        // Removing an already absent record is idempotent. Additions must
        // account for every requested item, even on a 2xx response.
        if !removing {
            let extra = match path {
                HISTORY => "updated",
                LIST => "existing",
                _ => "",
            };
            let already = report[extra][field].as_u64().unwrap_or_default();
            if applied.checked_add(already) != Some(used as u64) {
                return Err(malformed());
            }
        }
    }
    Ok(())
}
