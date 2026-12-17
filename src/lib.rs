//! Official Suyori Trakt v2 library synchronization plugin.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod config;
pub mod service;
pub mod trakt;

use std::sync::Arc;

use suyori_contracts::connectrpc::Router;
use suyori_contracts::suyori::plugin::v1::LibraryPluginServiceExt;
use suyori_plugin_sdk::PluginServer;

pub use config::{TraktConfig, TraktConfigError};
pub use service::{PLUGIN_ID, PLUGIN_LICENSE_SPDX, PLUGIN_NAME, TraktLibraryPlugin};

/// Assemble a ConnectRPC [`Router`] exposing `PluginService` and `LibraryPluginService`.
///
/// Suitable for mounting in-process inside `plugin-runner` or testing in memory.
pub fn build_router(config: TraktConfig) -> Router {
    let plugin = TraktLibraryPlugin::new(config);
    PluginServer::with_lifecycle(plugin.clone())
        .register(|router| Arc::new(plugin).register(router))
        .into_router()
}
