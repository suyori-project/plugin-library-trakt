use reqwest::{
    RequestBuilder, Response,
    header::{HeaderMap, RETRY_AFTER},
};
use serde::de::DeserializeOwned;
use serde_json::Value;
use suyori_contracts::connectrpc::ConnectError;
use tokio::sync::RwLock;

pub(crate) use super::rate::{WriteClock, Writers};
use super::{RateLimitSnapshot, TRAKT_API_VERSION};
use crate::config::TraktConfig;
pub(super) type Result<T> = std::result::Result<T, ConnectError>;

pub(crate) struct Api<'a> {
    pub(crate) config: &'a TraktConfig,
    pub(crate) client: &'a reqwest::Client,
    pub(crate) rate: &'a RwLock<Option<RateLimitSnapshot>>,
    pub(crate) writers: &'a Writers,
}

pub(crate) struct Account<'a> {
    pub(super) api: &'a Api<'a>,
    pub(super) bearer: &'a str,
}

pub(super) fn malformed() -> ConnectError {
    ConnectError::unavailable("Trakt returned an incomplete or unexpected response")
}

pub(super) async fn decode<T: DeserializeOwned>(res: Response) -> Result<T> {
    res.json().await.map_err(|_| malformed())
}

impl Api<'_> {
    pub(crate) fn client_id(&self) -> Result<&str> {
        self.config
            .client_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ConnectError::failed_precondition("TRAKT_CLIENT_ID is required"))
    }

    pub(crate) fn account<'a>(&'a self, bearer: &'a str) -> Result<Account<'a>> {
        if bearer.trim().is_empty() || bearer.chars().any(char::is_whitespace) {
            return Err(ConnectError::unauthenticated(
                "A Trakt access token is required",
            ));
        }
        self.client_id()?;
        Ok(Account { api: self, bearer })
    }

    fn request(&self, method: reqwest::Method, path: &str) -> Result<RequestBuilder> {
        Ok(self
            .client
            .request(
                method,
                format!("{}{path}", self.config.api_base.trim_end_matches('/')),
            )
            .header("trakt-api-version", TRAKT_API_VERSION)
            .header("trakt-api-key", self.client_id()?)
            .header("content-type", "application/json")
            .header("accept", "application/json"))
    }

    pub(super) async fn send(&self, request: RequestBuilder, grant: bool) -> Result<Response> {
        let res = request
            .send()
            .await
            .map_err(|_| ConnectError::unavailable("Could not reach Trakt"))?;
        let status = res.status().as_u16();
        if let Some(rate) = RateLimitSnapshot::parse(
            res.headers(),
            status == 429 || (status == 503 && res.headers().contains_key(RETRY_AFTER)),
        ) {
            *self.rate.write().await = Some(rate);
        }
        if matches!(status, 200 | 201) {
            return Ok(res);
        }
        let error = match status {
            400 if grant => ConnectError::unauthenticated("Trakt rejected the OAuth grant"),
            400 | 422 => ConnectError::invalid_argument("Trakt rejected the request"),
            401 => ConnectError::unauthenticated("Trakt rejected the credentials"),
            403 => ConnectError::permission_denied("Trakt denied access"),
            404 => ConnectError::not_found("Trakt could not find the requested resource"),
            409 | 420 => ConnectError::failed_precondition("Trakt rejected the requested change"),
            429 => ConnectError::resource_exhausted("Trakt rate limit reached"),
            _ => ConnectError::unavailable(format!("Trakt responded with HTTP {status}")),
        };
        if matches!(status, 429 | 503)
            && let Some(header) = res.headers().get(RETRY_AFTER)
            && let Ok(raw) = header.to_str()
            && (raw.parse::<u32>().is_ok() || httpdate::parse_http_date(raw).is_ok())
        {
            let mut headers = HeaderMap::new();
            headers.insert(RETRY_AFTER, header.clone());
            return Err(error.with_headers(headers));
        }
        Err(error)
    }

    pub(crate) async fn probe(&self) -> Result<()> {
        let response = self
            .send(self.request(reqwest::Method::GET, "/genres/shows")?, false)
            .await?;
        let genres: Vec<Value> = decode(response).await?;
        if genres
            .iter()
            .any(|g| g["slug"].as_str().is_some_and(|s| !s.is_empty()))
        {
            Ok(())
        } else {
            Err(malformed())
        }
    }
}

impl Account<'_> {
    pub(super) fn get(&self, path: &str) -> Result<RequestBuilder> {
        Ok(self
            .api
            .request(reqwest::Method::GET, path)?
            .bearer_auth(self.bearer))
    }

    pub(super) async fn json<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        decode(self.api.send(self.get(path)?, false).await?).await
    }

    pub(super) async fn post(
        &self,
        path: &str,
        body: &Value,
        clock: &mut WriteClock,
    ) -> Result<Value> {
        let request = self
            .api
            .request(reqwest::Method::POST, path)?
            .bearer_auth(self.bearer)
            .json(body);
        clock.wait().await;
        decode(self.api.send(request, false).await?).await
    }
}
