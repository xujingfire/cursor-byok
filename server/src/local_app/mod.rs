//! Exposes the local desktop application integration.
mod account;
#[cfg(unix)]
mod agent_host;
mod ca;
mod proxy;
mod settings;

use std::{convert::Infallible, net::SocketAddr, sync::Arc, time::Duration};

use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::{
    store::{Store, TabMode, TabSettings},
    Error, Result,
};

use self::{ca::CaManager, proxy::ProxyRuntime};

pub(crate) fn proxy_host_allowed(host: &str) -> bool {
    proxy::is_cursor_host(host)
}

pub(crate) fn request_uses_local_cursor_token(headers: &axum::http::HeaderMap) -> bool {
    headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .is_some_and(account::is_local_cursor_authorization)
}

#[cfg(test)]
pub(crate) fn local_cursor_authorization() -> String {
    format!("Bearer {}", account::local_token().unwrap())
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CaState {
    Missing,
    Untrusted,
    Ready,
    Invalid,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IntegrationState {
    Disabled,
    Enabled,
    Degraded,
}

#[derive(Clone, Debug, Serialize)]
pub struct CursorHarnessStatus {
    pub platform: &'static str,
    pub ca: CaState,
    pub configured_models: usize,
    pub enabled_models: usize,
    pub integration: IntegrationState,
    pub settings_applied: bool,
    pub proxy_url: Option<String>,
    pub ca_install_command: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize)]
pub struct SetEnabled {
    pub enabled: bool,
}

#[derive(Clone)]
pub struct CursorHarness {
    inner: Arc<Inner>,
}

struct Inner {
    store: Store,
    ca: CaManager,
    ca_initialization: Mutex<()>,
    backend_addr: RwLock<Option<SocketAddr>>,
    tab_mode: Arc<RwLock<TabMode>>,
    proxy: Mutex<ProxyRuntime>,
}

impl CursorHarness {
    pub fn new(store: Store) -> Result<Self> {
        Ok(Self {
            inner: Arc::new(Inner {
                store,
                ca: CaManager::managed()?,
                ca_initialization: Mutex::new(()),
                backend_addr: RwLock::new(None),
                tab_mode: Arc::new(RwLock::new(TabMode::default())),
                proxy: Mutex::new(ProxyRuntime::default()),
            }),
        })
    }

    pub fn set_backend_addr(&self, addr: SocketAddr) {
        *self.inner.backend_addr.write() = Some(addr);
    }

    pub async fn proxy_port(&self) -> Option<u16> {
        self.inner.proxy.lock().await.port()
    }

    pub async fn cleanup_stale_settings(&self) -> Result<()> {
        settings::clear_stale_managed_settings()
    }

    pub async fn restore_if_enabled(&self) -> Result<()> {
        if !self.inner.store.cursor_takeover_enabled().await? {
            return Ok(());
        }
        if self.inner.backend_addr.read().is_none() {
            return Ok(());
        }
        self.enable().await
    }

    pub(crate) async fn maintain(&self) -> Infallible {
        if let Err(error) = self.restore_if_enabled().await {
            tracing::warn!(%error, "failed to restore Cursor harness on startup");
        }
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            let mut proxy = self.inner.proxy.lock().await;
            if let Some(url) = proxy.url() {
                if let Err(error) = proxy.check_transport(&url).await {
                    tracing::warn!(%error, "failed to check Grok Build transport");
                }
            }
        }
    }

    pub async fn status(&self) -> Result<CursorHarnessStatus> {
        let models = self.inner.store.models().await?;
        let configured_models = models.len();
        let enabled_models = configured_models;
        let ca = self.inner.ca.state()?;
        let takeover_enabled = self.inner.store.cursor_takeover_enabled().await?;
        if takeover_enabled
            && matches!(ca, CaState::Ready)
            && self.inner.backend_addr.read().is_some()
            && !self.inner.proxy.lock().await.running()
        {
            self.enable().await?;
        }
        let proxy = self.inner.proxy.lock().await;
        let proxy_url = proxy.url();
        let proxy_running = proxy.running();
        let settings_applied = proxy_url
            .as_deref()
            .map(settings::refresh_settings)
            .transpose()?
            .unwrap_or(false);
        let integration = match (proxy_running, settings_applied && proxy.transport_ready()) {
            (false, false) => IntegrationState::Disabled,
            (true, true) => IntegrationState::Enabled,
            _ => IntegrationState::Degraded,
        };
        Ok(CursorHarnessStatus {
            platform: std::env::consts::OS,
            ca,
            configured_models,
            enabled_models,
            integration,
            settings_applied,
            proxy_url,
            ca_install_command: self.inner.ca.install_command(),
        })
    }

    pub async fn initialize_ca(&self) -> Result<CursorHarnessStatus> {
        let _initialization = self.inner.ca_initialization.lock().await;
        let manager = self.inner.ca.clone();
        tokio::task::spawn_blocking(move || manager.initialize_local())
            .await
            .map_err(|error| Error::Store(format!("CA initialization task failed: {error}")))??;
        self.status().await
    }

    pub async fn set_enabled(&self, enabled: bool) -> Result<CursorHarnessStatus> {
        if enabled {
            self.inner.store.set_cursor_takeover_enabled(true).await?;
            self.enable().await?;
        } else {
            self.inner.store.set_cursor_takeover_enabled(false).await?;
            self.disable().await?;
        }
        self.status().await
    }

    pub async fn set_tab_settings(&self, settings: TabSettings) -> Result<TabSettings> {
        let saved = self.inner.store.set_tab_settings(settings).await?;
        *self.inner.tab_mode.write() = saved.mode;
        Ok(saved)
    }

    async fn enable(&self) -> Result<()> {
        if !matches!(self.inner.ca.state()?, CaState::Ready) {
            return Err(Error::Config(
                "initialize and trust the CA before enabling Cursor".into(),
            ));
        }
        let mut proxy = self.inner.proxy.lock().await;
        let backend_addr = self
            .inner
            .backend_addr
            .read()
            .ok_or_else(|| Error::Config("desktop management server is not ready".into()))?;
        if !self.inner.store.cursor_takeover_enabled().await? {
            return Ok(());
        }
        if let Some(url) = proxy.url() {
            return settings::write_proxy_settings(&url).map(|_| ());
        }
        let ca = self.inner.ca.load()?;
        let requested_port = self.inner.store.port_settings().await?.proxy_port;
        *self.inner.tab_mode.write() = self.inner.store.tab_settings().await?.mode;
        let (url, actual_port) = proxy
            .start(
                backend_addr,
                ca,
                requested_port,
                self.inner.tab_mode.clone(),
            )
            .await?;
        if let Err(error) = self.inner.store.set_proxy_port(actual_port).await {
            proxy.stop().await;
            return Err(error);
        }
        match apply_cursor_configuration(&url).await {
            Ok(original) => proxy.original_transport = original,
            Err(error) => {
                proxy.stop().await;
                return Err(error);
            }
        }
        Ok(())
    }

    pub(crate) async fn shutdown(&self) -> Result<()> {
        // Draining status requests must not re-enable the proxy after cleanup.
        *self.inner.backend_addr.write() = None;
        self.disable().await
    }

    pub async fn disable(&self) -> Result<()> {
        let mut proxy = self.inner.proxy.lock().await;
        let cleanup = proxy.clear_settings();
        proxy.stop().await;
        cleanup
    }
}

async fn apply_cursor_configuration(proxy_url: &str) -> Result<settings::TransportPreferences> {
    account::inject_if_missing().await?;
    settings::write_proxy_settings(proxy_url)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    #[tokio::test]
    async fn restore_if_enabled_skips_when_takeover_disabled() {
        let directory = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", directory.path().join("harness.db").display());
        let store = Store::connect(&url).await.unwrap();
        store.set_cursor_takeover_enabled(false).await.unwrap();
        let harness = CursorHarness::new(store).unwrap();
        harness.set_backend_addr("127.0.0.1:51526".parse().unwrap());
        harness.restore_if_enabled().await.unwrap();
        assert!(harness.proxy_port().await.is_none());
    }

    #[tokio::test]
    async fn shutdown_clears_backend_without_disabling_takeover_for_next_start() {
        let directory = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", directory.path().join("harness.db").display());
        let store = Store::connect(&url).await.unwrap();
        store.set_cursor_takeover_enabled(true).await.unwrap();
        let harness = CursorHarness::new(store.clone()).unwrap();
        harness.set_backend_addr("127.0.0.1:51526".parse().unwrap());
        harness.shutdown().await.unwrap();
        harness.restore_if_enabled().await.unwrap();
        assert!(harness.inner.backend_addr.read().is_none());
        assert!(harness.proxy_port().await.is_none());
        assert!(store.cursor_takeover_enabled().await.unwrap());
    }
}
