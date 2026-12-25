//! Exposes the local desktop application integration.
mod account;
mod ca;
pub(crate) mod catalog_sync;
pub(crate) mod composer_state;
mod creds_patch;
mod paths;
mod process;
mod proxy;
mod server_config_patch;
mod settings;
pub(crate) mod state_db;
mod statsig_patch;
pub mod strategy;

use std::{
    net::SocketAddr,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use crate::{
    store::{Store, TabMode, TabSettings},
    Error, Result,
};

pub use self::{
    account::LocalCursorAuth,
    catalog_sync::CursorCatalogSync,
    composer_state::LocalComposerGoalReader,
    strategy::{BackendStrategy, ProxySupportPolicy},
};

use self::{ca::CaManager, proxy::ProxyRuntime, strategy::is_managed_local_backend};

/// Returns Cursor's `state.vscdb` path for read-only diagnostic evidence.
pub(crate) fn cursor_state_db_path() -> Result<std::path::PathBuf> {
    paths::state_db_path()
}

/// Returns the installed Cursor version, if available, for diagnostic evidence.
pub(crate) async fn cursor_version() -> Result<Option<String>> {
    process::cursor_version().await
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
    proxy_policy: ProxySupportPolicy,
    backend_strategy: BackendStrategy,
    shutdown: CancellationToken,
    supervisor_started: AtomicBool,
    /// Serializes stop/sync/launch sequences from the UI, startup reconcile,
    /// and the version watchdog.
    cursor_control: Mutex<()>,
    /// Backoff for a failed version-triggered restart.
    cursor_retry_at: Mutex<Option<std::time::Instant>>,
    #[cfg(test)]
    settings_path_override: Option<std::path::PathBuf>,
    #[cfg(test)]
    state_db_path_override: Option<std::path::PathBuf>,
}

impl CursorHarness {
    pub fn new(store: Store) -> Result<Self> {
        Self::with_strategy(
            store,
            ProxySupportPolicy::default(),
            BackendStrategy::default(),
        )
    }

    pub fn with_strategy(
        store: Store,
        proxy_policy: ProxySupportPolicy,
        backend_strategy: BackendStrategy,
    ) -> Result<Self> {
        Ok(Self::with_ca_and_strategy(
            store,
            CaManager::managed()?,
            proxy_policy,
            backend_strategy,
        ))
    }

    #[cfg(test)]
    pub(crate) fn with_ca_dir(store: Store, ca_dir: std::path::PathBuf) -> Self {
        Self::with_ca_and_strategy(
            store,
            CaManager::at(ca_dir),
            ProxySupportPolicy::default(),
            BackendStrategy::default(),
        )
    }

    #[cfg(test)]
    pub(crate) fn with_test_config(
        store: Store,
        ca_dir: std::path::PathBuf,
        settings_path: std::path::PathBuf,
        state_db_path: std::path::PathBuf,
        proxy_policy: ProxySupportPolicy,
        backend_strategy: BackendStrategy,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                store,
                ca: CaManager::at(ca_dir),
                ca_initialization: Mutex::new(()),
                backend_addr: RwLock::new(None),
                tab_mode: Arc::new(RwLock::new(TabMode::default())),
                proxy: Mutex::new(ProxyRuntime::default()),
                proxy_policy,
                backend_strategy,
                shutdown: CancellationToken::new(),
                supervisor_started: AtomicBool::new(false),
                cursor_control: Mutex::new(()),
                cursor_retry_at: Mutex::new(None),
                settings_path_override: Some(settings_path),
                state_db_path_override: Some(state_db_path),
            }),
        }
    }

    fn with_ca_and_strategy(
        store: Store,
        ca: CaManager,
        proxy_policy: ProxySupportPolicy,
        backend_strategy: BackendStrategy,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                store,
                ca,
                ca_initialization: Mutex::new(()),
                backend_addr: RwLock::new(None),
                tab_mode: Arc::new(RwLock::new(TabMode::default())),
                proxy: Mutex::new(ProxyRuntime::default()),
                proxy_policy,
                backend_strategy,
                shutdown: CancellationToken::new(),
                supervisor_started: AtomicBool::new(false),
                cursor_control: Mutex::new(()),
                cursor_retry_at: Mutex::new(None),
                #[cfg(test)]
                settings_path_override: None,
                #[cfg(test)]
                state_db_path_override: None,
            }),
        }
    }

    pub fn proxy_policy(&self) -> ProxySupportPolicy {
        self.inner.proxy_policy
    }

    pub fn backend_strategy(&self) -> BackendStrategy {
        self.inner.backend_strategy
    }

    pub fn set_backend_addr(&self, addr: SocketAddr) {
        *self.inner.backend_addr.write() = Some(addr);
    }

    pub async fn proxy_port(&self) -> Option<u16> {
        self.inner.proxy.lock().await.port()
    }

    async fn live_proxy_url(&self) -> Option<String> {
        self.inner.proxy.lock().await.url()
    }

    fn backend_url(&self) -> Option<String> {
        self.inner
            .backend_addr
            .read()
            .map(|address| format!("http://{address}"))
    }

    async fn effective_service_url(&self) -> Result<Option<String>> {
        if let Some(live) = self.backend_url() {
            return Ok(Some(live));
        }
        let port = self.inner.store.port_settings().await?.service_port;
        Ok((port != 0).then(|| format!("http://127.0.0.1:{port}")))
    }

    async fn settings_proxy_url(&self) -> Result<Option<String>> {
        #[cfg(test)]
        if let Some(path) = &self.inner.settings_path_override {
            return settings::proxy_url_at(path).await;
        }
        settings::proxy_url().await
    }

    async fn settings_match(&self, proxy_url: &str) -> Result<bool> {
        #[cfg(test)]
        if let Some(path) = &self.inner.settings_path_override {
            return settings::settings_match_at(path, proxy_url, self.inner.proxy_policy).await;
        }
        settings::settings_match(proxy_url, self.inner.proxy_policy).await
    }

    async fn clear_proxy_settings(&self) -> Result<()> {
        #[cfg(test)]
        if let Some(path) = &self.inner.settings_path_override {
            return settings::clear_proxy_settings_at(path).await;
        }
        settings::clear_proxy_settings().await
    }

    async fn clear_stale_managed_settings(&self) -> Result<()> {
        #[cfg(test)]
        if let Some(path) = &self.inner.settings_path_override {
            return settings::clear_stale_managed_settings_at(path).await;
        }
        settings::clear_stale_managed_settings().await
    }

    async fn apply_cursor_configuration(&self, proxy_url: &str) -> Result<()> {
        #[cfg(test)]
        if let Some(path) = &self.inner.state_db_path_override {
            account::inject_if_missing_at(path).await?;
        } else {
            account::inject_if_missing().await?;
        }
        #[cfg(not(test))]
        account::inject_if_missing().await?;

        #[cfg(test)]
        if let Some(path) = &self.inner.settings_path_override {
            return settings::write_proxy_settings_at(path, proxy_url, self.inner.proxy_policy)
                .await;
        }
        settings::write_proxy_settings(proxy_url, self.inner.proxy_policy).await
    }

    /// Starts one background loop that brings up or revives the local proxy
    /// once the CA is ready and repairs Cursor's managed proxy settings if
    /// they drift while takeover is enabled. Stops cleanly when `shutdown()` is
    /// called.
    fn ensure_supervisor(&self) {
        if self.inner.shutdown.is_cancelled() {
            return;
        }
        if self.inner.supervisor_started.swap(true, Ordering::AcqRel) {
            return;
        }
        let harness = self.clone();
        let shutdown = self.inner.shutdown.clone();
        tracing::info!("Cursor proxy supervisor started");
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(5));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    biased;
                    _ = shutdown.cancelled() => {
                        tracing::info!("Cursor proxy supervisor stopped");
                        break;
                    }
                    _ = interval.tick() => {
                        if shutdown.is_cancelled() {
                            break;
                        }
                        if let Err(error) = harness.supervise_once().await {
                            tracing::warn!(%error, "failed to supervise Cursor proxy");
                        }
                    }
                }
            }
        });
    }

    async fn supervise_once(&self) -> Result<()> {
        if self.inner.shutdown.is_cancelled() {
            return Ok(());
        }
        if !self.inner.store.cursor_takeover_enabled().await? {
            return Ok(());
        }
        if !matches!(self.inner.ca.state_async().await?, CaState::Ready) {
            return Ok(());
        }
        let (running, proxy_url) = {
            let proxy = self.inner.proxy.lock().await;
            (proxy.running(), proxy.url())
        };
        if !running {
            if self.inner.shutdown.is_cancelled()
                || !self.inner.store.cursor_takeover_enabled().await?
                || self.inner.backend_addr.read().is_none()
            {
                return Ok(());
            }
            tracing::warn!("local Cursor proxy is not running; starting it");
            self.ensure_proxy().await?;
            return Ok(());
        }
        if let Some(proxy_url) = proxy_url {
            self.reconcile_drifted_proxy_settings(&proxy_url).await?;
        }
        self.ensure_cursor_version().await?;
        Ok(())
    }

    async fn reconcile_drifted_proxy_settings(&self, proxy_url: &str) -> Result<bool> {
        if self.settings_match(proxy_url).await? {
            return Ok(false);
        }
        // Serialize with `disable()` / `shutdown()` (which stop and clear
        // settings under the same proxy lock) and re-check the takeover state
        // under the lock before writing.
        let proxy = self.inner.proxy.lock().await;
        if self.inner.shutdown.is_cancelled() || !self.inner.store.cursor_takeover_enabled().await?
        {
            return Ok(false);
        }
        let Some(live_url) = proxy.url() else {
            return Ok(false);
        };
        if self.settings_match(&live_url).await? {
            return Ok(false);
        }
        tracing::warn!(
            proxy_url = live_url,
            policy = self.inner.proxy_policy.as_setting_value(),
            "Cursor proxy settings drifted; restoring the local proxy"
        );
        self.apply_cursor_configuration(&live_url).await?;
        Ok(true)
    }

    pub async fn cleanup_stale_settings(&self) -> Result<()> {
        // When takeover is enabled and the CA is ready, keep the managed proxy
        // settings: `restore` rewrites them with the live port on every start.
        if self.inner.store.cursor_takeover_enabled().await?
            && matches!(self.inner.ca.state_async().await?, CaState::Ready)
        {
            return Ok(());
        }
        self.clear_stale_managed_settings().await
    }

    /// Restores an already-enabled takeover at process startup without
    /// terminating Cursor synchronously. Whenever takeover is enabled, the
    /// background supervisor starts immediately so trusting the CA later brings
    /// the proxy online automatically.
    pub async fn restore(&self) -> Result<()> {
        if !self.inner.store.cursor_takeover_enabled().await? {
            return Ok(());
        }
        self.ensure_supervisor();
        if !matches!(self.inner.ca.state_async().await?, CaState::Ready) {
            tracing::info!("Cursor takeover is enabled but the local CA is not ready");
            return Ok(());
        }
        let previous_proxy_url = self.settings_proxy_url().await.unwrap_or(None);
        self.ensure_proxy().await?;
        let proxy_url = self.live_proxy_url().await;
        let proxy_changed =
            proxy_url.is_some() && previous_proxy_url.as_deref() != proxy_url.as_deref();
        if let Err(error) = self.sync_model_cache().await {
            tracing::warn!(%error, "failed to sync Cursor model cache at startup");
        }
        let service_url = self.backend_url();
        tracing::info!(
            proxy_port = self.proxy_port().await,
            service_url = service_url.as_deref(),
            proxy_changed,
            "restored Cursor takeover at startup"
        );
        // Let the HTTP server start before relaunching Cursor against the new
        // service port. This also refreshes Cursor's process-level proxy/config
        // after a port change.
        let harness = self.clone();
        let shutdown = self.inner.shutdown.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = shutdown.cancelled() => {
                    tracing::debug!("startup Cursor reconciler cancelled before running");
                }
                _ = tokio::time::sleep(Duration::from_secs(2)) => {
                    if shutdown.is_cancelled() {
                        return;
                    }
                    if let Err(error) = harness.reconcile_cursor_backend(proxy_changed).await {
                        tracing::warn!(%error, "failed to reconcile Cursor backend after startup");
                    }
                }
            }
        });
        Ok(())
    }

    /// Mirrors configured models into Cursor's persisted catalog. Prefers the
    /// live bound backend address and falls back to the persisted service port
    /// when not yet bound. Reports failures to diagnostics.
    pub async fn sync_model_cache(&self) -> Result<CursorCatalogSync> {
        if !self.inner.store.cursor_takeover_enabled().await? {
            return Ok(CursorCatalogSync::default());
        }
        let service_url = if self.inner.backend_strategy.should_patch_backend_urls() {
            self.effective_service_url().await?
        } else {
            None
        };
        let result = catalog_sync::sync_with(&self.inner.store, service_url.as_deref()).await;
        match result {
            Ok(synced) => Ok(synced),
            Err(error) => {
                let cursor_running = process::cursor_running().await.unwrap_or(false);
                crate::diagnostics::capture_sync_error(&error, true, cursor_running);
                Err(error)
            }
        }
    }

    /// Purely read-only status snapshot of the local Cursor harness.
    pub async fn status(&self) -> Result<CursorHarnessStatus> {
        let models = self.inner.store.models().await?;
        let configured_models = models.len();
        let enabled_models = configured_models;
        let ca = self.inner.ca.state_async().await?;
        let (running, proxy_url) = {
            let proxy = self.inner.proxy.lock().await;
            (proxy.running(), proxy.url())
        };
        let settings_applied = match proxy_url.as_deref() {
            Some(url) => self.settings_match(url).await?,
            None => false,
        };
        let integration = match (running, settings_applied) {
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
        if self.inner.store.cursor_takeover_enabled().await? {
            self.ensure_supervisor();
            if matches!(self.inner.ca.state_async().await?, CaState::Ready)
                && self.inner.backend_addr.read().is_some()
            {
                self.ensure_proxy().await?;
            }
        }
        self.status().await
    }

    pub async fn set_enabled(&self, enabled: bool) -> Result<CursorHarnessStatus> {
        if enabled {
            self.inner.store.set_cursor_takeover_enabled(true).await?;
            self.ensure_proxy().await?;
            self.ensure_supervisor();
            if let Err(error) = self.restart_cursor().await {
                tracing::warn!(%error, "failed to restart Cursor with the local backend");
            }
        } else {
            self.inner.store.set_cursor_takeover_enabled(false).await?;
            self.disable().await?;
        }
        self.status().await
    }

    /// Restarts Cursor with the configured local backend strategy.
    /// Cursor's extension-host transport bypasses `http.proxy`; launching with
    /// `--test-backend-url` keeps Agent Run/Bidi on the local HTTP/1.1 endpoint.
    pub async fn restart_cursor(&self) -> Result<()> {
        if !self.inner.store.cursor_takeover_enabled().await? {
            return Err(Error::Config("Cursor takeover is not enabled".into()));
        }
        let service_url = self
            .backend_url()
            .ok_or_else(|| Error::Config("desktop management server is not ready".into()))?;
        let _control = self.inner.cursor_control.lock().await;
        self.perform_restart(&service_url, "manual_restart").await
    }

    /// Stops Cursor, syncs persisted state while Cursor is offline, relaunches
    /// Cursor with the active strategy, and records the observed version.
    /// Callers must hold `self.inner.cursor_control`.
    async fn perform_restart(&self, service_url: &str, reason: &str) -> Result<()> {
        tracing::info!(service_url, reason, "restarting Cursor with local backend");
        // Cursor must be stopped before patching applicationUser; otherwise its
        // in-memory state overwrites the sync and resets model visibility.
        if let Err(error) = process::stop_cursor().await {
            crate::diagnostics::capture_process_error("stop_cursor", &error);
            return Err(error);
        }
        if let Err(error) = self.sync_model_cache().await {
            tracing::warn!(%error, reason, "failed to sync Cursor model cache before restart");
        }
        if let Err(error) = process::launch_cursor(service_url, self.inner.backend_strategy).await {
            crate::diagnostics::capture_process_error("launch_cursor", &error);
            return Err(error);
        }
        self.record_cursor_version().await;
        Ok(())
    }

    /// Refreshes Cursor after a BYOK restart when either the proxy port changed
    /// or Cursor still points at a previous local service port. Cursor launched
    /// for an unrelated backend (or without `--test-backend-url`) is left alone.
    async fn reconcile_cursor_backend(&self, proxy_changed: bool) -> Result<()> {
        if self.inner.shutdown.is_cancelled() || !self.inner.store.cursor_takeover_enabled().await?
        {
            return Ok(());
        }
        let Some(service_url) = self.backend_url() else {
            return Ok(());
        };
        if !process::cursor_running().await? {
            tracing::info!(
                service_url,
                "Cursor is not running; it must be launched with --test-backend-url"
            );
            return Ok(());
        }
        let current = process::cursor_backend_override().await?;
        let molten_ok = if current.as_deref().is_some_and(is_managed_local_backend) {
            process::cursor_has_molten_backend(&service_url).await?
        } else {
            None
        };
        let (cursor_version, version_changed) = self.cursor_version_change().await;
        let version_restart = version_changed
            && self
                .inner
                .backend_strategy
                .should_restart_on_version_change();
        let backend_restart = self.inner.backend_strategy.should_restart_cursor(
            proxy_changed,
            current.as_deref(),
            &service_url,
            molten_ok,
        );
        if backend_restart || version_restart {
            let _control = self.inner.cursor_control.lock().await;
            if self.inner.shutdown.is_cancelled() {
                return Ok(());
            }
            if !backend_restart {
                // Another restart may have recorded this version while we
                // waited for the lock.
                let stored = self.inner.store.cursor_version().await.unwrap_or(None);
                if stored.as_deref() == cursor_version.as_deref() {
                    return Ok(());
                }
            }
            tracing::info!(
                service_url,
                proxy_changed,
                molten_ok,
                version_changed,
                version = ?cursor_version,
                "restarting Cursor to apply local backend settings"
            );
            return self
                .perform_restart(&service_url, "startup_reconcile")
                .await;
        }
        match current {
            Some(url) if url == service_url => {
                tracing::info!(service_url, "Cursor already uses the local backend")
            }
            Some(url) => {
                tracing::info!(url, "Cursor uses a non-managed backend URL; not restarting")
            }
            None => tracing::info!(
                "Cursor is running without a detected --test-backend-url; use the restart button"
            ),
        }
        Ok(())
    }

    async fn cursor_version_change(&self) -> (Option<String>, bool) {
        let version = match process::cursor_version().await {
            Ok(version) => version,
            Err(error) => {
                tracing::warn!(%error, "failed to read Cursor version");
                None
            }
        };
        let stored = match self.inner.store.cursor_version().await {
            Ok(version) => version,
            Err(error) => {
                tracing::warn!(%error, "failed to read stored Cursor version");
                return (version, false);
            }
        };
        let changed = cursor_version_changed(stored.as_deref(), version.as_deref());
        (version, changed)
    }

    async fn record_cursor_version(&self) {
        match process::cursor_version().await {
            Ok(Some(version)) => {
                if let Err(error) = self.inner.store.set_cursor_version(&version).await {
                    tracing::warn!(%error, "failed to persist Cursor version");
                }
            }
            Ok(None) => {}
            Err(error) => tracing::warn!(%error, "failed to read Cursor version"),
        }
    }

    /// Cursor's updater relaunches the app without our `--test-backend-url`
    /// argument. The extension host ignores `http.proxy`, so the first Agent
    /// run then goes to the official backend and fails with an unknown BYOK
    /// model ID. Restart Cursor once per version change so it picks the local
    /// backend up again.
    async fn ensure_cursor_version(&self) -> Result<()> {
        if !self
            .inner
            .backend_strategy
            .should_restart_on_version_change()
        {
            return Ok(());
        }
        if !process::cursor_running().await? {
            return Ok(());
        }
        let (version, changed) = self.cursor_version_change().await;
        if !changed {
            return Ok(());
        }
        let Some(version) = version else {
            return Ok(());
        };
        let _control = self.inner.cursor_control.lock().await;
        if self.inner.shutdown.is_cancelled() {
            return Ok(());
        }
        let stored = self.inner.store.cursor_version().await.unwrap_or(None);
        if stored.as_deref() == Some(version.as_str()) {
            return Ok(());
        }
        {
            let mut retry_at = self.inner.cursor_retry_at.lock().await;
            if retry_at.is_some_and(|at| at.elapsed() < Duration::from_secs(60)) {
                return Ok(());
            }
            *retry_at = Some(std::time::Instant::now());
        }
        let Some(service_url) = self.backend_url() else {
            return Ok(());
        };
        tracing::warn!(
            previous_version = ?stored,
            %version,
            "Cursor version changed while running; restarting with the local backend"
        );
        self.perform_restart(&service_url, "version_change").await
    }

    pub async fn set_tab_settings(&self, settings: TabSettings) -> Result<TabSettings> {
        let saved = self.inner.store.set_tab_settings(settings).await?;
        *self.inner.tab_mode.write() = saved.mode;
        Ok(saved)
    }

    async fn ensure_proxy(&self) -> Result<()> {
        if self.inner.shutdown.is_cancelled() {
            return Err(Error::Config("Cursor harness is shutting down".into()));
        }
        if !self.inner.store.cursor_takeover_enabled().await? {
            return Err(Error::Config("Cursor takeover is not enabled".into()));
        }
        if !matches!(self.inner.ca.state_async().await?, CaState::Ready) {
            return Err(Error::Config(
                "initialize and trust the CA before enabling Cursor".into(),
            ));
        }
        let backend_addr = self
            .inner
            .backend_addr
            .read()
            .ok_or_else(|| Error::Config("desktop management server is not ready".into()))?;
        let mut proxy = self.inner.proxy.lock().await;
        // `disable()` / `shutdown()` flip state before taking this lock.
        // Re-check under the lock so a supervisor tick that raced with disable
        // or shutdown cannot start a proxy afterward.
        if self.inner.shutdown.is_cancelled() {
            return Err(Error::Config("Cursor harness is shutting down".into()));
        }
        if !self.inner.store.cursor_takeover_enabled().await? {
            return Err(Error::Config("Cursor takeover is not enabled".into()));
        }
        if proxy.running() {
            if let Some(url) = proxy.url() {
                self.apply_cursor_configuration(&url).await?;
            }
            return Ok(());
        }
        let ca = self.inner.ca.load_async().await?;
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
        if let Err(error) = self.apply_cursor_configuration(&url).await {
            proxy.stop().await;
            return Err(error);
        }
        Ok(())
    }

    /// Stops the active local proxy and clears Cursor's managed proxy settings
    /// without cancelling the harness's background lifecycle token, allowing
    /// takeover to be re-enabled later in the same process.
    pub async fn disable(&self) -> Result<()> {
        // Keep the proxy lock while stopping and clearing settings so a
        // concurrent supervisor tick cannot write the proxy settings after
        // takeover was disabled.
        let mut proxy = self.inner.proxy.lock().await;
        proxy.stop().await;
        self.clear_proxy_settings().await?;
        Ok(())
    }

    /// Terminates background supervisor/reconciler tasks, stops the local
    /// proxy, and clears Cursor's managed proxy settings during server/app
    /// shutdown. Unlike `disable()`, a shut-down harness will not restart
    /// background tasks or proxies.
    pub async fn shutdown(&self) -> Result<()> {
        self.inner.shutdown.cancel();
        self.disable().await
    }
}

fn cursor_version_changed(stored: Option<&str>, current: Option<&str>) -> bool {
    current.is_some_and(|version| stored != Some(version))
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};

    use super::*;
    use crate::local_app::strategy::HTTP_PROXY_SUPPORT_KEY;

    #[test]
    fn restarts_only_when_the_cursor_version_changes() {
        assert!(cursor_version_changed(None, Some("3.31.15")));
        assert!(cursor_version_changed(Some("3.26.13"), Some("3.31.15")));
        assert!(!cursor_version_changed(Some("3.31.15"), Some("3.31.15")));
        assert!(!cursor_version_changed(None, None));
    }

    #[tokio::test]
    async fn status_is_read_only_and_never_starts_proxy_or_writes_settings() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::connect("sqlite::memory:").await.unwrap();
        let settings_path = dir.path().join("settings.json");
        let state_db_path = dir.path().join("state.vscdb");
        let harness = CursorHarness::with_test_config(
            store,
            dir.path().join("ca"),
            settings_path.clone(),
            state_db_path.clone(),
            ProxySupportPolicy::On,
            BackendStrategy::ManagedLocalBackend,
        );
        harness.set_backend_addr(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 59112));

        let status = harness.status().await.unwrap();

        assert!(matches!(status.ca, CaState::Missing));
        assert!(matches!(status.integration, IntegrationState::Disabled));
        assert!(!status.settings_applied);
        assert!(status.proxy_url.is_none());
        assert!(!harness.inner.supervisor_started.load(Ordering::Acquire));
        assert!(!settings_path.exists());
        assert!(!state_db_path.exists());
    }

    #[tokio::test]
    async fn supervisor_override_policy_preserves_override_and_repairs_drift_from_on() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::connect("sqlite::memory:").await.unwrap();
        store.set_cursor_takeover_enabled(true).await.unwrap();
        let ca_dir = dir.path().join("ca");
        let settings_path = dir.path().join("settings.json");
        let state_db_path = dir.path().join("state.vscdb");
        let harness = CursorHarness::with_test_config(
            store,
            ca_dir,
            settings_path.clone(),
            state_db_path.clone(),
            ProxySupportPolicy::Override,
            BackendStrategy::ManagedLocalBackend,
        );
        let backend_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 59112);
        harness.set_backend_addr(backend_addr);

        // Start a real loopback ProxyRuntime backed by a freshly generated local CA.
        harness.inner.ca.initialize_local().unwrap();
        let loaded_ca = harness.inner.ca.load_async().await.unwrap();
        let live_url = {
            let mut proxy = harness.inner.proxy.lock().await;
            let (url, _) = proxy
                .start(backend_addr, loaded_ca, 0, harness.inner.tab_mode.clone())
                .await
                .unwrap();
            url
        };

        // Pre-write settings with "override"; supervisor must not rewrite it back to "on".
        settings::write_proxy_settings_at(&settings_path, &live_url, ProxySupportPolicy::Override)
            .await
            .unwrap();
        assert!(!harness
            .reconcile_drifted_proxy_settings(&live_url)
            .await
            .unwrap());
        let content: serde_json::Value =
            serde_json::from_str(&tokio::fs::read_to_string(&settings_path).await.unwrap())
                .unwrap();
        assert_eq!(content[HTTP_PROXY_SUPPORT_KEY], "override");

        // Simulate external drift to "on"; supervisor must restore "override" (not "on").
        settings::write_proxy_settings_at(&settings_path, &live_url, ProxySupportPolicy::On)
            .await
            .unwrap();
        assert!(harness
            .reconcile_drifted_proxy_settings(&live_url)
            .await
            .unwrap());
        let repaired: serde_json::Value =
            serde_json::from_str(&tokio::fs::read_to_string(&settings_path).await.unwrap())
                .unwrap();
        assert_eq!(repaired[HTTP_PROXY_SUPPORT_KEY], "override");

        // Shutdown cancels background lifecycle, stops proxy, and clears settings.
        harness.shutdown().await.unwrap();
        assert!(harness.inner.shutdown.is_cancelled());
        assert!(harness.proxy_port().await.is_none());
        let cleared: serde_json::Value =
            serde_json::from_str(&tokio::fs::read_to_string(&settings_path).await.unwrap())
                .unwrap();
        assert!(cleared.get(HTTP_PROXY_SUPPORT_KEY).is_none());
    }

    #[tokio::test]
    async fn effective_service_url_prefers_live_addr_over_persisted_port() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::connect("sqlite::memory:").await.unwrap();
        let harness = CursorHarness::with_ca_dir(store.clone(), dir.path().join("ca"));

        assert_eq!(harness.effective_service_url().await.unwrap(), None);

        store.set_service_port(41234).await.unwrap();
        assert_eq!(
            harness.effective_service_url().await.unwrap().as_deref(),
            Some("http://127.0.0.1:41234")
        );

        harness.set_backend_addr(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 59999));
        assert_eq!(
            harness.effective_service_url().await.unwrap().as_deref(),
            Some("http://127.0.0.1:59999")
        );
    }
}
