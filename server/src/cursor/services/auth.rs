//! Decouples Cursor authorization inspection from local desktop account state.
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};

/// Subject (`sub` / `auth_id`) assigned to the synthetic local Cursor account.
pub const LOCAL_CURSOR_SUBJECT: &str = "cursor-local-user";

/// Classification of an HTTP `Authorization` header arriving on Cursor RPCs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorAuthToken<'a> {
    /// Synthetic local account token injected by `local_app`.
    Local,
    /// Non-empty Bearer token issued by official Cursor authentication.
    Official(&'a str),
    /// Missing, malformed, or non-Bearer authorization header.
    Anonymous,
}

/// Inspects `Authorization` headers without coupling `cursor::services` to
/// `local_app`.
pub trait CursorAuthInspector: Send + Sync {
    fn classify_authorization<'a>(&self, authorization: Option<&'a str>) -> CursorAuthToken<'a>;

    fn authorization_subject(&self, authorization: Option<&str>) -> Option<String> {
        authorization.and_then(bearer_token).and_then(jwt_subject)
    }

    fn local_subject(&self) -> &str {
        LOCAL_CURSOR_SUBJECT
    }

    fn is_local_authorization(&self, authorization: Option<&str>) -> bool {
        matches!(
            self.classify_authorization(authorization),
            CursorAuthToken::Local
        )
    }
}

/// Default inspector used when no `local_app` integration is attached: every
/// non-empty Bearer token is treated as `Official`.
#[derive(Clone, Copy, Debug, Default)]
pub struct DefaultCursorAuthInspector;

impl CursorAuthInspector for DefaultCursorAuthInspector {
    fn classify_authorization<'a>(&self, authorization: Option<&'a str>) -> CursorAuthToken<'a> {
        match authorization.and_then(bearer_token) {
            Some(token) => CursorAuthToken::Official(token),
            None => CursorAuthToken::Anonymous,
        }
    }
}

/// Extracts a non-empty Bearer token from an `Authorization` header value.
pub fn bearer_token(authorization: &str) -> Option<&str> {
    let (scheme, token) = authorization.trim().split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let token = token.trim();
    (!token.is_empty()).then_some(token)
}

/// Extracts the JWT `sub` claim without verifying the signature, matching how
/// Cursor's `getAuthIdFromToken` derives the Statsig `userID`. The subject is a
/// cache key for bootstrap data, not an authorization decision.
pub fn jwt_subject(token: &str) -> Option<String> {
    let mut parts = token.split('.');
    let _header = parts.next()?;
    let payload = parts.next()?.trim_end_matches('=');
    let _signature = parts.next()?;
    if parts.next().is_some() || payload.is_empty() {
        return None;
    }
    let decoded = URL_SAFE_NO_PAD.decode(payload).ok()?;
    let value: serde_json::Value = serde_json::from_slice(&decoded).ok()?;
    value
        .get("sub")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|subject| !subject.is_empty())
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[test]
    fn default_inspector_classifies_bearer_as_official_and_others_as_anonymous() {
        let inspector: Arc<dyn CursorAuthInspector> = Arc::new(DefaultCursorAuthInspector);

        assert_eq!(inspector.local_subject(), LOCAL_CURSOR_SUBJECT);
        assert_eq!(
            inspector.classify_authorization(Some("Bearer official-token")),
            CursorAuthToken::Official("official-token")
        );
        assert_eq!(
            inspector.classify_authorization(Some("bearer   padded-token  ")),
            CursorAuthToken::Official("padded-token")
        );
        assert!(!inspector.is_local_authorization(Some("Bearer official-token")));

        for anonymous in [
            None,
            Some(""),
            Some("Bearer "),
            Some("Basic abc"),
            Some("raw"),
        ] {
            assert_eq!(
                inspector.classify_authorization(anonymous),
                CursorAuthToken::Anonymous,
                "authorization={anonymous:?}"
            );
            assert!(!inspector.is_local_authorization(anonymous));
        }
    }

    #[test]
    fn extracts_jwt_subject_and_rejects_malformed_tokens() {
        let inspector = DefaultCursorAuthInspector;
        let payload = URL_SAFE_NO_PAD.encode(br#"{"sub":"auth0|user_123"}"#);
        let token = format!("eyJ0eXAiOiJKV1QifQ.{payload}.sig");
        assert_eq!(
            inspector
                .authorization_subject(Some(&format!("Bearer {token}")))
                .as_deref(),
            Some("auth0|user_123")
        );
        assert_eq!(
            inspector
                .authorization_subject(Some(&format!("bearer {token}")))
                .as_deref(),
            Some("auth0|user_123")
        );

        let padded = format!("{}=", URL_SAFE_NO_PAD.encode(br#"{"sub":"auth0|padded"}"#));
        assert_eq!(
            jwt_subject(&format!("hdr.{padded}.sig")).as_deref(),
            Some("auth0|padded")
        );

        let blank_sub = URL_SAFE_NO_PAD.encode(br#"{"sub":"   "}"#);
        let numeric_sub = URL_SAFE_NO_PAD.encode(br#"{"sub":42}"#);
        let not_object = URL_SAFE_NO_PAD.encode(br#"["sub"]"#);
        let not_json = URL_SAFE_NO_PAD.encode(b"{bad-json");
        for malformed in [
            "",
            "not-a-jwt",
            "only.two",
            "too.many.dots.here",
            "hdr.!!!not-base64!!!.sig",
            &format!("hdr.{blank_sub}.sig"),
            &format!("hdr.{numeric_sub}.sig"),
            &format!("hdr.{not_object}.sig"),
            &format!("hdr.{not_json}.sig"),
        ] {
            assert_eq!(jwt_subject(malformed), None, "token={malformed:?}");
        }
        assert_eq!(inspector.authorization_subject(Some(&token)), None);
        assert_eq!(
            inspector.authorization_subject(Some(&format!("Basic {token}"))),
            None
        );
    }
}
