//! Pure planner for Cursor's persisted `cursorai/serverConfig` cache.

use serde_json::Value;

use crate::{Error, Result};

/// Rewrites `agentUrlConfig` inside Cursor's persisted `cursorai/serverConfig`
/// payload so the agent host targets `service_url`.
///
/// Returns `Ok(None)` when the row is absent, lacks an `agentUrlConfig` object,
/// or already matches `service_url`.
pub(crate) fn plan_server_config_patch(
    existing: Option<&str>,
    service_url: &str,
) -> Result<Option<String>> {
    let Some(text) = existing else {
        return Ok(None);
    };
    let original: Value = serde_json::from_str(text)
        .map_err(|error| Error::Config(format!("parse Cursor server-config cache: {error}")))?;
    let mut root = original.clone();
    let Some(agent) = root
        .get_mut("agentUrlConfig")
        .and_then(Value::as_object_mut)
    else {
        return Ok(None);
    };
    agent.insert("agentUrl".into(), service_url.into());
    agent.insert("agentnUrl".into(), service_url.into());
    agent.insert("localLoopInferenceUrl".into(), "".into());
    if root == original {
        return Ok(None);
    }
    Ok(Some(serde_json::to_string(&root)?))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn patches_agent_urls_once_and_skips_unchanged_or_missing_rows() {
        assert_eq!(
            plan_server_config_patch(None, "http://127.0.0.1:59112").unwrap(),
            None
        );
        assert_eq!(
            plan_server_config_patch(Some("{}"), "http://127.0.0.1:59112").unwrap(),
            None
        );

        let initial = json!({
            "agentUrlConfig": {
                "agentUrl": "https://agentn.global.api5.cursor.sh",
                "agentnUrl": "https://agentn.global.api5.cursor.sh",
                "localLoopInferenceUrl": "https://agentn.global.api5.cursor.sh"
            },
            "other": true
        })
        .to_string();

        let patched = plan_server_config_patch(Some(&initial), "http://127.0.0.1:59112")
            .unwrap()
            .expect("config should be patched");
        let parsed: Value = serde_json::from_str(&patched).unwrap();
        assert_eq!(
            parsed["agentUrlConfig"]["agentUrl"],
            "http://127.0.0.1:59112"
        );
        assert_eq!(
            parsed["agentUrlConfig"]["agentnUrl"],
            "http://127.0.0.1:59112"
        );
        assert_eq!(parsed["agentUrlConfig"]["localLoopInferenceUrl"], "");
        assert_eq!(parsed["other"], true);

        assert_eq!(
            plan_server_config_patch(Some(&patched), "http://127.0.0.1:59112").unwrap(),
            None
        );
    }

    #[test]
    fn rejects_malformed_server_config_json() {
        assert!(plan_server_config_patch(Some("{broken"), "http://127.0.0.1:59112").is_err());
    }
}
