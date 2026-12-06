//! Defines the stable diagnostic error-code registry and severity levels.
//!
//! Codes are part of the public contract: once released, a code must never be
//! reused or given a different meaning.

use serde::{Deserialize, Serialize};

/// Stable diagnostic error codes emitted at terminal failure boundaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticCode {
    AppStartup,
    AppPanic,
    Database,
    CursorProcess,
    CursorState,
    Sync,
    SyncVerify,
    Run,
    RunSse,
    ProviderRetry,
    ProviderIdle,
    ToolRound,
    UiBoundary,
    UiUnhandled,
    Update,
}

impl DiagnosticCode {
    /// Whether this code is emitted by the renderer rather than the agent.
    pub fn is_ui(self) -> bool {
        matches!(self, Self::UiBoundary | Self::UiUnhandled)
    }

    /// Returns the stable `CB-<AREA>-<NNN>` identifier.
    ///
    /// Codes are append-only: never change or reuse an existing mapping.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AppStartup => "CB-APP-001",
            Self::AppPanic => "CB-APP-002",
            Self::Database => "CB-DB-001",
            Self::CursorProcess => "CB-CURSOR-001",
            Self::CursorState => "CB-CURSOR-002",
            Self::Sync => "CB-SYNC-001",
            Self::SyncVerify => "CB-SYNC-002",
            Self::Run => "CB-RUN-001",
            Self::RunSse => "CB-RUN-002",
            Self::ProviderRetry => "CB-PROVIDER-001",
            Self::ProviderIdle => "CB-PROVIDER-002",
            Self::ToolRound => "CB-TOOL-001",
            Self::UiBoundary => "CB-UI-001",
            Self::UiUnhandled => "CB-UI-002",
            Self::Update => "CB-UPDATE-001",
        }
    }

    /// Returns the default severity documented for this code.
    pub fn default_severity(self) -> Severity {
        match self {
            Self::AppStartup | Self::AppPanic => Severity::Fatal,
            Self::CursorState | Self::Update => Severity::Warning,
            Self::Database
            | Self::CursorProcess
            | Self::Sync
            | Self::SyncVerify
            | Self::Run
            | Self::RunSse
            | Self::ProviderRetry
            | Self::ProviderIdle
            | Self::ToolRound
            | Self::UiBoundary
            | Self::UiUnhandled => Severity::Error,
        }
    }
}

/// Chromium and WebView2 surface ResizeObserver reflow warnings as window
/// errors even though the engine retries on the next frame. They are layout
/// noise, not actionable failures.
pub fn is_ignorable_renderer_error(message: &str) -> bool {
    message.to_ascii_lowercase().contains("resizeobserver loop")
}

/// Extracts `(provider_type, http_status)` from provider error messages emitted
/// by `provider/attempt.rs` (for example `OpenAI Responses 403 Forbidden: ...`).
pub fn parse_provider_error_details(message: &str) -> (Option<&'static str>, Option<u16>) {
    let trimmed = message.trim();
    let trimmed = trimmed
        .strip_prefix("Agent run failed:")
        .unwrap_or(trimmed)
        .trim();
    let trimmed = trimmed
        .strip_prefix("provider error:")
        .unwrap_or(trimmed)
        .trim();
    let (provider_type, rest) = if let Some(rest) = trimmed.strip_prefix("OpenAI Responses ") {
        (Some("openai-responses"), rest)
    } else if let Some(rest) = trimmed.strip_prefix("OpenAI Chat ") {
        (Some("openai-chat"), rest)
    } else if let Some(rest) = trimmed.strip_prefix("Anthropic ") {
        (Some("anthropic"), rest)
    } else {
        return (None, None);
    };
    let status = parse_leading_http_status(rest);
    (provider_type, status)
}

fn parse_leading_http_status(text: &str) -> Option<u16> {
    let bytes = text.as_bytes();
    if bytes.len() < 3 || !bytes[..3].iter().all(u8::is_ascii_digit) {
        return None;
    }
    if bytes.len() > 3 && !matches!(bytes[3], b' ' | b':' | b'\t' | b'\r' | b'\n') {
        return None;
    }
    let code = text[..3].parse::<u16>().ok()?;
    (100..=599).contains(&code).then_some(code)
}

/// Upstream credential, billing, permission, and rate-limit rejections belong
/// to the configured provider account/relay rather than `cursor-byok` itself.
/// Keep 400 (possible request projection bug) and 5xx/transport failures.
pub fn is_ignorable_provider_error(http_status: Option<u16>, message: &str) -> bool {
    let status = http_status.or_else(|| parse_provider_error_details(message).1);
    matches!(status, Some(401 | 402 | 403 | 429))
}

/// Severity assigned to a diagnostic event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Warning,
    Error,
    Fatal,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_codes_are_stable_and_unique() {
        let codes = [
            DiagnosticCode::AppStartup,
            DiagnosticCode::AppPanic,
            DiagnosticCode::Database,
            DiagnosticCode::CursorProcess,
            DiagnosticCode::CursorState,
            DiagnosticCode::Sync,
            DiagnosticCode::SyncVerify,
            DiagnosticCode::Run,
            DiagnosticCode::RunSse,
            DiagnosticCode::ProviderRetry,
            DiagnosticCode::ProviderIdle,
            DiagnosticCode::ToolRound,
            DiagnosticCode::UiBoundary,
            DiagnosticCode::UiUnhandled,
            DiagnosticCode::Update,
        ];
        let mut seen = std::collections::HashSet::new();
        for code in codes {
            assert!(seen.insert(code.as_str()));
        }
        assert_eq!(DiagnosticCode::Sync.as_str(), "CB-SYNC-001");
        assert_eq!(DiagnosticCode::Run.as_str(), "CB-RUN-001");
    }

    #[test]
    fn resize_observer_variants_are_ignorable() {
        assert!(is_ignorable_renderer_error(
            "ResizeObserver loop completed with undelivered notifications."
        ));
        assert!(is_ignorable_renderer_error(
            "resizeobserver loop limit exceeded"
        ));
        assert!(is_ignorable_renderer_error(
            "[WebView2] ResizeObserver loop completed with undelivered notifications."
        ));
        assert!(!is_ignorable_renderer_error(
            "Cannot read properties of undefined (reading 'x')"
        ));
    }

    #[test]
    fn default_severities_match_the_design_table() {
        assert_eq!(
            DiagnosticCode::AppStartup.default_severity(),
            Severity::Fatal
        );
        assert_eq!(DiagnosticCode::AppPanic.default_severity(), Severity::Fatal);
        assert_eq!(
            DiagnosticCode::CursorState.default_severity(),
            Severity::Warning
        );
        assert_eq!(DiagnosticCode::Update.default_severity(), Severity::Warning);
        assert_eq!(DiagnosticCode::Sync.default_severity(), Severity::Error);
        assert_eq!(DiagnosticCode::Run.default_severity(), Severity::Error);
    }

    #[test]
    fn parses_provider_type_and_http_status_from_provider_messages() {
        assert_eq!(
            parse_provider_error_details(
                "OpenAI Responses 403 Forbidden: {\"error\":{\"message\":\"AWS Quick\"}}"
            ),
            (Some("openai-responses"), Some(403))
        );
        assert_eq!(
            parse_provider_error_details(
                "Agent run failed: OpenAI Chat 429 Too Many Requests: slow down"
            ),
            (Some("openai-chat"), Some(429))
        );
        assert_eq!(
            parse_provider_error_details("provider error: Anthropic 401 Unauthorized: invalid key"),
            (Some("anthropic"), Some(401))
        );
        assert_eq!(
            parse_provider_error_details(
                "OpenAI Responses stream ended without response.completed"
            ),
            (Some("openai-responses"), None)
        );
        assert_eq!(
            parse_provider_error_details("unknown model: foo"),
            (None, None)
        );
    }

    #[test]
    fn ignores_upstream_auth_billing_permission_and_rate_limit_errors_only() {
        assert!(is_ignorable_provider_error(
            None,
            "OpenAI Responses 403 Forbidden: upstream denied"
        ));
        assert!(is_ignorable_provider_error(
            None,
            "Anthropic 401 Unauthorized: bad api key"
        ));
        assert!(is_ignorable_provider_error(
            None,
            "OpenAI Chat 402 Payment Required: insufficient balance"
        ));
        assert!(is_ignorable_provider_error(
            None,
            "OpenAI Responses 429 Too Many Requests: quota exceeded"
        ));
        assert!(is_ignorable_provider_error(Some(403), "custom message"));

        // 400 may indicate a local request-projection bug; 5xx/stream errors stay actionable.
        assert!(!is_ignorable_provider_error(
            None,
            "OpenAI Responses 400 Bad Request: invalid tool schema"
        ));
        assert!(!is_ignorable_provider_error(
            None,
            "Anthropic 500 Internal Server Error: boom"
        ));
        assert!(!is_ignorable_provider_error(
            None,
            "OpenAI Responses stream ended without response.completed"
        ));
    }
}
