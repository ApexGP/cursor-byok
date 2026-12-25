//! Pure planner for Cursor's persisted Statsig bootstrap cache.

use serde_json::Value;

use crate::{
    cursor::services::{analytics, auth::jwt_subject},
    Error, Result,
};

/// Computes a patched `workbench.experiments.statsigBootstrap` JSON payload
/// when the persisted cache is missing, has an outdated local user subject, or
/// lacks the required local feature gates.
///
/// Returns `Ok(None)` when the persisted cache is already semantically current
/// so callers avoid redundant database writes and backups.
pub(crate) fn plan_statsig_patch(
    existing: Option<&str>,
    access_token: Option<&str>,
    fallback_subject: &str,
) -> Result<Option<String>> {
    let auth_subject = access_token.and_then(jwt_subject);
    let effective_subject = auth_subject.as_deref().or_else(|| {
        let trimmed = fallback_subject.trim();
        (!trimmed.is_empty()).then_some(trimmed)
    });

    match existing {
        None => {
            let root = analytics::local_statsig_bootstrap(effective_subject)?;
            Ok(Some(serde_json::to_string(&root)?))
        }
        Some(text) => {
            let original: Value = serde_json::from_str(text)
                .map_err(|error| Error::Config(format!("parse Cursor Statsig cache: {error}")))?;
            let mut patched = original.clone();
            analytics::reconcile_local_statsig_user(&mut patched, effective_subject);
            analytics::patch_statsig_gates(&mut patched)?;
            if statsig_semantically_equal(&original, &patched) {
                return Ok(None);
            }
            Ok(Some(serde_json::to_string(&patched)?))
        }
    }
}

/// Compares two Statsig bootstrap JSON payloads while ignoring the volatile
/// top-level `time` timestamp bumped by `patch_statsig_gates`.
fn statsig_semantically_equal(before: &Value, after: &Value) -> bool {
    let (Some(before_obj), Some(after_obj)) = (before.as_object(), after.as_object()) else {
        return before == after;
    };
    let after_matches = after_obj
        .iter()
        .filter(|(key, _)| key.as_str() != "time")
        .all(|(key, value)| before_obj.get(key) == Some(value));
    let before_matches = before_obj
        .keys()
        .filter(|key| key.as_str() != "time")
        .all(|key| after_obj.contains_key(key));
    after_matches && before_matches
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::cursor::services::auth::LOCAL_CURSOR_SUBJECT;

    #[test]
    fn seeds_missing_cache_and_skips_when_already_current() {
        let seeded = plan_statsig_patch(None, None, LOCAL_CURSOR_SUBJECT)
            .unwrap()
            .expect("missing cache should be seeded");
        let parsed: Value = serde_json::from_str(&seeded).unwrap();
        assert_eq!(parsed["user"]["userID"], LOCAL_CURSOR_SUBJECT);
        assert_eq!(parsed["feature_gates"]["cursor_agent_host"]["value"], false);

        // Re-running with the freshly seeded payload produces no change even if
        // `time` differs.
        let mut older = parsed;
        older["time"] = json!(1_u64);
        assert_eq!(
            plan_statsig_patch(Some(&older.to_string()), None, LOCAL_CURSOR_SUBJECT).unwrap(),
            None
        );
    }

    #[test]
    fn rejects_malformed_json_payloads() {
        assert!(plan_statsig_patch(Some("{broken-json"), None, LOCAL_CURSOR_SUBJECT).is_err());
    }
}
