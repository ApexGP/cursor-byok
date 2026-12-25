//! Integrates local Cursor account state and exposes `LocalCursorAuth` for
//! classifying Cursor authorization headers.

use std::path::Path;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde_json::json;

use crate::{
    cursor::services::auth::{
        bearer_token, CursorAuthInspector, CursorAuthToken, LOCAL_CURSOR_SUBJECT,
    },
    Result,
};

use super::{
    paths,
    state_db::{CursorStateDb, ACCESS_TOKEN_KEY},
};

const EMAIL: &str = "cursor@ai.com";
const SIGN_UP_TYPE: &str = "Google";
const MEMBERSHIP_TYPE: &str = "ultra";
const SUBSCRIPTION_STATUS: &str = "active";

/// `CursorAuthInspector` implementation recognizing the synthetic local Cursor
/// token injected into `state.vscdb`.
#[derive(Clone, Copy, Debug, Default)]
pub struct LocalCursorAuth;

impl LocalCursorAuth {
    #[cfg(test)]
    pub fn local_authorization_header() -> String {
        format!("Bearer {}", local_token().unwrap())
    }
}

impl CursorAuthInspector for LocalCursorAuth {
    fn classify_authorization<'a>(&self, authorization: Option<&'a str>) -> CursorAuthToken<'a> {
        let Some(token) = authorization.and_then(bearer_token) else {
            return CursorAuthToken::Anonymous;
        };
        if is_local_cursor_token(token) {
            CursorAuthToken::Local
        } else {
            CursorAuthToken::Official(token)
        }
    }
}

pub async fn inject_if_missing() -> Result<()> {
    inject_if_missing_at(&paths::state_db_path()?).await
}

pub(crate) async fn inject_if_missing_at(path: &Path) -> Result<()> {
    let mut session = CursorStateDb::write_session(path, true).await?;
    let token = local_token()?;
    if session
        .get_item(ACCESS_TOKEN_KEY)
        .await?
        .is_some_and(|value| !value.trim().is_empty() && value != token)
    {
        return Ok(());
    }

    let values = [
        (ACCESS_TOKEN_KEY, token.as_str()),
        ("cursorAuth/refreshToken", token.as_str()),
        ("cursorAuth/cachedEmail", EMAIL),
        ("cursorAuth/cachedSignUpType", SIGN_UP_TYPE),
        ("cursorAuth/stripeMembershipAuthId", LOCAL_CURSOR_SUBJECT),
        ("cursorAuth/stripeMembershipType", MEMBERSHIP_TYPE),
        ("cursorAuth/stripeSubscriptionStatus", SUBSCRIPTION_STATUS),
    ];
    for (key, expected) in values {
        if session.get_item(key).await?.as_deref() != Some(expected) {
            session.stage_item_upsert(key, expected);
        }
    }
    if session.commit().await? {
        tracing::info!(
            email = EMAIL,
            subject = LOCAL_CURSOR_SUBJECT,
            "injected local Cursor account"
        );
    }
    Ok(())
}

fn is_local_cursor_token(token: &str) -> bool {
    local_token().is_ok_and(|local| local == token)
}

pub(crate) fn local_token() -> Result<String> {
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"HS256","typ":"JWT"}"#);
    let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&json!({
        "sub": LOCAL_CURSOR_SUBJECT,
        "email": EMAIL,
        "type": "session",
        "iss": "cursor-client",
        "scope": "openid profile email",
        "exp": 4070908800_u64
    }))?);
    Ok(format!("{header}.{payload}.{LOCAL_CURSOR_SUBJECT}"))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::{
        super::state_db::{
            backup_path,
            test_helpers::{delete_item, read_item, seed_item},
        },
        *,
    };

    #[tokio::test]
    async fn reinjection_repairs_local_membership_cache() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.vscdb");
        inject_if_missing_at(&path).await.unwrap();

        seed_item(&path, "cursorAuth/stripeMembershipType", "free").await;
        delete_item(&path, "cursorAuth/stripeMembershipAuthId").await;

        inject_if_missing_at(&path).await.unwrap();

        assert_eq!(
            read_item(&path, "cursorAuth/stripeMembershipType").await,
            MEMBERSHIP_TYPE
        );
        assert_eq!(
            read_item(&path, "cursorAuth/stripeMembershipAuthId").await,
            LOCAL_CURSOR_SUBJECT
        );
        assert!(backup_path(&path).exists());

        // A clean repeat call skips both write and backup.
        std::fs::remove_file(backup_path(&path)).unwrap();
        inject_if_missing_at(&path).await.unwrap();
        assert!(!backup_path(&path).exists());
    }

    #[tokio::test]
    async fn preserves_existing_official_account_without_writing() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.vscdb");
        seed_item(&path, ACCESS_TOKEN_KEY, "official-access-token").await;

        inject_if_missing_at(&path).await.unwrap();

        assert_eq!(
            read_item(&path, ACCESS_TOKEN_KEY).await,
            "official-access-token"
        );
        assert!(!backup_path(&path).exists());
    }

    #[test]
    fn local_cursor_auth_classifies_local_official_and_anonymous_tokens() {
        let inspector: Arc<dyn CursorAuthInspector> = Arc::new(LocalCursorAuth);
        let token = local_token().unwrap();
        let bearer = LocalCursorAuth::local_authorization_header();

        assert_eq!(inspector.local_subject(), LOCAL_CURSOR_SUBJECT);
        assert_eq!(
            inspector.classify_authorization(Some(&bearer)),
            CursorAuthToken::Local
        );
        assert_eq!(
            inspector.classify_authorization(Some(&format!("bearer {token}"))),
            CursorAuthToken::Local
        );
        assert!(inspector.is_local_authorization(Some(&bearer)));
        assert_eq!(
            inspector.authorization_subject(Some(&bearer)).as_deref(),
            Some(LOCAL_CURSOR_SUBJECT)
        );

        assert_eq!(
            inspector.classify_authorization(Some("Bearer official-cursor-token")),
            CursorAuthToken::Official("official-cursor-token")
        );
        assert!(!inspector.is_local_authorization(Some("Bearer official-cursor-token")));
        assert_eq!(
            inspector.classify_authorization(Some(&token)),
            CursorAuthToken::Anonymous
        );
        assert_eq!(
            inspector.classify_authorization(Some("")),
            CursorAuthToken::Anonymous
        );
        assert_eq!(
            inspector.classify_authorization(None),
            CursorAuthToken::Anonymous
        );
    }
}
