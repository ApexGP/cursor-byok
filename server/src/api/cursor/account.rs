//! HTTP handlers for Cursor account, usage, and Stripe profile endpoints.
use axum::{
    body::Body,
    extract::State,
    http::{header, HeaderValue, Request, Response},
};

use crate::{
    cursor::services::{account, auth::CursorAuthToken},
    Result,
};

use super::{http, state::CursorApiState};

pub async fn get_email(
    State(state): State<CursorApiState>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    local_or_forward(&state, request, account::local_email_proto).await
}

pub async fn get_user_meta(
    State(state): State<CursorApiState>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    local_or_forward(&state, request, account::local_user_meta_proto).await
}

pub async fn get_me(
    State(state): State<CursorApiState>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    local_or_forward(&state, request, account::local_me_proto).await
}

pub async fn get_teams(
    State(state): State<CursorApiState>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    local_or_forward(&state, request, account::local_teams_proto).await
}

pub async fn get_user_profile(
    State(state): State<CursorApiState>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    local_or_forward(&state, request, account::local_user_profile_proto).await
}

pub async fn current_period_usage(
    State(state): State<CursorApiState>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    local_or_confirmed_free_or_forward(&state, request, account::local_current_period_usage_proto)
        .await
}

pub async fn usage_limit_status(
    State(state): State<CursorApiState>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    local_or_confirmed_free_or_forward(&state, request, account::local_usage_limit_status_proto)
        .await
}

pub async fn stripe_profile(
    State(state): State<CursorApiState>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let origin = request.headers().get(header::ORIGIN).cloned();
    if state.is_local_auth(request.headers()) {
        http::consume_body(request, http::MAX_CONTROL_BODY_BYTES).await?;
        return local_stripe_profile(origin);
    }

    let request_headers = request.headers().clone();
    let upstream_response = match state.proxy.forward_buffered(request).await {
        Ok(response) => response,
        Err(error)
            if state
                .free_entitlements
                .is_confirmed_free(state.classify_auth(&request_headers)) =>
        {
            tracing::warn!(%error, "using cached Free entitlement after Stripe upstream failure");
            return local_stripe_profile(origin);
        }
        Err(error) => return Err(error),
    };
    let auth = state.classify_auth(&request_headers);
    if !upstream_response.status.is_success() {
        if account::should_fallback_to_cached_free(
            upstream_response.status.as_u16(),
            &state.free_entitlements,
            auth,
        ) {
            tracing::warn!(
                status = %upstream_response.status,
                "using cached Free entitlement after Stripe upstream failure"
            );
            return local_stripe_profile(origin);
        }
        return Ok(upstream_response.into_response());
    }

    let Some(membership_type) = account::extract_membership_type(&upstream_response.body) else {
        return Ok(upstream_response.into_response());
    };
    let observed = state
        .free_entitlements
        .observe_membership(auth, &membership_type);
    if observed && account::is_free_membership(&membership_type) {
        return local_stripe_profile(origin);
    }

    Ok(upstream_response.into_response())
}

fn local_stripe_profile(origin: Option<HeaderValue>) -> Result<Response<Body>> {
    let mut response = http::json_bytes(serde_json::to_vec(&account::local_ultra_profile())?);
    if let Some(origin) = origin {
        response
            .headers_mut()
            .insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
        response.headers_mut().insert(
            header::ACCESS_CONTROL_ALLOW_CREDENTIALS,
            HeaderValue::from_static("true"),
        );
        response
            .headers_mut()
            .insert(header::VARY, HeaderValue::from_static("Origin"));
    }
    Ok(response)
}

async fn local_or_confirmed_free_or_forward(
    state: &CursorApiState,
    request: Request<Body>,
    local: impl FnOnce() -> Vec<u8>,
) -> Result<Response<Body>> {
    let serve_local = {
        let auth = state.classify_auth(request.headers());
        matches!(auth, CursorAuthToken::Local) || state.free_entitlements.is_confirmed_free(auth)
    };
    if serve_local {
        http::consume_body(request, http::MAX_CONTROL_BODY_BYTES).await?;
        return Ok(http::proto_bytes(local()));
    }
    state.proxy.forward(request).await
}

async fn local_or_forward(
    state: &CursorApiState,
    request: Request<Body>,
    local: impl FnOnce() -> Vec<u8>,
) -> Result<Response<Body>> {
    if state.is_local_auth(request.headers()) {
        http::consume_body(request, http::MAX_CONTROL_BODY_BYTES).await?;
        return Ok(http::proto_bytes(local()));
    }
    state.proxy.forward(request).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_stripe_profile_allows_the_cursor_app_origin() {
        let origin = HeaderValue::from_static("vscode-file://vscode-app");
        let response = local_stripe_profile(Some(origin.clone())).unwrap();
        assert_eq!(
            response.headers().get(header::ACCESS_CONTROL_ALLOW_ORIGIN),
            Some(&origin)
        );
        assert_eq!(
            response
                .headers()
                .get(header::ACCESS_CONTROL_ALLOW_CREDENTIALS),
            Some(&HeaderValue::from_static("true"))
        );
        assert_eq!(
            response.headers().get(header::VARY),
            Some(&HeaderValue::from_static("Origin"))
        );
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE),
            Some(&HeaderValue::from_static("application/json"))
        );
    }
}
