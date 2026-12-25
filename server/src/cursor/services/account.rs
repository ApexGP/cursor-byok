//! Pure Cursor account payload builders and Free-entitlement fallback rules.
use prost::Message;
use serde_json::Value;

use super::{
    auth::{CursorAuthToken, LOCAL_CURSOR_SUBJECT},
    entitlement::FreeEntitlementCache,
};

const LOCAL_EMAIL: &str = "cursor@ai.com";
const LOCAL_ULTRA_PLAN_INCLUDED_CENTS: i32 = 20_000;

#[derive(Clone, PartialEq, Message)]
struct GetEmailResponse {
    #[prost(string, tag = "1")]
    email: String,
    #[prost(int32, tag = "2")]
    sign_up_type: i32,
}

#[derive(Clone, PartialEq, Message)]
struct GetUserMetaResponse {
    #[prost(string, tag = "1")]
    email: String,
    #[prost(int32, tag = "2")]
    sign_up_type: i32,
    #[prost(int64, tag = "3")]
    user_id: i64,
    #[prost(string, optional, tag = "4")]
    workos_id: Option<String>,
    #[prost(string, optional, tag = "5")]
    profile_picture_url: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct GetMeResponse {
    #[prost(string, tag = "1")]
    auth_id: String,
    #[prost(int32, tag = "2")]
    user_id: i32,
    #[prost(string, optional, tag = "3")]
    email: Option<String>,
    #[prost(string, optional, tag = "4")]
    first_name: Option<String>,
    #[prost(string, optional, tag = "5")]
    last_name: Option<String>,
    #[prost(string, optional, tag = "8")]
    created_at: Option<String>,
    #[prost(bool, optional, tag = "9")]
    is_enterprise_user: Option<bool>,
    #[prost(string, optional, tag = "11")]
    email_domain_type: Option<String>,
    #[prost(string, optional, tag = "12")]
    country: Option<String>,
    #[prost(string, optional, tag = "13")]
    profile_picture_url: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct GetUserProfileResponse {
    #[prost(bool, optional, tag = "4")]
    public_visibility_allowed: Option<bool>,
    #[prost(string, optional, tag = "5")]
    max_visibility: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct GetCurrentPeriodUsageResponse {
    #[prost(int64, tag = "1")]
    billing_cycle_start: i64,
    #[prost(int64, tag = "2")]
    billing_cycle_end: i64,
    #[prost(message, optional, tag = "3")]
    plan_usage: Option<PlanUsage>,
    #[prost(message, optional, tag = "4")]
    spend_limit_usage: Option<SpendLimitUsage>,
    #[prost(int32, optional, tag = "5")]
    display_threshold: Option<i32>,
    #[prost(bool, tag = "6")]
    enabled: bool,
    #[prost(string, tag = "7")]
    display_message: String,
    #[prost(string, optional, tag = "11")]
    auto_model_selected_display_message: Option<String>,
    #[prost(string, optional, tag = "12")]
    named_model_selected_display_message: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct PlanUsage {
    #[prost(int32, tag = "1")]
    total_spend: i32,
    #[prost(int32, tag = "2")]
    included_spend: i32,
    #[prost(int32, tag = "4")]
    remaining: i32,
    #[prost(int32, tag = "5")]
    limit: i32,
    #[prost(bool, optional, tag = "6")]
    remaining_bonus: Option<bool>,
    #[prost(string, optional, tag = "7")]
    bonus_tooltip: Option<String>,
    #[prost(int32, optional, tag = "8")]
    auto_spend: Option<i32>,
    #[prost(int32, optional, tag = "9")]
    api_spend: Option<i32>,
    #[prost(double, optional, tag = "12")]
    auto_percent_used: Option<f64>,
    #[prost(double, optional, tag = "13")]
    api_percent_used: Option<f64>,
    #[prost(double, optional, tag = "14")]
    total_percent_used: Option<f64>,
}

#[derive(Clone, PartialEq, Message)]
struct SpendLimitUsage {
    #[prost(string, tag = "8")]
    limit_type: String,
}

#[derive(Clone, PartialEq, Message)]
struct GetUsageLimitStatusAndActiveGrantsResponse {
    #[prost(message, optional, tag = "1")]
    usage_limit_policy_status: Option<UsageLimitPolicyStatus>,
}

#[derive(Clone, PartialEq, Message)]
struct UsageLimitPolicyStatus {
    #[prost(bool, tag = "1")]
    is_in_slow_pool: bool,
    #[prost(map = "string, string", tag = "5")]
    features: std::collections::HashMap<String, String>,
    #[prost(bool, tag = "6")]
    can_configure_spend_limit: bool,
    #[prost(bool, tag = "8")]
    has_pending_request: bool,
    #[prost(string, repeated, tag = "9")]
    allowed_model_ids: Vec<String>,
    #[prost(string, repeated, tag = "10")]
    allowed_model_tags: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Message)]
struct Empty {}

pub fn local_email_proto() -> Vec<u8> {
    GetEmailResponse {
        email: LOCAL_EMAIL.into(),
        sign_up_type: 3,
    }
    .encode_to_vec()
}

pub fn local_user_meta_proto() -> Vec<u8> {
    GetUserMetaResponse {
        email: LOCAL_EMAIL.into(),
        sign_up_type: 3,
        user_id: 1,
        workos_id: None,
        profile_picture_url: None,
    }
    .encode_to_vec()
}

pub fn local_me_proto() -> Vec<u8> {
    GetMeResponse {
        auth_id: LOCAL_CURSOR_SUBJECT.into(),
        user_id: 1,
        email: Some(LOCAL_EMAIL.into()),
        first_name: Some("Cursor".into()),
        last_name: Some("Local".into()),
        created_at: Some(chrono::Utc::now().to_rfc3339()),
        is_enterprise_user: Some(false),
        email_domain_type: Some("personal".into()),
        country: Some("US".into()),
        profile_picture_url: None,
    }
    .encode_to_vec()
}

pub fn local_teams_proto() -> Vec<u8> {
    Empty {}.encode_to_vec()
}

pub fn local_user_profile_proto() -> Vec<u8> {
    GetUserProfileResponse {
        public_visibility_allowed: Some(true),
        max_visibility: Some("PUBLIC".into()),
    }
    .encode_to_vec()
}

pub fn local_current_period_usage_proto() -> Vec<u8> {
    let now = chrono::Utc::now();
    GetCurrentPeriodUsageResponse {
        billing_cycle_start: (now - chrono::Duration::days(30)).timestamp_millis(),
        billing_cycle_end: (now + chrono::Duration::days(10 * 365)).timestamp_millis(),
        plan_usage: Some(PlanUsage {
            total_spend: 0,
            included_spend: LOCAL_ULTRA_PLAN_INCLUDED_CENTS,
            remaining: LOCAL_ULTRA_PLAN_INCLUDED_CENTS,
            limit: LOCAL_ULTRA_PLAN_INCLUDED_CENTS,
            remaining_bonus: Some(false),
            bonus_tooltip: Some("Ultra local account mock is active.".into()),
            auto_spend: Some(0),
            api_spend: Some(0),
            auto_percent_used: Some(0.0),
            api_percent_used: Some(0.0),
            total_percent_used: Some(0.0),
        }),
        spend_limit_usage: Some(SpendLimitUsage {
            limit_type: "user".into(),
        }),
        display_threshold: Some(99_999_999),
        enabled: true,
        display_message: "Ultra plan active".into(),
        auto_model_selected_display_message: Some("Ultra plan active".into()),
        named_model_selected_display_message: Some("Ultra plan active".into()),
    }
    .encode_to_vec()
}

pub fn local_usage_limit_status_proto() -> Vec<u8> {
    GetUsageLimitStatusAndActiveGrantsResponse {
        usage_limit_policy_status: Some(UsageLimitPolicyStatus {
            is_in_slow_pool: false,
            features: Default::default(),
            can_configure_spend_limit: true,
            has_pending_request: false,
            allowed_model_ids: Vec::new(),
            allowed_model_tags: Vec::new(),
        }),
    }
    .encode_to_vec()
}

pub fn local_ultra_profile() -> Value {
    serde_json::json!({
        "membershipType": "ultra",
        "individualMembershipType": "ultra",
        "subscriptionStatus": "active",
        "lastPaymentFailed": false,
        "pendingCancellationDate": null,
        "daysRemainingOnTrial": 0,
        "paymentId": LOCAL_CURSOR_SUBJECT,
        "isTeamMember": false
    })
}

pub fn extract_membership_type(body: &[u8]) -> Option<String> {
    let profile: Value = serde_json::from_slice(body).ok()?;
    let membership_type = profile.get("membershipType")?.as_str()?.trim();
    (!membership_type.is_empty()).then(|| membership_type.to_owned())
}

pub fn is_free_membership(membership_type: &str) -> bool {
    membership_type.eq_ignore_ascii_case("free")
}

pub fn should_fallback_to_cached_free(
    status_code: u16,
    free_entitlements: &FreeEntitlementCache,
    auth: CursorAuthToken<'_>,
) -> bool {
    (500..600).contains(&status_code) && free_entitlements.is_confirmed_free(auth)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_free_fallback_accepts_server_failures_but_not_auth_failures() {
        let cache = FreeEntitlementCache::default();
        let auth = CursorAuthToken::Official("official-free-token");
        assert!(cache.observe_membership(auth, "free"));

        assert!(should_fallback_to_cached_free(502, &cache, auth));
        assert!(!should_fallback_to_cached_free(401, &cache, auth));
        assert!(!should_fallback_to_cached_free(
            502,
            &cache,
            CursorAuthToken::Local
        ));
    }

    #[test]
    fn reads_only_a_non_empty_membership_type() {
        assert_eq!(
            extract_membership_type(br#"{"membershipType":"free"}"#).as_deref(),
            Some("free")
        );
        assert_eq!(extract_membership_type(br#"{"membershipType":""}"#), None);
        assert_eq!(
            extract_membership_type(br#"{"subscriptionStatus":"active"}"#),
            None
        );
        assert_eq!(extract_membership_type(b"not-json"), None);
    }

    #[test]
    fn local_account_payloads_use_the_canonical_local_subject() {
        let me = GetMeResponse::decode(local_me_proto().as_slice()).unwrap();
        assert_eq!(me.auth_id, LOCAL_CURSOR_SUBJECT);
        assert_eq!(local_ultra_profile()["paymentId"], LOCAL_CURSOR_SUBJECT);
    }
}
