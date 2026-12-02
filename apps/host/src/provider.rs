//! Runtime backend assembly.
//!
//! A [`Router`] dispatches each extension to the backend its manifest declares.

use crate::config::{Backend, Settings};
use originlang_ext_host::{Host, HostConfig, Router};
use originlang_ext_runtime::RuntimeProvider;
use originlang_ext_runtime_dylib::DylibProvider;
use originlang_ext_runtime_quickjs::QuickJsProvider;
use std::sync::Arc;

/// Opens the host for the given settings.
pub fn open(settings: &Settings) -> Result<Host, String> {
    let config = HostConfig::new(originlang_ext_host::Paths::new(&settings.home))
        .with_startup_load(settings.startup)
        .with_require_signature(settings.require_signature);
    Host::new(config, provider(settings.backend)?).map_err(|error| error.to_string())
}

/// Builds the backend provider.
pub fn provider(backend: Backend) -> Result<Arc<dyn RuntimeProvider>, String> {
    match backend {
        Backend::Auto => Ok(Arc::new(
            Router::new()
                .with(Arc::new(QuickJsProvider::new()))
                .with(Arc::new(DylibProvider::new())),
        )),
        Backend::Quickjs => Ok(Arc::new(QuickJsProvider::new())),
        Backend::Dylib => Ok(Arc::new(DylibProvider::new())),
    }
}
