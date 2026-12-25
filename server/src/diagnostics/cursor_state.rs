//! Read-only, allowlisted extraction from Cursor's `state.vscdb`.

use std::{path::Path, time::Duration};

use serde::Serialize;
use serde_json::Value;

use crate::{
    diagnostics::redact::Redactor,
    local_app::state_db::{CursorStateDb, APP_USER_KEY},
    Result,
};

/// Arrays are capped to keep the report bounded.
const MAX_IDS: usize = 20;

/// Allowlisted Cursor model-selection state. Never contains credentials.
#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CursorStateEvidence {
    pub exists: bool,
    pub backup_age_ms: Option<i64>,
    pub catalog_ids: Vec<String>,
    pub synced_ids: Vec<String>,
    pub override_enabled: Vec<String>,
    pub override_disabled: Vec<String>,
    pub user_added_models: Vec<String>,
    pub truncated: bool,
    pub error: Option<String>,
}

pub async fn collect_cursor_state_evidence(path: &Path) -> Result<CursorStateEvidence> {
    let redactor = Redactor::new();
    let exists = tokio::fs::metadata(path)
        .await
        .map(|metadata| metadata.is_file())
        .unwrap_or(false);
    let mut evidence = CursorStateEvidence {
        exists,
        backup_age_ms: CursorStateDb::backup_age_ms(path).await,
        ..CursorStateEvidence::default()
    };
    if !evidence.exists {
        evidence.error = Some("state.vscdb not found".to_string());
        return Ok(evidence);
    }

    let mut db = match CursorStateDb::open_read_only(path, Duration::from_secs(1)).await {
        Ok(db) => db,
        Err(error) => {
            evidence.error = Some(redactor.redact(&error.to_string()));
            return Ok(evidence);
        }
    };

    let value = match db.get_item(APP_USER_KEY).await {
        Ok(value) => value,
        Err(error) => {
            evidence.error = Some(redactor.redact(&error.to_string()));
            return Ok(evidence);
        }
    };
    let Some(value) = value else {
        evidence.error = Some("applicationUser state not found".to_string());
        return Ok(evidence);
    };
    let Ok(root) = serde_json::from_str::<Value>(&value) else {
        evidence.error = Some("applicationUser state is not valid JSON".to_string());
        return Ok(evidence);
    };

    let mut truncated = false;
    evidence.catalog_ids = extract_names(
        root.get("availableDefaultModels2"),
        &redactor,
        &mut truncated,
    );
    evidence.synced_ids =
        extract_strings(root.get("cursorByokModelIds"), &redactor, &mut truncated);
    let ai_settings = root.get("aiSettings");
    evidence.override_enabled = extract_strings(
        ai_settings.and_then(|settings| settings.get("modelOverrideEnabled")),
        &redactor,
        &mut truncated,
    );
    evidence.override_disabled = extract_strings(
        ai_settings.and_then(|settings| settings.get("modelOverrideDisabled")),
        &redactor,
        &mut truncated,
    );
    evidence.user_added_models = extract_strings(
        ai_settings.and_then(|settings| settings.get("userAddedModels")),
        &redactor,
        &mut truncated,
    );
    evidence.truncated = truncated;
    Ok(evidence)
}

fn extract_names(value: Option<&Value>, redactor: &Redactor, truncated: &mut bool) -> Vec<String> {
    let Some(items) = value.and_then(Value::as_array) else {
        return Vec::new();
    };
    cap(
        items
            .iter()
            .filter_map(|item| item.get("name").and_then(Value::as_str))
            .map(|name| redactor.redact(name)),
        truncated,
    )
}

fn extract_strings(
    value: Option<&Value>,
    redactor: &Redactor,
    truncated: &mut bool,
) -> Vec<String> {
    let Some(items) = value.and_then(Value::as_array) else {
        return Vec::new();
    };
    cap(
        items
            .iter()
            .filter_map(Value::as_str)
            .map(|item| redactor.redact(item)),
        truncated,
    )
}

fn cap(values: impl Iterator<Item = String>, truncated: &mut bool) -> Vec<String> {
    let mut values = values.collect::<Vec<_>>();
    if values.len() > MAX_IDS {
        values.truncate(MAX_IDS);
        *truncated = true;
    }
    values
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::local_app::state_db::{ACCESS_TOKEN_KEY, BACKUP_EXTENSION};

    const SECRET: &str = "AUTH-SENTINEL";

    async fn seed_cursor_state(path: &Path) {
        let root = json!({
            "availableDefaultModels2": [
                { "name": "local-model" },
                { "name": "second-model" }
            ],
            "cursorByokModelIds": ["local-model"],
            "aiSettings": {
                "modelOverrideEnabled": ["local-model"],
                "modelOverrideDisabled": ["disabled-model"],
                "userAddedModels": ["user-model"]
            },
            "cursorCreds": { "accessToken": SECRET },
            "email": SECRET
        });
        let mut session = CursorStateDb::write_session(path, true).await.unwrap();
        session.stage_item_upsert(APP_USER_KEY, root.to_string());
        session.stage_item_upsert(ACCESS_TOKEN_KEY, SECRET.to_string());
        session.commit().await.unwrap();
    }

    #[tokio::test]
    async fn cursor_state_extracts_only_catalog_and_visibility_keys() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("state.vscdb");
        seed_cursor_state(&path).await;

        let evidence = collect_cursor_state_evidence(&path).await.unwrap();
        let json = serde_json::to_string(&evidence).unwrap();

        assert!(evidence.exists);
        assert_eq!(
            evidence.catalog_ids,
            vec!["local-model".to_string(), "second-model".to_string()]
        );
        assert_eq!(evidence.synced_ids, vec!["local-model".to_string()]);
        assert_eq!(evidence.override_enabled, vec!["local-model".to_string()]);
        assert_eq!(
            evidence.override_disabled,
            vec!["disabled-model".to_string()]
        );
        assert_eq!(evidence.user_added_models, vec!["user-model".to_string()]);
        assert!(evidence.error.is_none());
        assert!(json.contains("local-model"));
        for secret in [SECRET, "cursorCreds", "cursorAuth", "accessToken"] {
            assert!(!json.contains(secret), "leaked {secret}: {json}");
        }
    }

    #[tokio::test]
    async fn cursor_state_reports_backup_age_without_copying_the_database() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("state.vscdb");
        seed_cursor_state(&path).await;
        let backup = path.with_extension(BACKUP_EXTENSION);
        std::fs::write(&backup, b"backup").unwrap();

        let evidence = collect_cursor_state_evidence(&path).await.unwrap();

        assert!(evidence.backup_age_ms.is_some_and(|age| age >= 0));
    }

    #[tokio::test]
    async fn missing_cursor_state_is_structured_and_not_created() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("missing").join("state.vscdb");

        let evidence = collect_cursor_state_evidence(&path).await.unwrap();

        assert!(!evidence.exists);
        assert!(evidence.error.is_some());
        assert!(!path.exists(), "diagnostics must not create state.vscdb");
    }

    #[tokio::test]
    async fn cursor_state_caps_arrays_and_marks_truncation() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("state.vscdb");
        let ids = (0..25)
            .map(|index| format!("model-{index}"))
            .collect::<Vec<_>>();
        let root = json!({
            "availableDefaultModels2": ids.iter().map(|id| json!({ "name": id })).collect::<Vec<_>>(),
            "cursorByokModelIds": ids,
            "aiSettings": {
                "modelOverrideEnabled": [],
                "modelOverrideDisabled": [],
                "userAddedModels": []
            }
        });
        let mut session = CursorStateDb::write_session(&path, true).await.unwrap();
        session.stage_item_upsert(APP_USER_KEY, root.to_string());
        session.commit().await.unwrap();

        let evidence = collect_cursor_state_evidence(&path).await.unwrap();

        assert_eq!(evidence.catalog_ids.len(), 20);
        assert_eq!(evidence.synced_ids.len(), 20);
        assert!(evidence.truncated);
    }
}
