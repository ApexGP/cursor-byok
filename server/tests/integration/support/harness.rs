//! Shared test harness, cached prompt assets, and isolated SQLite fixtures.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
};

use cursor_server::{
    api::cursor::{self, proxy::CursorProxy, CursorApiState},
    control::{self, ControlService},
    cursor::{
        prompting::{PromptAssets, PromptCompiler},
        protocol::proto::agent::v1 as pb,
        services::{
            auth::DefaultCursorAuthInspector, catalog_cache::CatalogCache,
            knowledge::KnowledgeService,
        },
        TransportRegistry,
    },
    diagnostics::DiagnosticsHub,
    model::{CanonicalMessage, ModelConfig, ModelConfigInput, Origin, Role},
    network::NetworkClients,
    store::Store,
};
use tempfile::TempDir;

use super::{fake_provider::FakeProvider, stream::CursorStreamDriver};

static PROMPT_ASSETS: LazyLock<PromptAssets> = LazyLock::new(|| {
    PromptAssets::load(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("prompt/cursor")
            .as_path(),
    )
    .expect("load Cursor prompt assets")
});

pub fn prompt_assets() -> PromptAssets {
    PROMPT_ASSETS.clone()
}

pub fn prompt_compiler() -> PromptCompiler {
    PromptCompiler::new(prompt_assets())
}

pub async fn temp_store() -> (TempDir, Store) {
    let directory = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}", directory.path().join("test.db").display());
    let store = Store::connect(&url).await.unwrap();
    (directory, store)
}

pub fn user(id: &str, text: &str) -> CanonicalMessage {
    CanonicalMessage::text(id, Role::User, Origin::User, text)
}

pub struct TestHarness {
    pub _dir: TempDir,
    pub store: Store,
    pub provider: FakeProvider,
    pub registry: TransportRegistry,
}

impl TestHarness {
    pub async fn new() -> Self {
        let (_dir, store) = temp_store().await;
        let provider = FakeProvider::default();
        let registry =
            TransportRegistry::new(store.clone(), Arc::new(provider.clone()), prompt_compiler());
        Self {
            _dir,
            store,
            provider,
            registry,
        }
    }

    pub async fn with_local_rules(rules_dir: impl Into<PathBuf>) -> Self {
        let (_dir, store) = temp_store().await;
        let provider = FakeProvider::default();
        let registry = TransportRegistry::with_local_rules(
            store.clone(),
            Arc::new(provider.clone()),
            prompt_compiler(),
            rules_dir.into(),
        );
        Self {
            _dir,
            store,
            provider,
            registry,
        }
    }

    pub async fn create_model(&self, input: ModelConfigInput) -> ModelConfig {
        self.store.create_model(&input).await.unwrap()
    }

    pub fn rules_root(&self) -> PathBuf {
        self._dir.path().join("rules")
    }

    pub fn cursor_router(&self) -> axum::Router {
        self.cursor_router_with_rules(self.rules_root())
    }

    pub fn cursor_router_with_rules(&self, rules_root: impl Into<PathBuf>) -> axum::Router {
        let clients = NetworkClients::new(self.store.clone());
        let state = CursorApiState::new(
            self.registry.clone(),
            CursorProxy::cursor(clients),
            KnowledgeService::with_root(rules_root.into()).unwrap(),
            CatalogCache::in_memory(),
            Arc::new(DefaultCursorAuthInspector),
        );
        cursor::router(state)
    }

    pub fn control_router(&self, diagnostics: Option<Arc<DiagnosticsHub>>) -> axum::Router {
        let control = ControlService::new(
            self.store.clone(),
            Arc::new(self.provider.clone()),
            NetworkClients::new(self.store.clone()),
            diagnostics,
        )
        .unwrap();
        control::api_router(control)
    }

    pub async fn open_stream(&self, request_id: &str) -> CursorStreamDriver {
        CursorStreamDriver::open(&self.registry, request_id).await
    }

    pub async fn start_run(
        &self,
        request_id: &str,
        message: pb::AgentClientMessage,
    ) -> CursorStreamDriver {
        CursorStreamDriver::open_and_send(&self.registry, request_id, message).await
    }

    pub async fn shutdown(&self) {
        self.registry.shutdown().await;
    }
}
