//! Configuration loading for `suyori-plugin-library-trakt`.

use std::env;
use std::time::Duration;

use suyori_plugin_sdk::{SecretString, read_secret_file};
use thiserror::Error;
use url::Url;

/// Default Trakt API v2 base URL.
pub const DEFAULT_API_BASE: &str = "https://api.trakt.tv";
/// Default Trakt OAuth 2.0 authorization URL.
pub const DEFAULT_OAUTH_AUTHORIZE_URL: &str = "https://auth.trakt.tv/oauth/authorize";
/// No callback is pinned by default. Core supplies the registered URI on every grant.
pub const DEFAULT_OAUTH_REDIRECT_URI: &str = "";
/// Default outbound HTTP timeout in milliseconds.
pub const DEFAULT_TIMEOUT_MS: u64 = 10_000;

/// Environment variable overriding the Trakt API v2 base URL.
pub const ENV_TRAKT_API_BASE: &str = "TRAKT_API_BASE";
/// Environment variable overriding the Trakt OAuth authorization URL.
pub const ENV_TRAKT_OAUTH_AUTHORIZE_URL: &str = "TRAKT_OAUTH_AUTHORIZE_URL";
/// Environment variable overriding the Trakt OAuth token URL.
pub const ENV_TRAKT_OAUTH_TOKEN_URL: &str = "TRAKT_OAUTH_TOKEN_URL";
/// Environment variable configuring the Trakt client ID (`trakt-api-key`).
pub const ENV_TRAKT_CLIENT_ID: &str = "TRAKT_CLIENT_ID";
/// Environment variable specifying the `file://` path to the Trakt OAuth client secret.
pub const ENV_TRAKT_CLIENT_SECRET_FILE: &str = "TRAKT_CLIENT_SECRET_FILE";
/// Environment variable configuring an optional exact match for the registered OAuth URI.
pub const ENV_TRAKT_OAUTH_REDIRECT_URI: &str = "TRAKT_OAUTH_REDIRECT_URI";
/// Environment variable configuring outbound HTTP timeout in milliseconds.
pub const ENV_TRAKT_TIMEOUT_MS: &str = "TRAKT_TIMEOUT_MS";

/// Errors raised while loading or validating [`TraktConfig`].
#[derive(Debug, Error)]
pub enum TraktConfigError {
    /// Configured URL is invalid or uses an unsupported scheme.
    #[error("invalid URL for `{field}`: {reason}")]
    InvalidUrl {
        /// Configuration field name.
        field: &'static str,
        /// Safe diagnostic description.
        reason: String,
    },

    /// Failed to read a secret file via `suyori_plugin_sdk::read_secret_file`.
    #[error("secret load failure for `{field}`: {source}")]
    SecretRead {
        /// Configuration field name.
        field: &'static str,
        /// Underlying SDK error (redacted).
        #[source]
        source: suyori_plugin_sdk::SdkError,
    },

    /// Integer environment variable could not be parsed.
    #[error("invalid integer for `{field}`: {reason}")]
    InvalidInteger {
        /// Configuration field name.
        field: &'static str,
        /// Parse failure reason.
        reason: String,
    },
}

/// Runtime configuration for `suyori-plugin-library-trakt`.
#[derive(Debug, Clone)]
pub struct TraktConfig {
    /// Trakt API v2 base URL (without trailing slash).
    pub api_base: String,
    /// Trakt OAuth 2.0 authorization URL.
    pub oauth_authorize_url: String,
    /// Optional explicit Trakt OAuth 2.0 token URL (defaults to `{api_base}/oauth/token`).
    pub oauth_token_url: Option<String>,
    /// Optional Trakt application client ID (used for `trakt-api-key` and OAuth).
    pub client_id: Option<String>,
    /// Legacy configuration only. PKCE does not send this value.
    pub client_secret: Option<SecretString>,
    /// Optional exact callback pin. An empty value disables the pin.
    pub oauth_redirect_uri: String,
    /// Outbound HTTP timeout.
    pub request_timeout: Duration,
}

impl Default for TraktConfig {
    fn default() -> Self {
        Self {
            api_base: DEFAULT_API_BASE.to_owned(),
            oauth_authorize_url: DEFAULT_OAUTH_AUTHORIZE_URL.to_owned(),
            oauth_token_url: None,
            client_id: None,
            client_secret: None,
            oauth_redirect_uri: DEFAULT_OAUTH_REDIRECT_URI.to_owned(),
            request_timeout: Duration::from_millis(DEFAULT_TIMEOUT_MS),
        }
    }
}

impl TraktConfig {
    /// Construct a configuration pointing at a custom Trakt API base URL.
    pub fn with_api_base(mut self, url: impl Into<String>) -> Self {
        self.api_base = url.into().trim_end_matches('/').to_owned();
        self
    }

    /// Override the OAuth authorization URL.
    pub fn with_oauth_authorize_url(mut self, url: impl Into<String>) -> Self {
        self.oauth_authorize_url = url.into();
        self
    }

    /// Override the OAuth token exchange URL.
    pub fn with_oauth_token_url(mut self, url: impl Into<String>) -> Self {
        self.oauth_token_url = Some(url.into());
        self
    }

    /// Set the Trakt client ID (`trakt-api-key`).
    pub fn with_client_id(mut self, client_id: impl Into<String>) -> Self {
        self.client_id = Some(client_id.into());
        self
    }

    /// Load the Trakt OAuth client secret from a `file://` URI.
    pub fn with_client_secret_file(mut self, uri_or_path: &str) -> Result<Self, TraktConfigError> {
        if !uri_or_path.starts_with("file:///") {
            return Err(TraktConfigError::InvalidUrl {
                field: ENV_TRAKT_CLIENT_SECRET_FILE,
                reason: "expected an absolute file URI".into(),
            });
        }
        let secret =
            read_secret_file(uri_or_path).map_err(|source| TraktConfigError::SecretRead {
                field: ENV_TRAKT_CLIENT_SECRET_FILE,
                source,
            })?;
        self.client_secret = Some(secret);
        Ok(self)
    }

    /// Require this exact HTTPS callback on all OAuth grants.
    pub fn with_oauth_redirect_uri(mut self, redirect_uri: impl Into<String>) -> Self {
        self.oauth_redirect_uri = redirect_uri.into();
        self
    }

    /// Set the outbound HTTP request timeout.
    pub fn with_request_timeout(mut self, timeout: Duration) -> Self {
        self.request_timeout = timeout;
        self
    }

    /// Resolve the effective OAuth token URL (`{api_base}/oauth/token` unless explicitly overridden).
    pub fn effective_oauth_token_url(&self) -> String {
        match &self.oauth_token_url {
            Some(url) => url.clone(),
            None => format!("{}/oauth/token", self.api_base.trim_end_matches('/')),
        }
    }

    /// Load configuration from environment variables and `file://` secret paths.
    pub fn from_env() -> Result<Self, TraktConfigError> {
        let mut cfg = Self::default();

        if let Some(url) = non_empty_env(ENV_TRAKT_API_BASE) {
            cfg.api_base = url.trim_end_matches('/').to_owned();
        }
        if let Some(url) = non_empty_env(ENV_TRAKT_OAUTH_AUTHORIZE_URL) {
            cfg.oauth_authorize_url = url;
        }
        if let Some(url) = non_empty_env(ENV_TRAKT_OAUTH_TOKEN_URL) {
            cfg.oauth_token_url = Some(url);
        }
        if let Some(client_id) = non_empty_env(ENV_TRAKT_CLIENT_ID) {
            cfg.client_id = Some(client_id);
        }
        if let Some(secret_path) = non_empty_env(ENV_TRAKT_CLIENT_SECRET_FILE) {
            cfg = cfg.with_client_secret_file(&secret_path)?;
        }
        if let Some(redirect_uri) = non_empty_env(ENV_TRAKT_OAUTH_REDIRECT_URI) {
            cfg.oauth_redirect_uri = redirect_uri;
        }
        if let Some(raw_timeout) = non_empty_env(ENV_TRAKT_TIMEOUT_MS) {
            let ms: u64 = raw_timeout
                .parse()
                .map_err(|err| TraktConfigError::InvalidInteger {
                    field: ENV_TRAKT_TIMEOUT_MS,
                    reason: format!("{err}"),
                })?;
            if ms == 0 {
                return Err(TraktConfigError::InvalidInteger {
                    field: ENV_TRAKT_TIMEOUT_MS,
                    reason: "must be greater than zero".into(),
                });
            }
            cfg.request_timeout = Duration::from_millis(ms);
        }

        cfg.validate_urls()?;
        Ok(cfg)
    }

    /// Validate all configured endpoint URLs.
    pub fn validate_urls(&self) -> Result<(), TraktConfigError> {
        validate_http_url(ENV_TRAKT_API_BASE, &self.api_base)?;
        validate_http_url(ENV_TRAKT_OAUTH_AUTHORIZE_URL, &self.oauth_authorize_url)?;
        let token_url = self.effective_oauth_token_url();
        validate_http_url(ENV_TRAKT_OAUTH_TOKEN_URL, &token_url)?;
        if !self.oauth_redirect_uri.is_empty() && !valid_callback(&self.oauth_redirect_uri) {
            return Err(TraktConfigError::InvalidUrl {
                field: ENV_TRAKT_OAUTH_REDIRECT_URI,
                reason: "expected a registered HTTPS callback".into(),
            });
        }
        Ok(())
    }

    /// Extract unique egress host hints for the plugin manifest.
    pub fn egress_hosts(&self) -> Vec<String> {
        let token_url = self.effective_oauth_token_url();
        let mut hosts = Vec::new();
        for raw in [
            self.api_base.as_str(),
            self.oauth_authorize_url.as_str(),
            token_url.as_str(),
        ] {
            if let Ok(parsed) = Url::parse(raw)
                && let Some(host) = parsed.host_str()
                && !hosts.iter().any(|existing| existing == host)
            {
                hosts.push(host.to_owned());
            }
        }
        hosts
    }
}

fn validate_http_url(field: &'static str, raw: &str) -> Result<Url, TraktConfigError> {
    let parsed = Url::parse(raw).map_err(|err| TraktConfigError::InvalidUrl {
        field,
        reason: err.to_string(),
    })?;
    match parsed.scheme() {
        "http" | "https" => {}
        other => {
            return Err(TraktConfigError::InvalidUrl {
                field,
                reason: format!("unsupported scheme `{other}`"),
            });
        }
    }
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.fragment().is_some()
        || parsed.query().is_some()
    {
        return Err(TraktConfigError::InvalidUrl {
            field,
            reason: "endpoint must not include user credentials, query, or fragment".into(),
        });
    }
    if parsed.host_str().is_none() {
        return Err(TraktConfigError::InvalidUrl {
            field,
            reason: "URL must include a host".into(),
        });
    }
    Ok(parsed)
}

fn non_empty_env(key: &str) -> Option<String> {
    env::var(key)
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

pub(crate) fn valid_callback(raw: &str) -> bool {
    let Ok(url) = Url::parse(raw) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.trim_end_matches('.');
    url.scheme() == "https"
        && !raw.chars().any(char::is_whitespace)
        && !raw.contains('\\')
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
        && host != "localhost"
        && !host.ends_with(".localhost")
        && !matches!(url.host(), Some(url::Host::Ipv4(ip)) if ip.is_loopback() || ip.is_unspecified())
        && !matches!(url.host(), Some(url::Host::Ipv6(ip)) if ip.is_loopback() || ip.is_unspecified() || ip.to_ipv4_mapped().is_some_and(|i| i.is_loopback()))
}
