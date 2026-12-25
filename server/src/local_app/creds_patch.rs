//! Pure patcher for Cursor's persisted `cursorCreds.backendUrl` field.

use serde_json::{json, Map, Value};

/// Pins `cursorCreds.backendUrl` inside Cursor's `applicationUser` object to
/// `service_url`. Returns `true` if `root` was modified.
///
/// Cursor's extension-host transport bypasses `http.proxy`. With HTTP/2
/// disabled it selects `cursorCreds.backendUrl` for Run/Bidi, so pinning that
/// URL serves as a fallback for an already-running instance while preserving
/// official account labels and agent URLs.
pub(crate) fn patch_cursor_creds(root: &mut Map<String, Value>, service_url: &str) -> bool {
    let Some(creds) = root
        .entry("cursorCreds")
        .or_insert_with(|| json!({}))
        .as_object_mut()
    else {
        return false;
    };
    if creds.get("backendUrl").and_then(Value::as_str) == Some(service_url) {
        return false;
    }
    creds.insert("backendUrl".into(), service_url.into());
    tracing::info!(service_url, "pinned Cursor backendUrl to the local service");
    true
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn pins_backend_url_while_preserving_other_credential_fields() {
        let mut root = json!({
            "cursorCreds": {
                "backendUrl": "https://api2.cursor.sh",
                "credentialsDisplayName": "Prod",
                "websiteUrl": "https://cursor.com"
            }
        })
        .as_object()
        .cloned()
        .unwrap();

        assert!(patch_cursor_creds(&mut root, "http://127.0.0.1:59112"));
        assert_eq!(root["cursorCreds"]["backendUrl"], "http://127.0.0.1:59112");
        assert_eq!(root["cursorCreds"]["credentialsDisplayName"], "Prod");
        assert_eq!(root["cursorCreds"]["websiteUrl"], "https://cursor.com");

        // Second application with the same URL is a no-op.
        assert!(!patch_cursor_creds(&mut root, "http://127.0.0.1:59112"));
    }

    #[test]
    fn initializes_missing_creds_object_and_ignores_non_object_values() {
        let mut empty = Map::new();
        assert!(patch_cursor_creds(&mut empty, "http://127.0.0.1:59112"));
        assert_eq!(empty["cursorCreds"]["backendUrl"], "http://127.0.0.1:59112");

        let mut malformed = json!({ "cursorCreds": "not-an-object" })
            .as_object()
            .cloned()
            .unwrap();
        assert!(!patch_cursor_creds(
            &mut malformed,
            "http://127.0.0.1:59112"
        ));
        assert_eq!(malformed["cursorCreds"], "not-an-object");
    }
}
