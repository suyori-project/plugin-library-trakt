use super::model::Record;
use super::{
    TraktDomain,
    api::{Account, Result, decode, malformed},
};
use reqwest::header::HeaderMap;
use std::collections::HashSet;
use suyori_contracts::connectrpc::ConnectError;

fn number(headers: &HeaderMap, key: &str) -> Result<Option<usize>> {
    headers
        .get(key)
        .map(|v| {
            v.to_str()
                .ok()
                .and_then(|s| s.parse().ok())
                .ok_or_else(malformed)
        })
        .transpose()
}

impl Account<'_> {
    pub(super) async fn pages(&self, collection: &str, domain: TraktDomain) -> Result<Vec<Record>> {
        let path = format!("/sync/{collection}/{}", domain.plural());
        let mut result = Vec::new();
        let mut known = HashSet::new();
        let mut pages = None;
        let mut items = None;
        for page in 1..=10000usize {
            let mut request = self.get(&path)?.query(&[("page", page), ("limit", 250)]);
            if collection == "watched" && domain == TraktDomain::Show {
                request = request.query(&[("extended", "progress")]);
            }
            let response = self.api.send(request, false).await?;
            let headers = response.headers();
            let count = number(headers, "x-pagination-page-count")?;
            let total = number(headers, "x-pagination-item-count")?;
            let limit = number(headers, "x-pagination-limit")?;
            if number(headers, "x-pagination-page")?.is_some_and(|actual| actual != page)
                || (page > 1 && (count != pages || total != items))
                || limit == Some(0)
            {
                return Err(malformed());
            }
            pages = count;
            items = total;
            let mut batch: Vec<Record> = decode(response).await?;
            let empty = batch.is_empty();
            if limit.is_some_and(|n| batch.len() > n)
                || (pages == Some(0) && !empty)
                || (empty && (page > 1 && pages.is_some() || pages.is_some_and(|end| end > 1)))
            {
                return Err(malformed());
            }
            for record in &batch {
                if !known.insert(record.key(domain)?) {
                    return Err(malformed());
                }
            }
            result.append(&mut batch);
            // Trakt can clamp the requested page size. Without page counts,
            // continue until an empty page or an exact advertised total.
            if empty
                || pages.is_some_and(|n| page >= n)
                || (pages.is_none() && items == Some(result.len()))
            {
                if items.is_some_and(|expected| expected != result.len()) {
                    return Err(malformed());
                }
                return Ok(result);
            }
            if items.is_some_and(|expected| expected <= result.len()) {
                return Err(malformed());
            }
        }
        Err(ConnectError::resource_exhausted(
            "Trakt collection exceeds pagination bounds",
        ))
    }
}
