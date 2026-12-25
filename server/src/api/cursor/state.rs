//! Typed state shared across all Cursor-facing HTTP handlers.
use std::sync::Arc;

use axum::http::{header, HeaderMap};

use crate::cursor::{
    services::{
        auth::{CursorAuthInspector, CursorAuthToken},
        catalog_cache::CatalogCache,
        entitlement::FreeEntitlementCache,
        knowledge::KnowledgeService,
    },
    transport::TransportRegistry,
};

use super::proxy::CursorProxy;

#[derive(Clone)]
pub struct CursorApiState {
    pub registry: Arc<TransportRegistry>,
    pub proxy: CursorProxy,
    pub knowledge: Arc<KnowledgeService>,
    pub free_entitlements: Arc<FreeEntitlementCache>,
    pub catalog_cache: CatalogCache,
    pub auth: Arc<dyn CursorAuthInspector>,
}

impl CursorApiState {
    pub fn new(
        registry: TransportRegistry,
        proxy: CursorProxy,
        knowledge: KnowledgeService,
        catalog_cache: CatalogCache,
        auth: Arc<dyn CursorAuthInspector>,
    ) -> Self {
        Self {
            registry: Arc::new(registry),
            proxy,
            knowledge: Arc::new(knowledge),
            free_entitlements: Arc::new(FreeEntitlementCache::default()),
            catalog_cache,
            auth,
        }
    }

    pub fn classify_auth<'a>(&self, headers: &'a HeaderMap) -> CursorAuthToken<'a> {
        self.auth
            .classify_authorization(authorization_header(headers))
    }

    pub fn is_local_auth(&self, headers: &HeaderMap) -> bool {
        self.auth
            .is_local_authorization(authorization_header(headers))
    }

    pub fn auth_subject(&self, headers: &HeaderMap) -> Option<String> {
        self.auth
            .authorization_subject(authorization_header(headers))
    }
}

fn authorization_header(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
}
