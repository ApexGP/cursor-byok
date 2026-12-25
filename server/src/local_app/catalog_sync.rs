//! Keeps Cursor's persisted model catalog, composer bookkeeping, credentials,
//! Statsig gates, and server-config URLs in sync inside a single atomic
//! `CursorStateDb` write session.
//!
//! Cursor's agent-host module refreshes the catalog directly from the official
//! backend, bypassing the local MITM proxy. That refresh overwrites
//! `availableDefaultModels2` with the official-only list, so we merge local
//! models back into the persisted catalog. User visibility choices
//! (`aiSettings.modelOverrideEnabled` / `modelOverrideDisabled`) are owned by
//! Cursor and are never rewritten. Cursor keeps `applicationUser` in memory, so
//! the sync only runs while Cursor is stopped; restart paths stop Cursor, sync,
//! then launch it again.

#[cfg(test)]
use std::path::Path;

use serde_json::{json, Map, Value};

use crate::{
    cursor::{protocol::catalog::cursor_catalog_entries, services::auth::LOCAL_CURSOR_SUBJECT},
    model::ModelConfig,
    store::Store,
    Error, Result,
};

use super::{
    composer_state, creds_patch, paths, server_config_patch,
    state_db::{
        CursorStateDb, StateDbWriteSession, ACCESS_TOKEN_KEY, APP_USER_KEY, COMPOSER_PREFIX,
        CURSOR_SERVER_CONFIG_KEY, STATSIG_BOOTSTRAP_KEY,
    },
    statsig_patch,
};

const SYNCED_IDS_KEY: &str = "cursorByokModelIds";

#[derive(Debug, Default, serde::Serialize)]
pub struct CursorCatalogSync {
    pub model_ids: Vec<String>,
    pub previous_ids: Vec<String>,
}

pub async fn sync_with(store: &Store, service_url: Option<&str>) -> Result<CursorCatalogSync> {
    if super::process::cursor_running().await? {
        // Cursor keeps applicationUser in memory and periodically flushes it.
        // Writing while it runs loses the race and lets Cursor overwrite user
        // model visibility choices; restart paths stop Cursor before syncing.
        tracing::info!(
            "Cursor is running; skipping applicationUser state sync to preserve model preferences"
        );
        return Ok(CursorCatalogSync::default());
    }
    let path = paths::state_db_path()?;
    if !tokio::fs::try_exists(&path).await? {
        return Ok(CursorCatalogSync::default());
    }
    // Acquire the state DB write lock before loading the model list so
    // concurrent model CRUD cannot race on stale snapshots.
    let session = CursorStateDb::write_session(&path, false).await?;
    let models = store.models().await?;
    sync_session(session, &models, service_url).await
}

#[cfg(test)]
pub(crate) async fn sync_at(path: &Path, models: &[ModelConfig]) -> Result<CursorCatalogSync> {
    sync_at_with_service(path, models, None).await
}

#[cfg(test)]
pub(crate) async fn sync_at_with_service(
    path: &Path,
    models: &[ModelConfig],
    service_url: Option<&str>,
) -> Result<CursorCatalogSync> {
    let session = CursorStateDb::write_session(path, false).await?;
    sync_session(session, models, service_url).await
}

async fn sync_session(
    mut session: StateDbWriteSession,
    models: &[ModelConfig],
    service_url: Option<&str>,
) -> Result<CursorCatalogSync> {
    let mut repaired_composers = 0;
    match session.list_cursor_disk_kv_by_prefix(COMPOSER_PREFIX).await {
        Ok(rows) => {
            let repairs = composer_state::plan_interrupted_generation_repairs(&rows);
            repaired_composers = repairs.len();
            for (key, value) in repairs {
                session.stage_cursor_disk_kv_update(key, value);
            }
        }
        Err(error) => {
            tracing::warn!(%error, "failed to inspect composer generations for repair");
        }
    }

    let Some(text) = session.get_item(APP_USER_KEY).await? else {
        if session.commit().await? {
            tracing::info!(
                repaired_composers,
                "cleared stale composer generation sentinels left by interrupted runs"
            );
        }
        return Ok(CursorCatalogSync::default());
    };

    let mut root: Value = serde_json::from_str(&text)
        .map_err(|error| Error::Config(format!("parse Cursor applicationUser state: {error}")))?;
    let original = root.clone();
    let root_object = root
        .as_object_mut()
        .ok_or_else(|| Error::Config("Cursor applicationUser state is not an object".into()))?;

    let entries = cursor_catalog_entries(models);
    let new_ids = entries
        .iter()
        .filter_map(|entry| entry.get("name").and_then(Value::as_str))
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let previous_ids = root_object
        .get(SYNCED_IDS_KEY)
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    // Only clean up entries for models that disappeared from the configuration.
    let stale_ids = previous_ids
        .iter()
        .filter(|id| !new_ids.iter().any(|new_id| new_id == *id))
        .cloned()
        .collect::<Vec<_>>();

    merge_catalog(
        root_object
            .entry("availableDefaultModels2")
            .or_insert_with(|| Value::Array(Vec::new())),
        &previous_ids,
        &new_ids,
        entries,
    )?;
    let settings = root_object.entry("aiSettings").or_insert_with(|| json!({}));
    let settings = settings
        .as_object_mut()
        .ok_or_else(|| Error::Config("Cursor aiSettings is not an object".into()))?;
    // `userAddedModels` makes Cursor synthesize a second, minimal
    // `isUserAdded=true` catalog row. Clean up only IDs written by older builds.
    // `modelOverrideEnabled` / `modelOverrideDisabled` are the user's choices;
    // never rewrite them here, or a concurrent Cursor flush loses the selection.
    remove_ids(settings, "userAddedModels", &stale_ids);
    remove_ids(settings, "userAddedModels", &new_ids);
    if let Some(service_url) = service_url {
        creds_patch::patch_cursor_creds(root_object, service_url);
    }
    if previous_ids != new_ids {
        root_object.insert(SYNCED_IDS_KEY.into(), string_array(&new_ids));
    }

    let mut app_user_changed = false;
    if root != original {
        session.stage_item_upsert(APP_USER_KEY, serde_json::to_string(&root)?);
        app_user_changed = true;
    }

    let mut statsig_changed = false;
    let access_token = session.get_item(ACCESS_TOKEN_KEY).await.ok().flatten();
    let existing_statsig = session.get_item(STATSIG_BOOTSTRAP_KEY).await.ok().flatten();
    match statsig_patch::plan_statsig_patch(
        existing_statsig.as_deref(),
        access_token.as_deref(),
        LOCAL_CURSOR_SUBJECT,
    ) {
        Ok(Some(updated)) => {
            session.stage_item_upsert(STATSIG_BOOTSTRAP_KEY, updated);
            statsig_changed = true;
        }
        Ok(None) => {}
        Err(error) => {
            tracing::warn!(%error, "failed to patch Cursor Statsig cache");
        }
    }

    let mut server_config_changed = false;
    if let Some(service_url) = service_url {
        let existing_config = session
            .get_item(CURSOR_SERVER_CONFIG_KEY)
            .await
            .ok()
            .flatten();
        match server_config_patch::plan_server_config_patch(existing_config.as_deref(), service_url)
        {
            Ok(Some(updated)) => {
                session.stage_item_upsert(CURSOR_SERVER_CONFIG_KEY, updated);
                server_config_changed = true;
            }
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(%error, "failed to patch Cursor server-config cache");
            }
        }
    }

    if session.commit().await? {
        tracing::info!(
            model_count = new_ids.len(),
            previous_count = previous_ids.len(),
            app_user_changed,
            statsig_changed,
            server_config_changed,
            repaired_composers,
            "synced Cursor state cache"
        );
    } else {
        tracing::info!(
            model_count = new_ids.len(),
            "Cursor state cache already in sync; skipping write"
        );
    }

    Ok(CursorCatalogSync {
        model_ids: new_ids,
        previous_ids,
    })
}

fn merge_catalog(
    catalog: &mut Value,
    previous_ids: &[String],
    new_ids: &[String],
    entries: Vec<Value>,
) -> Result<()> {
    let catalog = catalog
        .as_array_mut()
        .ok_or_else(|| Error::Config("Cursor availableDefaultModels2 is not an array".into()))?;
    catalog.retain(|entry| {
        let Some(name) = entry.get("name").and_then(Value::as_str) else {
            return true;
        };
        !previous_ids.iter().any(|id| id == name) && !new_ids.iter().any(|id| id == name)
    });
    catalog.extend(entries);
    Ok(())
}

fn remove_ids(settings: &mut Map<String, Value>, key: &str, ids: &[String]) {
    if let Some(values) = settings.get_mut(key).and_then(Value::as_array_mut) {
        values.retain(|value| {
            value
                .as_str()
                .is_none_or(|value| !ids.iter().any(|id| id == value))
        });
    }
}

fn string_array(values: &[String]) -> Value {
    Value::Array(values.iter().cloned().map(Value::String).collect())
}

#[cfg(test)]
mod tests {
    use super::{
        super::{
            account,
            state_db::{
                backup_path,
                test_helpers::{
                    create_empty_db, delete_item, read_cursor_disk_kv, read_item,
                    seed_cursor_disk_kv, seed_item,
                },
                BACKUP_EXTENSION,
            },
        },
        *,
    };
    use crate::{
        cursor::services::analytics,
        model::{ModelConfig, ModelType, OPENAI_CHAT_ENDPOINT},
    };

    fn model() -> ModelConfig {
        ModelConfig {
            model_hash: "local-model".into(),
            sort_order: 0,
            display_name: "Local Model".into(),
            group_name: Some("DeepSeek".into()),
            model_type: ModelType::OpenAi,
            base_url: "https://provider.example/v1/chat/completions".into(),
            use_full_url: true,
            api_key: "provider-secret".into(),
            tooltip_data: "Local Model".into(),
            model_id: "upstream-model".into(),
            reasoning_effort: None,
            openai_endpoint: OPENAI_CHAT_ENDPOINT.into(),
            openai_extra_params_enabled: false,
            openai_extra_params: serde_json::json!({}),
            custom_headers_enabled: false,
            custom_headers: serde_json::json!({}),
            anthropic_extra_params_enabled: false,
            anthropic_extra_params: serde_json::json!({}),
            context_window_tokens: Some(1_000_000),
            max_completion_tokens: None,
            anthropic_max_tokens: None,
            anthropic_thinking_effort: None,
            thinking_budget_tokens: None,
            created_at_ms: 0,
            updated_at_ms: 0,
        }
    }

    async fn seed(path: &Path, application_user: Value) {
        seed_item(path, APP_USER_KEY, &application_user.to_string()).await;
    }

    async fn read(path: &Path) -> Value {
        serde_json::from_str(&read_item(path, APP_USER_KEY).await).unwrap()
    }

    #[tokio::test]
    async fn merges_local_models_and_removes_stale_entries() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.vscdb");
        seed(
            &path,
            json!({
                "availableDefaultModels2": [
                    {"name": "official", "clientDisplayName": "Official"},
                    {"name": "stale", "clientDisplayName": "Stale"},
                ],
                "aiSettings": {
                    "modelOverrideEnabled": ["official", "stale"],
                    "modelOverrideDisabled": ["stale"],
                    "userAddedModels": ["stale"],
                },
                "cursorByokModelIds": ["stale"],
            }),
        )
        .await;

        sync_at(&path, &[model()]).await.unwrap();

        let state = read(&path).await;
        let catalog = state["availableDefaultModels2"].as_array().unwrap();
        let names = catalog
            .iter()
            .filter_map(|entry| entry["name"].as_str())
            .collect::<Vec<_>>();
        assert!(names.contains(&"official"));
        assert!(!names.contains(&"stale"));
        assert!(names.contains(&"local-model"));
        let local = catalog
            .iter()
            .find(|entry| entry["name"] == "local-model")
            .expect("local model entry");
        assert_eq!(local["clientDisplayName"], "Local Model");
        assert_eq!(local["contextTokenLimit"], 1_000_000);
        assert!(!local["parameterDefinitions"].as_array().unwrap().is_empty());
        assert!(!local["variants"].as_array().unwrap().is_empty());

        let settings = &state["aiSettings"];
        // Visibility is Cursor-owned: the sync must not add, remove, or reorder
        // these entries, even for local models.
        assert_eq!(
            settings["modelOverrideEnabled"],
            json!(["official", "stale"])
        );
        assert_eq!(settings["modelOverrideDisabled"], json!(["stale"]));
        assert!(!settings["userAddedModels"]
            .as_array()
            .unwrap()
            .iter()
            .any(|value| value == "local-model" || value == "stale"));
        assert_eq!(state[SYNCED_IDS_KEY], json!(["local-model"]));
        assert!(path.with_extension(BACKUP_EXTENSION).exists());
    }

    #[tokio::test]
    async fn preserves_local_models_the_user_turned_off() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.vscdb");
        seed(
            &path,
            json!({
                "availableDefaultModels2": [
                    {"name": "local-model", "clientDisplayName": "Local Model", "defaultOn": true},
                ],
                "aiSettings": {
                    "modelOverrideEnabled": ["local-model"],
                    "modelOverrideDisabled": ["local-model"],
                },
                "cursorByokModelIds": ["local-model"],
            }),
        )
        .await;

        sync_at(&path, &[model()]).await.unwrap();

        let state = read(&path).await;
        let settings = &state["aiSettings"];
        assert_eq!(settings["modelOverrideEnabled"], json!(["local-model"]));
        assert_eq!(settings["modelOverrideDisabled"], json!(["local-model"]));
        assert!(state["availableDefaultModels2"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["name"] == "local-model"));
    }

    #[tokio::test]
    async fn skips_the_write_when_the_state_is_already_current() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.vscdb");
        let service_url = "http://127.0.0.1:59112";
        let entry = cursor_catalog_entries(&[model()])
            .into_iter()
            .next()
            .expect("catalog entry");
        seed(
            &path,
            json!({
                "availableDefaultModels2": [entry],
                "aiSettings": {
                    "modelOverrideEnabled": [],
                    "modelOverrideDisabled": ["official-hidden"],
                },
                "cursorCreds": {
                    "backendUrl": service_url,
                },
                "cursorByokModelIds": ["local-model"],
            }),
        )
        .await;
        let current_statsig = analytics::local_statsig_bootstrap(Some(LOCAL_CURSOR_SUBJECT))
            .unwrap()
            .to_string();
        seed_item(&path, STATSIG_BOOTSTRAP_KEY, &current_statsig).await;
        let current_server_config = json!({
            "agentUrlConfig": {
                "agentUrl": service_url,
                "agentnUrl": service_url,
                "localLoopInferenceUrl": "",
            }
        })
        .to_string();
        seed_item(&path, CURSOR_SERVER_CONFIG_KEY, &current_server_config).await;

        let before_app = read_item(&path, APP_USER_KEY).await;
        let before_statsig = read_item(&path, STATSIG_BOOTSTRAP_KEY).await;
        let before_config = read_item(&path, CURSOR_SERVER_CONFIG_KEY).await;

        sync_at_with_service(&path, &[model()], Some(service_url))
            .await
            .unwrap();

        assert_eq!(read_item(&path, APP_USER_KEY).await, before_app);
        assert_eq!(
            read_item(&path, STATSIG_BOOTSTRAP_KEY).await,
            before_statsig
        );
        assert_eq!(
            read_item(&path, CURSOR_SERVER_CONFIG_KEY).await,
            before_config
        );
        assert!(!backup_path(&path).exists());
    }

    #[tokio::test]
    async fn disables_agent_host_in_persisted_statsig_cache() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.vscdb");
        seed(
            &path,
            json!({
                "availableDefaultModels2": [],
                "aiSettings": {},
            }),
        )
        .await;
        let host_key = analytics::djb2("cursor_agent_host");
        let websocket_key = analytics::djb2("nal_websocket_client");
        let retries_key = analytics::djb2("nal_agent_retries");
        let meta_mcp_key = analytics::djb2("meta_mcp_tool");
        let meta_slim_key = analytics::djb2("mcp_meta_tool_slim_descriptors");
        let input_schema_json_key = analytics::djb2("mcp_input_schema_json");
        let goal_continuation_key = analytics::djb2("agent_goal_continuation");
        let goal_tools_key = analytics::djb2("enableGoalTools");
        let subagent_interrupt_key = analytics::djb2("subagent_support_interrupt");
        let statsig = json!({
            "hash_used": "djb2",
            "user": { "userID": "auth0|user_official" },
            "feature_gates": {
                host_key.clone(): { "name": host_key, "value": true },
                websocket_key.clone(): { "name": websocket_key, "value": true },
                retries_key.clone(): { "name": retries_key, "value": false },
            },
            "has_updates": false,
        });
        seed_item(&path, STATSIG_BOOTSTRAP_KEY, &statsig.to_string()).await;

        sync_at(&path, &[model()]).await.unwrap();

        let statsig: Value =
            serde_json::from_str(&read_item(&path, STATSIG_BOOTSTRAP_KEY).await).unwrap();
        assert_eq!(statsig["user"]["userID"], "auth0|user_official");
        assert_eq!(statsig["feature_gates"][host_key]["value"], false);
        assert_eq!(statsig["feature_gates"][websocket_key]["value"], false);
        assert_eq!(statsig["feature_gates"][retries_key]["value"], true);
        assert_eq!(statsig["feature_gates"][meta_mcp_key]["value"], true);
        assert_eq!(statsig["feature_gates"][meta_slim_key]["value"], true);
        assert_eq!(
            statsig["feature_gates"][input_schema_json_key]["value"],
            true
        );
        assert_eq!(
            statsig["feature_gates"][goal_continuation_key]["value"],
            true
        );
        assert_eq!(statsig["feature_gates"][goal_tools_key]["value"], true);
        assert_eq!(
            statsig["feature_gates"][subagent_interrupt_key]["value"],
            true
        );
        assert_eq!(statsig["has_updates"], true);
    }

    #[tokio::test]
    async fn repairs_legacy_local_ultra_user_and_seeds_missing_statsig_cache() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.vscdb");
        seed(
            &path,
            json!({
                "availableDefaultModels2": [],
                "aiSettings": {},
            }),
        )
        .await;
        let token = account::local_token().unwrap();
        let legacy = json!({
            "hash_used": "none",
            "user": {
                "userID": "local_ultra",
                "customIDs": { "localUserID": "local_ultra" }
            },
            "sdkParams": { "stableID": "local_ultra" },
            "feature_gates": {},
            "has_updates": true,
        });
        seed_item(&path, ACCESS_TOKEN_KEY, &token).await;
        seed_item(&path, STATSIG_BOOTSTRAP_KEY, &legacy.to_string()).await;

        sync_at(&path, &[model()]).await.unwrap();

        let statsig: Value =
            serde_json::from_str(&read_item(&path, STATSIG_BOOTSTRAP_KEY).await).unwrap();
        assert_eq!(statsig["user"]["userID"], LOCAL_CURSOR_SUBJECT);
        assert_eq!(
            statsig["user"]["customIDs"]["localUserID"],
            LOCAL_CURSOR_SUBJECT
        );
        assert_eq!(statsig["sdkParams"]["stableID"], LOCAL_CURSOR_SUBJECT);
        assert_eq!(statsig["feature_gates"]["meta_mcp_tool"]["value"], true);
        assert_eq!(
            statsig["feature_gates"]["mcp_meta_tool_slim_descriptors"]["value"],
            true
        );

        // Removing the row seeds a fresh local bootstrap on the next sync.
        delete_item(&path, STATSIG_BOOTSTRAP_KEY).await;

        sync_at(&path, &[model()]).await.unwrap();

        let statsig: Value =
            serde_json::from_str(&read_item(&path, STATSIG_BOOTSTRAP_KEY).await).unwrap();
        assert_eq!(statsig["user"]["userID"], LOCAL_CURSOR_SUBJECT);
        assert_eq!(statsig["feature_gates"]["meta_mcp_tool"]["value"], true);
    }

    #[tokio::test]
    async fn malformed_statsig_cache_does_not_abort_model_sync() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.vscdb");
        seed(
            &path,
            json!({
                "availableDefaultModels2": [],
                "aiSettings": {},
            }),
        )
        .await;
        seed_item(&path, ACCESS_TOKEN_KEY, "not-a-jwt").await;
        seed_item(&path, STATSIG_BOOTSTRAP_KEY, "{broken-json").await;

        let result = sync_at(&path, &[model()]).await.unwrap();
        assert_eq!(result.model_ids, vec!["local-model"]);
    }

    #[tokio::test]
    async fn pins_backend_url_without_touching_official_credentials() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.vscdb");
        seed(
            &path,
            json!({
                "availableDefaultModels2": [],
                "aiSettings": {},
                "cursorCreds": {
                    "backendUrl": "https://api2.cursor.sh",
                    "credentialsDisplayName": "Prod",
                    "agentBackendUrlNonPrivacy": { "default": "https://api2.cursor.sh" },
                    "agentBackendUrlPrivacy": { "default": "https://agent.api5.cursor.sh" },
                    "websiteUrl": "https://cursor.com"
                }
            }),
        )
        .await;

        sync_at_with_service(&path, &[model()], Some("http://127.0.0.1:59112"))
            .await
            .unwrap();

        let state = read(&path).await;
        assert_eq!(state["cursorCreds"]["backendUrl"], "http://127.0.0.1:59112");
        assert_eq!(state["cursorCreds"]["credentialsDisplayName"], "Prod");
        assert_eq!(
            state["cursorCreds"]["agentBackendUrlNonPrivacy"]["default"],
            "https://api2.cursor.sh"
        );
        assert_eq!(
            state["cursorCreds"]["agentBackendUrlPrivacy"]["default"],
            "https://agent.api5.cursor.sh"
        );
        assert_eq!(state["cursorCreds"]["websiteUrl"], "https://cursor.com");
    }

    #[tokio::test]
    async fn pins_agent_urls_in_the_persisted_server_config() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.vscdb");
        seed(
            &path,
            json!({ "availableDefaultModels2": [], "aiSettings": {} }),
        )
        .await;
        seed_item(
            &path,
            CURSOR_SERVER_CONFIG_KEY,
            &json!({
                "agentUrlConfig": {
                    "agentUrl": "https://agentn.global.api5.cursor.sh",
                    "agentnUrl": "https://agentn.global.api5.cursor.sh",
                    "localLoopInferenceUrl": "https://agentn.global.api5.cursor.sh"
                }
            })
            .to_string(),
        )
        .await;

        sync_at_with_service(&path, &[model()], Some("http://127.0.0.1:59112"))
            .await
            .unwrap();

        let config: Value =
            serde_json::from_str(&read_item(&path, CURSOR_SERVER_CONFIG_KEY).await).unwrap();
        assert_eq!(
            config["agentUrlConfig"]["agentnUrl"],
            "http://127.0.0.1:59112"
        );
        assert_eq!(
            config["agentUrlConfig"]["agentUrl"],
            "http://127.0.0.1:59112"
        );
        assert_eq!(config["agentUrlConfig"]["localLoopInferenceUrl"], "");
    }

    #[tokio::test]
    async fn malformed_state_is_left_untouched() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.vscdb");
        seed_item(&path, APP_USER_KEY, "{not-json").await;

        assert!(sync_at(&path, &[model()]).await.is_err());
        assert!(!backup_path(&path).exists());
    }

    #[tokio::test]
    async fn missing_state_key_is_a_noop() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.vscdb");
        create_empty_db(&path).await;

        sync_at(&path, &[model()]).await.unwrap();
        assert!(!backup_path(&path).exists());
    }

    #[tokio::test]
    async fn repairs_composers_and_syncs_all_caches_in_one_transaction_and_one_backup() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.vscdb");
        let service_url = "http://127.0.0.1:59112";
        seed(
            &path,
            json!({
                "availableDefaultModels2": [],
                "aiSettings": {},
                "cursorCreds": { "backendUrl": "https://api2.cursor.sh" },
            }),
        )
        .await;
        seed_item(
            &path,
            CURSOR_SERVER_CONFIG_KEY,
            &json!({
                "agentUrlConfig": {
                    "agentUrl": "https://agentn.global.api5.cursor.sh",
                    "agentnUrl": "https://agentn.global.api5.cursor.sh",
                    "localLoopInferenceUrl": "https://agentn.global.api5.cursor.sh",
                }
            })
            .to_string(),
        )
        .await;
        seed_cursor_disk_kv(
            &path,
            &[(
                "composerData:finished",
                r#"{"status":"completed","chatGenerationUUID":"run-1"}"#,
            )],
        )
        .await;

        sync_at_with_service(&path, &[model()], Some(service_url))
            .await
            .unwrap();

        let composer: Value =
            serde_json::from_str(&read_cursor_disk_kv(&path, "composerData:finished").await)
                .unwrap();
        assert!(composer.get("chatGenerationUUID").is_none());
        assert!(backup_path(&path).exists());
        assert!(!path
            .with_extension("vscdb.cursor-byok.composer.bak")
            .exists());

        // Deleting the backup and syncing again must be a clean no-op.
        std::fs::remove_file(backup_path(&path)).unwrap();
        sync_at_with_service(&path, &[model()], Some(service_url))
            .await
            .unwrap();
        assert!(!backup_path(&path).exists());
    }
}
