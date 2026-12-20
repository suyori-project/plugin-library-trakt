//! ConnectRPC `PluginLifecycle` and `LibraryPluginService` implementation for Trakt v2.

use std::sync::Arc;

use suyori_contracts::CONTRACT_VERSION;
use suyori_contracts::buffa::{EnumValue, MessageField};
use suyori_contracts::buffa_types::google::protobuf::Struct;
use suyori_contracts::connectrpc::{
    ConnectError, Encodable, RequestContext, Response, ServiceRequest, ServiceResult,
};
use suyori_contracts::suyori::common::v1::{MediaDomain, PageResponse, WatchStatus};
use suyori_contracts::suyori::plugin::v1::{
    DeleteRemoteEntriesRequest, DeleteRemoteEntriesResponse, ExchangeTrackerOAuthRequest,
    ExchangeTrackerOAuthResponse, GetActivityWatermarkRequest, GetActivityWatermarkResponse,
    GetLibraryCapabilitiesRequest, GetLibraryCapabilitiesResponse, LibraryCapabilities,
    LibraryPluginService, ListRemoteDeltaRequest, ListRemoteDeltaResponse,
    ListRemoteEntriesRequest, ListRemoteEntriesResponse, PluginCategory, PluginManifest,
    RateLimitBucket, RefreshTrackerOAuthRequest, RefreshTrackerOAuthResponse,
    StartTrackerOAuthRequest, StartTrackerOAuthResponse, UpsertRemoteEntriesRequest,
    UpsertRemoteEntriesResponse,
};
use suyori_plugin_sdk::handler::now_timestamp;
use suyori_plugin_sdk::{ConfigValidation, HealthReport, ManifestBuilder, PluginLifecycle};
use tokio::sync::RwLock;

use crate::config::TraktConfig;
use crate::trakt::{
    RateLimitSnapshot, TraktDomain,
    api::{Api, Writers},
};
mod library;

/// Plugin manifest identifier registered with Suyori Core.
pub const PLUGIN_ID: &str = "library_trakt";
/// Human-readable display name.
pub const PLUGIN_NAME: &str = "Trakt Library Sync";
/// SPDX license identifier matching the repository `LICENSE`.
pub const PLUGIN_LICENSE_SPDX: &str = "AGPL-3.0-or-later";

/// Suyori Library plugin synchronizing Show and Movie libraries with Trakt API v2.
#[derive(Clone)]
pub struct TraktLibraryPlugin {
    inner: Arc<TraktLibraryInner>,
}

struct TraktLibraryInner {
    manifest: PluginManifest,
    config: TraktConfig,
    http: Result<reqwest::Client, String>,
    rate_limit: RwLock<Option<RateLimitSnapshot>>,
    writers: Writers,
}

impl TraktLibraryPlugin {
    /// Construct a new [`TraktLibraryPlugin`] from declarative configuration.
    pub fn new(config: TraktConfig) -> Self {
        let manifest = build_manifest(&config);
        let http = reqwest::Client::builder()
            .timeout(config.request_timeout)
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(format!(
                "suyori-plugin-library-trakt/{}",
                env!("CARGO_PKG_VERSION")
            ))
            .build()
            .map_err(|err| format!("failed to construct HTTP client: {err}"));

        Self {
            inner: Arc::new(TraktLibraryInner {
                manifest,
                config,
                http,
                rate_limit: RwLock::new(None),
                writers: Writers::default(),
            }),
        }
    }

    fn api(&self) -> Result<Api<'_>, ConnectError> {
        self.inner
            .config
            .validate_urls()
            .map_err(|_| ConnectError::failed_precondition("Invalid Trakt endpoints"))?;
        Ok(Api {
            client: self
                .inner
                .http
                .as_ref()
                .map_err(|_| ConnectError::internal("HTTP client failed to initialize"))?,
            config: &self.inner.config,
            rate: &self.inner.rate_limit,
            writers: &self.inner.writers,
        })
    }
}

impl PluginLifecycle for TraktLibraryPlugin {
    fn manifest(&self) -> &PluginManifest {
        &self.inner.manifest
    }
    async fn health_check(&self) -> HealthReport {
        let Ok(api) = self.api() else {
            return HealthReport::unhealthy("Invalid Trakt configuration");
        };
        match api.probe().await {
            Ok(()) => HealthReport::healthy("Trakt API v2 reachable"),
            Err(err) if err.code == suyori_contracts::connectrpc::ErrorCode::ResourceExhausted => {
                HealthReport::degraded("Trakt rate limit reached")
            }
            Err(_) => HealthReport::unhealthy("Trakt API v2 unavailable or credentials missing"),
        }
    }
    async fn validate_config(&self, _config: Option<&Struct>) -> ConfigValidation {
        let mut validation = ConfigValidation::ok();
        if let Err(err) = self.inner.config.validate_urls() {
            validation = validation.with_error(err.to_string());
        }
        if self
            .inner
            .config
            .client_id
            .as_deref()
            .is_none_or(|id| id.trim().is_empty())
        {
            validation = validation.with_error("TRAKT_CLIENT_ID is required");
        }
        validation
    }
    async fn rate_limits(&self) -> Vec<RateLimitBucket> {
        let guard = self.inner.rate_limit.read().await;
        match guard.as_ref() {
            Some(snapshot) => vec![snapshot.to_proto()],
            None => Vec::new(),
        }
    }
}

fn build_manifest(config: &TraktConfig) -> PluginManifest {
    let mut builder = ManifestBuilder::new(
        PLUGIN_ID,
        PLUGIN_NAME,
        env!("CARGO_PKG_VERSION"),
        PLUGIN_LICENSE_SPDX,
    )
    .category(PluginCategory::PLUGIN_CATEGORY_LIBRARY)
    .domain(MediaDomain::MEDIA_DOMAIN_SHOW)
    .domain(MediaDomain::MEDIA_DOMAIN_MOVIE)
    .supports_batching(true);

    for host in config.egress_hosts() {
        builder = builder.egress_host(host);
    }

    builder.build().unwrap_or_else(|_| PluginManifest {
        id: PLUGIN_ID.to_owned(),
        name: PLUGIN_NAME.to_owned(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        contract_version: CONTRACT_VERSION.to_owned(),
        license_spdx: PLUGIN_LICENSE_SPDX.to_owned(),
        categories: vec![EnumValue::from(PluginCategory::PLUGIN_CATEGORY_LIBRARY)],
        supported_domains: vec![
            EnumValue::from(MediaDomain::MEDIA_DOMAIN_SHOW),
            EnumValue::from(MediaDomain::MEDIA_DOMAIN_MOVIE),
        ],
        supports_batching: true,
        ..Default::default()
    })
}
