//! HTTP handlers for Cursor model catalog and default-model RPCs.
use axum::{
    body::Body,
    extract::State,
    http::{Request, Response},
};
use prost::Message;

use crate::{
    cursor::{
        protocol::{catalog, proto::agent::v1 as agent, wire_patch},
        services::catalog_cache,
    },
    model::resolve_default_model_id,
    Result,
};

use super::{http, state::CursorApiState};

pub async fn available_models(
    State(state): State<CursorApiState>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let models = state.registry.store().models().await?;
    tracing::info!(
        model_count = models.len(),
        "appending BYOK models to Cursor AvailableModels"
    );
    let available_models = models
        .iter()
        .map(catalog::available_model)
        .collect::<Vec<_>>();
    let local_count = models.len();
    let local_names = models
        .iter()
        .map(|model| model.model_hash.clone())
        .collect::<Vec<_>>();
    let local = catalog::AvailableModelsAddition {
        model_names: local_names.clone(),
        models: available_models,
    }
    .encode_to_vec();
    match state.proxy.forward_buffered(request).await {
        Ok(upstream) if upstream.status.is_success() => {
            match wire_patch::merge_response(&upstream.body, &local, local_count > 0, &local_names)
            {
                Ok((body, upstream_models)) => {
                    if upstream_models {
                        state.catalog_cache.remember_catalog(&body).await;
                        Ok(upstream.with_body(body))
                    } else if let Some(cached) = state.catalog_cache.cached_catalog().await {
                        tracing::warn!(
                            "Cursor AvailableModels returned no models; serving last complete catalog"
                        );
                        Ok(http::proto_bytes(cached))
                    } else {
                        Err(catalog_cache::missing_catalog_error())
                    }
                }
                Err(error) => {
                    tracing::warn!(%error, "Cursor AvailableModels merge failed");
                    Ok(http::proto_bytes(
                        state.catalog_cache.fallback_catalog().await?,
                    ))
                }
            }
        }
        Ok(upstream) => {
            tracing::warn!(
                status = %upstream.status,
                "Cursor AvailableModels upstream rejected request"
            );
            Ok(http::proto_bytes(
                state.catalog_cache.fallback_catalog().await?,
            ))
        }
        Err(error) => {
            tracing::warn!(%error, "Cursor AvailableModels upstream unavailable");
            Ok(http::proto_bytes(
                state.catalog_cache.fallback_catalog().await?,
            ))
        }
    }
}

pub async fn usable_models(
    State(state): State<CursorApiState>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let models = state.registry.store().models().await?;
    tracing::info!(
        model_count = models.len(),
        "appending BYOK models to Cursor GetUsableModels"
    );
    let local = catalog::UsableModelsAddition {
        models: models.iter().map(catalog::usable_model).collect(),
    }
    .encode_to_vec();
    match state.proxy.forward_buffered(request).await {
        Ok(upstream) if upstream.status.is_success() => {
            let (body, _) = wire_patch::merge_response(&upstream.body, &local, false, &[])?;
            Ok(upstream.with_body(body))
        }
        Ok(upstream) => {
            tracing::warn!(
                status = %upstream.status,
                "Cursor GetUsableModels upstream rejected request; using local catalog"
            );
            Ok(http::proto_bytes(local))
        }
        Err(error) => {
            tracing::warn!(%error, "Cursor GetUsableModels upstream unavailable; using local catalog");
            Ok(http::proto_bytes(local))
        }
    }
}

pub async fn cpp_available_models(
    State(state): State<CursorApiState>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let models = state.registry.store().models().await?;
    let names = models
        .iter()
        .map(|model| model.model_hash.clone())
        .collect::<Vec<_>>();
    let stored_default = state.registry.store().default_model_id().await?;
    let explicit_default = stored_default
        .as_deref()
        .is_some_and(|id| names.iter().any(|name| name == id));
    let local_default = resolve_default_model_id(stored_default.as_deref(), &names);
    tracing::info!(
        model_count = models.len(),
        default_model = local_default.as_deref(),
        "appending BYOK models to Cursor CppService AvailableModels"
    );
    let local = catalog::AvailableCppModelsResponse {
        default_model: local_default.clone(),
        models: names,
    };
    match state.proxy.forward_buffered(request).await {
        Ok(upstream) if upstream.status.is_success() => {
            let body = wire_patch::merge_unary(
                &upstream.body,
                |merged: &mut catalog::AvailableCppModelsResponse| {
                    merged.models.extend(local.models);
                    // An explicitly saved default is authoritative; otherwise keep
                    // the upstream default and only fill it when it is missing.
                    if explicit_default || merged.default_model.as_deref().is_none_or(str::is_empty)
                    {
                        merged.default_model = local_default;
                    }
                },
            )?;
            Ok(upstream.with_body(body))
        }
        Ok(upstream) => {
            tracing::warn!(
                status = %upstream.status,
                "Cursor CppService AvailableModels upstream rejected request; using local catalog"
            );
            Ok(http::proto_message(&local))
        }
        Err(error) => {
            tracing::warn!(%error, "Cursor CppService AvailableModels upstream unavailable; using local catalog");
            Ok(http::proto_message(&local))
        }
    }
}

pub async fn model_labels(
    State(state): State<CursorApiState>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let models = state.registry.store().models().await?;
    let local = catalog::ModelLabelsResponse {
        model_labels: models
            .iter()
            .map(|model| catalog::ModelLabel {
                name: model.model_hash.clone(),
                label: model.display_name.clone(),
                short_label: Some(model.display_name.clone()),
                supports_agent: Some(true),
            })
            .collect(),
    };
    match state.proxy.forward_buffered(request).await {
        Ok(upstream) if upstream.status.is_success() => {
            let body = wire_patch::merge_unary(
                &upstream.body,
                |merged: &mut catalog::ModelLabelsResponse| {
                    merged.model_labels.extend(local.model_labels);
                },
            )?;
            Ok(upstream.with_body(body))
        }
        Ok(upstream) => {
            tracing::warn!(
                status = %upstream.status,
                "Cursor GetModelLabels upstream rejected request; using local labels"
            );
            Ok(http::proto_message(&local))
        }
        Err(error) => {
            tracing::warn!(%error, "Cursor GetModelLabels upstream unavailable; using local labels");
            Ok(http::proto_message(&local))
        }
    }
}

pub async fn last_default_model_nudge() -> Result<Response<Body>> {
    Ok(http::proto_message(
        &catalog::LastDefaultModelNudgeResponse {
            nudge_date: "0".into(),
        },
    ))
}

pub async fn default_model_for_cli(State(state): State<CursorApiState>) -> Result<Response<Body>> {
    let models = state.registry.store().models().await?;
    let stored = state.registry.store().default_model_id().await?;
    Ok(http::proto_message(&agent::GetDefaultModelForCliResponse {
        model: catalog::default_model_details(&models, stored.as_deref()),
    }))
}

pub async fn default_model(State(state): State<CursorApiState>) -> Result<Response<Body>> {
    let models = state.registry.store().models().await?;
    let stored = state.registry.store().default_model_id().await?;
    Ok(http::proto_message(&catalog::default_model_response(
        &models,
        stored.as_deref(),
    )))
}

pub async fn default_model_nudge(State(state): State<CursorApiState>) -> Result<Response<Body>> {
    let models = state.registry.store().models().await?;
    Ok(http::proto_message(&catalog::default_model_nudge_response(
        &models,
    )))
}
