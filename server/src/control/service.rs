//! Implements control API shared state, model CRUD, and settings facade.
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::{
    diagnostics::DiagnosticsHub,
    local_app::CursorHarness,
    model::{resolve_default_model_id, ModelConfig, ModelConfigInput, Overview},
    provider::Provider,
    store::{
        CommitSettings, DesktopSettings, PortSettings, ProxySettings, ProxySettingsInput,
        StatisticsStorage, Store, TabSettings, TokenPricingSettings,
    },
    Error, Result,
};

#[derive(Clone)]
pub struct ControlService {
    pub(super) store: Store,
    cursor_harness: CursorHarness,
    pub(super) provider: Arc<dyn Provider>,
    pub(super) clients: crate::network::NetworkClients,
    pub(super) model_tests: Arc<Mutex<BTreeMap<String, CancellationToken>>>,
    diagnostics: Option<Arc<DiagnosticsHub>>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub struct ObservabilitySettings {
    pub detailed: bool,
}

impl ControlService {
    pub fn new(
        store: Store,
        provider: Arc<dyn Provider>,
        clients: crate::network::NetworkClients,
        diagnostics: Option<Arc<DiagnosticsHub>>,
    ) -> Result<Self> {
        let cursor_harness = CursorHarness::new(store.clone())?;
        Ok(Self::with_harness(
            store,
            cursor_harness,
            provider,
            clients,
            diagnostics,
        ))
    }

    pub(super) fn with_harness(
        store: Store,
        cursor_harness: CursorHarness,
        provider: Arc<dyn Provider>,
        clients: crate::network::NetworkClients,
        diagnostics: Option<Arc<DiagnosticsHub>>,
    ) -> Self {
        Self {
            cursor_harness,
            store,
            provider,
            clients,
            model_tests: Arc::new(Mutex::new(BTreeMap::new())),
            diagnostics,
        }
    }

    pub(crate) fn diagnostics(&self) -> Option<&Arc<DiagnosticsHub>> {
        self.diagnostics.as_ref()
    }

    pub(crate) fn clients(&self) -> &crate::network::NetworkClients {
        &self.clients
    }

    pub fn cursor_harness(&self) -> &CursorHarness {
        &self.cursor_harness
    }

    async fn sync_cursor_catalog_best_effort(&self) {
        if let Err(error) = self.cursor_harness.sync_model_cache().await {
            tracing::warn!(%error, "failed to sync Cursor model cache");
        }
    }

    pub async fn models(&self) -> Result<Vec<ModelConfig>> {
        self.store.models().await
    }

    /// Returns the effective default model, falling back to the first
    /// configured model when nothing was saved or the saved model is gone.
    pub async fn default_model_id(&self) -> Result<Option<String>> {
        let available = self.available_model_ids().await?;
        let stored = self.store.default_model_id().await?;
        Ok(resolve_default_model_id(stored.as_deref(), &available))
    }

    pub async fn set_default_model_id(&self, model_id: Option<&str>) -> Result<Option<String>> {
        let available = self.available_model_ids().await?;
        let requested = model_id.map(str::trim).filter(|value| !value.is_empty());
        if let Some(model_id) = requested {
            if !available.iter().any(|candidate| candidate == model_id) {
                return Err(Error::Config(format!("model {model_id} is not configured")));
            }
        }
        self.store.set_default_model_id(requested).await?;
        Ok(resolve_default_model_id(requested, &available))
    }

    async fn available_model_ids(&self) -> Result<Vec<String>> {
        Ok(self
            .store
            .models()
            .await?
            .iter()
            .map(|model| model.model_hash.clone())
            .collect())
    }

    pub async fn overview(
        &self,
        start_ms: Option<i64>,
        end_ms: Option<i64>,
        model_hashes: Option<&[String]>,
        bucket_ms: Option<i64>,
    ) -> Result<Overview> {
        self.store
            .overview(start_ms, end_ms, model_hashes, bucket_ms)
            .await
    }

    pub async fn create_models(&self, models: &[ModelConfigInput]) -> Result<Vec<ModelConfig>> {
        let saved = self.store.create_models(models).await?;
        self.sync_cursor_catalog_best_effort().await;
        Ok(saved)
    }

    pub async fn reorder_models(&self, model_hashes: &[String]) -> Result<Vec<ModelConfig>> {
        let saved = self.store.reorder_models(model_hashes).await?;
        self.sync_cursor_catalog_best_effort().await;
        Ok(saved)
    }

    pub async fn delete_model(&self, model_hash: &str) -> Result<()> {
        self.store.delete_model(model_hash).await?;
        self.sync_cursor_catalog_best_effort().await;
        Ok(())
    }

    pub async fn update_model(
        &self,
        model_hash: &str,
        input: &ModelConfigInput,
    ) -> Result<ModelConfig> {
        let saved = self.store.update_model(model_hash, input).await?;
        self.sync_cursor_catalog_best_effort().await;
        Ok(saved)
    }

    pub async fn observability(&self) -> Result<ObservabilitySettings> {
        Ok(ObservabilitySettings {
            detailed: self.store.detailed_logging().await?,
        })
    }

    pub async fn set_observability(
        &self,
        settings: ObservabilitySettings,
    ) -> Result<ObservabilitySettings> {
        self.store.set_detailed_logging(settings.detailed).await?;
        Ok(settings)
    }

    pub async fn ports(&self) -> Result<PortSettings> {
        self.store.port_settings().await
    }

    pub async fn set_ports(&self, settings: PortSettings) -> Result<PortSettings> {
        self.store.set_port_settings(settings).await?;
        Ok(settings)
    }

    pub async fn statistics_storage(&self) -> Result<StatisticsStorage> {
        self.store.statistics_storage().await
    }

    pub async fn clear_statistics_storage(&self) -> Result<StatisticsStorage> {
        self.store.clear_statistics_storage().await
    }

    pub async fn clear_all_statistics_storage(&self) -> Result<StatisticsStorage> {
        self.store.clear_all_statistics_storage().await
    }

    pub async fn proxy_settings(&self) -> Result<ProxySettings> {
        self.store.proxy_settings().await
    }

    pub async fn set_proxy_settings(&self, settings: ProxySettingsInput) -> Result<ProxySettings> {
        if settings.mode.is_custom() {
            let local_proxy_port = match self.cursor_harness.proxy_port().await {
                Some(port) => port,
                None => self.store.port_settings().await?.proxy_port,
            };
            crate::network::reject_self_proxy(&settings.address, local_proxy_port)?;
        }
        let settings = self.store.set_proxy_settings(settings).await?;
        self.clients.invalidate().await;
        Ok(settings)
    }

    pub async fn tab_settings(&self) -> Result<TabSettings> {
        self.store.tab_settings().await
    }

    pub async fn set_tab_settings(&self, settings: TabSettings) -> Result<TabSettings> {
        self.cursor_harness.set_tab_settings(settings).await
    }

    pub async fn desktop_settings(&self) -> Result<DesktopSettings> {
        self.store.desktop_settings().await
    }

    pub async fn set_desktop_settings(&self, settings: DesktopSettings) -> Result<()> {
        self.store.set_desktop_settings(settings).await
    }

    pub async fn commit_settings(&self) -> Result<CommitSettings> {
        self.store.commit_settings().await
    }

    pub async fn set_commit_settings(&self, settings: CommitSettings) -> Result<CommitSettings> {
        self.store.set_commit_settings(settings).await
    }

    pub async fn pricing_settings(&self) -> Result<TokenPricingSettings> {
        self.store.pricing_settings().await
    }

    pub async fn set_pricing_settings(
        &self,
        settings: TokenPricingSettings,
    ) -> Result<TokenPricingSettings> {
        self.store.set_pricing_settings(settings).await
    }
}
