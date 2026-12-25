//! Single source of truth for Cursor RPC routes, categories, and host matching.
use crate::store::TabMode;

/// Default official Cursor API upstream origin.
pub const CURSOR_UPSTREAM: &str = "https://api2.cursor.sh";
/// Internal header carrying the original HTTPS URL rewritten by the local MITM proxy.
pub const UPSTREAM_URL_HEADER: &str = "x-server-upstream-url";

/// Internal BYOK health probe (not a Cursor RPC route).
pub const HEALTHZ_PATH: &str = "/__byok-api__/healthz";

// Agent (2)
pub const RUN_SSE_PATH: &str = "/agent.v1.AgentService/RunSSE";
pub const BIDI_APPEND_PATH: &str = "/aiserver.v1.BidiService/BidiAppend";

// Compatibility (4)
pub const AVAILABLE_DOCS_PATH: &str = "/aiserver.v1.AiService/AvailableDocs";
pub const EFFECTIVE_USER_PLUGINS_PATH: &str =
    "/aiserver.v1.DashboardService/GetEffectiveUserPlugins";
pub const USER_PRIVACY_MODE_PATH: &str = "/aiserver.v1.DashboardService/GetUserPrivacyMode";
pub const UPDATE_CONVERSATION_METADATA_PATH: &str =
    "/agent.v1.AgentService/UpdateConversationMetadata";

// ServerConfig (2)
pub const AI_GET_SERVER_CONFIG_PATH: &str = "/aiserver.v1.AiService/GetServerConfig";
pub const SERVER_CONFIG_GET_SERVER_CONFIG_PATH: &str =
    "/aiserver.v1.ServerConfigService/GetServerConfig";

// ModelCatalog (10)
pub const AI_AVAILABLE_MODELS_PATH: &str = "/aiserver.v1.AiService/AvailableModels";
pub const AGENT_USABLE_MODELS_PATH: &str = "/agent.v1.AgentService/GetUsableModels";
pub const AI_USABLE_MODELS_PATH: &str = "/aiserver.v1.AiService/GetUsableModels";
pub const CPP_AVAILABLE_MODELS_PATH: &str = "/aiserver.v1.CppService/AvailableModels";
pub const MODEL_LABELS_PATH: &str = "/aiserver.v1.AiService/GetModelLabels";
pub const LAST_DEFAULT_MODEL_NUDGE_PATH: &str = "/aiserver.v1.AiService/GetLastDefaultModelNudge";
pub const AGENT_DEFAULT_MODEL_FOR_CLI_PATH: &str = "/agent.v1.AgentService/GetDefaultModelForCli";
pub const AI_DEFAULT_MODEL_FOR_CLI_PATH: &str = "/aiserver.v1.AiService/GetDefaultModelForCli";
pub const DEFAULT_MODEL_PATH: &str = "/aiserver.v1.AiService/GetDefaultModel";
pub const DEFAULT_MODEL_NUDGE_DATA_PATH: &str = "/aiserver.v1.AiService/GetDefaultModelNudgeData";

// CommitMessage (1)
pub const WRITE_GIT_COMMIT_MESSAGE_PATH: &str = "/aiserver.v1.AiService/WriteGitCommitMessage";

// Network (1)
pub const IS_CONNECTED_PATH: &str = "/aiserver.v1.NetworkService/IsConnected";

// Account (9)
pub const GET_EMAIL_PATH: &str = "/aiserver.v1.AuthService/GetEmail";
pub const GET_USER_META_PATH: &str = "/aiserver.v1.AuthService/GetUserMeta";
pub const GET_ME_PATH: &str = "/aiserver.v1.DashboardService/GetMe";
pub const GET_TEAMS_PATH: &str = "/aiserver.v1.DashboardService/GetTeams";
pub const GET_USER_PROFILE_PATH: &str = "/aiserver.v1.DashboardService/GetUserProfile";
pub const CURRENT_PERIOD_USAGE_PATH: &str = "/aiserver.v1.DashboardService/GetCurrentPeriodUsage";
pub const USAGE_LIMIT_STATUS_PATH: &str =
    "/aiserver.v1.DashboardService/GetUsageLimitStatusAndActiveGrants";
pub const FULL_STRIPE_PROFILE_PATH: &str = "/auth/full_stripe_profile";
pub const STRIPE_PROFILE_PATH: &str = "/auth/stripe_profile";

// Knowledge (4)
pub const KNOWLEDGE_BASE_ADD_PATH: &str = "/aiserver.v1.AiService/KnowledgeBaseAdd";
pub const KNOWLEDGE_BASE_LIST_PATH: &str = "/aiserver.v1.AiService/KnowledgeBaseList";
pub const KNOWLEDGE_BASE_UPDATE_PATH: &str = "/aiserver.v1.AiService/KnowledgeBaseUpdate";
pub const KNOWLEDGE_BASE_REMOVE_PATH: &str = "/aiserver.v1.AiService/KnowledgeBaseRemove";

// Analytics (1)
pub const BOOTSTRAP_STATSIG_PATH: &str = "/aiserver.v1.AnalyticsService/BootstrapStatsig";

// Tab (15)
pub const TAB_STREAM_CPP_PATH: &str = "/aiserver.v1.AiService/StreamCpp";
pub const TAB_STREAM_NEXT_CURSOR_PREDICTION_PATH: &str =
    "/aiserver.v1.AiService/StreamNextCursorPrediction";
pub const TAB_GET_CPP_EDIT_CLASSIFICATION_PATH: &str =
    "/aiserver.v1.AiService/GetCppEditClassification";
pub const TAB_REFRESH_TAB_CONTEXT_PATH: &str = "/aiserver.v1.AiService/RefreshTabContext";
pub const TAB_CPP_CONFIG_PATH: &str = "/aiserver.v1.AiService/CppConfig";
pub const TAB_CPP_EDIT_HISTORY_STATUS_PATH: &str = "/aiserver.v1.AiService/CppEditHistoryStatus";
pub const TAB_CPP_APPEND_PATH: &str = "/aiserver.v1.AiService/CppAppend";
pub const TAB_CPP_EDIT_HISTORY_APPEND_PATH: &str = "/aiserver.v1.AiService/CppEditHistoryAppend";
pub const TAB_REPORT_AI_CODE_CHANGE_METRICS_PATH: &str =
    "/aiserver.v1.AiService/ReportAiCodeChangeMetrics";
pub const TAB_WRITE_GIT_BRANCH_NAME_PATH: &str = "/aiserver.v1.AiService/WriteGitBranchName";
pub const TAB_RECORD_CPP_FATE_PATH: &str = "/aiserver.v1.CppService/RecordCppFate";
pub const TAB_FS_SYNC_FILE_PATH: &str = "/aiserver.v1.FileSyncService/FSSyncFile";
pub const TAB_FS_IS_ENABLED_FOR_USER_PATH: &str = "/aiserver.v1.FileSyncService/FSIsEnabledForUser";
pub const TAB_FS_CONFIG_PATH: &str = "/aiserver.v1.FileSyncService/FSConfig";
pub const TAB_FS_UPLOAD_FILE_PATH: &str = "/aiserver.v1.FileSyncService/FSUploadFile";

pub const TAB_PATHS: [&str; 15] = [
    TAB_STREAM_CPP_PATH,
    TAB_STREAM_NEXT_CURSOR_PREDICTION_PATH,
    TAB_GET_CPP_EDIT_CLASSIFICATION_PATH,
    TAB_REFRESH_TAB_CONTEXT_PATH,
    TAB_CPP_CONFIG_PATH,
    TAB_CPP_EDIT_HISTORY_STATUS_PATH,
    TAB_CPP_APPEND_PATH,
    TAB_CPP_EDIT_HISTORY_APPEND_PATH,
    TAB_REPORT_AI_CODE_CHANGE_METRICS_PATH,
    TAB_WRITE_GIT_BRANCH_NAME_PATH,
    TAB_RECORD_CPP_FATE_PATH,
    TAB_FS_SYNC_FILE_PATH,
    TAB_FS_IS_ENABLED_FOR_USER_PATH,
    TAB_FS_CONFIG_PATH,
    TAB_FS_UPLOAD_FILE_PATH,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RouteCategory {
    Agent,
    Compatibility,
    ServerConfig,
    ModelCatalog,
    CommitMessage,
    Network,
    Account,
    Knowledge,
    Analytics,
    Tab,
}

/// Classifies all 49 locally handled Cursor RPC paths. Returns `None` for
/// unregistered paths (forwarded through the local fallback proxy) and internal
/// probes like `HEALTHZ_PATH`.
pub fn classify(path: &str) -> Option<RouteCategory> {
    match path {
        RUN_SSE_PATH | BIDI_APPEND_PATH => Some(RouteCategory::Agent),
        AVAILABLE_DOCS_PATH
        | EFFECTIVE_USER_PLUGINS_PATH
        | USER_PRIVACY_MODE_PATH
        | UPDATE_CONVERSATION_METADATA_PATH => Some(RouteCategory::Compatibility),
        AI_GET_SERVER_CONFIG_PATH | SERVER_CONFIG_GET_SERVER_CONFIG_PATH => {
            Some(RouteCategory::ServerConfig)
        }
        AI_AVAILABLE_MODELS_PATH
        | AGENT_USABLE_MODELS_PATH
        | AI_USABLE_MODELS_PATH
        | CPP_AVAILABLE_MODELS_PATH
        | MODEL_LABELS_PATH
        | LAST_DEFAULT_MODEL_NUDGE_PATH
        | AGENT_DEFAULT_MODEL_FOR_CLI_PATH
        | AI_DEFAULT_MODEL_FOR_CLI_PATH
        | DEFAULT_MODEL_PATH
        | DEFAULT_MODEL_NUDGE_DATA_PATH => Some(RouteCategory::ModelCatalog),
        WRITE_GIT_COMMIT_MESSAGE_PATH => Some(RouteCategory::CommitMessage),
        IS_CONNECTED_PATH => Some(RouteCategory::Network),
        GET_EMAIL_PATH
        | GET_USER_META_PATH
        | GET_ME_PATH
        | GET_TEAMS_PATH
        | GET_USER_PROFILE_PATH
        | CURRENT_PERIOD_USAGE_PATH
        | USAGE_LIMIT_STATUS_PATH
        | FULL_STRIPE_PROFILE_PATH
        | STRIPE_PROFILE_PATH => Some(RouteCategory::Account),
        KNOWLEDGE_BASE_ADD_PATH
        | KNOWLEDGE_BASE_LIST_PATH
        | KNOWLEDGE_BASE_UPDATE_PATH
        | KNOWLEDGE_BASE_REMOVE_PATH => Some(RouteCategory::Knowledge),
        BOOTSTRAP_STATSIG_PATH => Some(RouteCategory::Analytics),
        TAB_STREAM_CPP_PATH
        | TAB_STREAM_NEXT_CURSOR_PREDICTION_PATH
        | TAB_GET_CPP_EDIT_CLASSIFICATION_PATH
        | TAB_REFRESH_TAB_CONTEXT_PATH
        | TAB_CPP_CONFIG_PATH
        | TAB_CPP_EDIT_HISTORY_STATUS_PATH
        | TAB_CPP_APPEND_PATH
        | TAB_CPP_EDIT_HISTORY_APPEND_PATH
        | TAB_REPORT_AI_CODE_CHANGE_METRICS_PATH
        | TAB_WRITE_GIT_BRANCH_NAME_PATH
        | TAB_RECORD_CPP_FATE_PATH
        | TAB_FS_SYNC_FILE_PATH
        | TAB_FS_IS_ENABLED_FOR_USER_PATH
        | TAB_FS_CONFIG_PATH
        | TAB_FS_UPLOAD_FILE_PATH => Some(RouteCategory::Tab),
        _ => None,
    }
}

/// Returns whether `path` is handled by a dedicated local Cursor service
/// handler (including all 15 Tab paths).
pub fn is_handled_locally(path: &str) -> bool {
    classify(path).is_some()
}

/// Returns whether the local MITM proxy should rewrite a request on a managed
/// host to the local backend server.
///
/// Only Tab RPCs bypass the local backend when `TabMode::Direct` is selected.
/// All other handled RPCs (including ModelCatalog) and unregistered paths stay
/// routed through the local backend so handled paths run locally and
/// unregistered paths (e.g. `marketplace.cursorapi.com` or new Cursor RPCs)
/// still traverse the configured outbound proxy.
pub fn should_route_locally(path: &str, tab_mode: TabMode) -> bool {
    !matches!(
        (classify(path), tab_mode),
        (Some(RouteCategory::Tab), TabMode::Direct)
    )
}

/// Returns whether `host` belongs to a Cursor-managed domain (`cursor.sh`,
/// `*.cursor.sh`, `cursorapi.com`, `*.cursorapi.com`), ignoring case, trailing
/// root dots, and an optional `:port` suffix.
pub fn is_managed_host(host: &str) -> bool {
    let host = strip_port(host).trim_end_matches('.').to_ascii_lowercase();
    if !is_valid_hostname(&host) {
        return false;
    }
    matches_domain(&host, "cursor.sh") || matches_domain(&host, "cursorapi.com")
}

fn strip_port(host: &str) -> &str {
    if host.starts_with('[') {
        return host;
    }
    match host.rsplit_once(':') {
        Some((name, port)) if !port.is_empty() && port.parse::<u16>().is_ok() => name,
        _ => host,
    }
}

fn is_valid_hostname(host: &str) -> bool {
    !host.is_empty()
        && !host.starts_with('.')
        && !host.contains("..")
        && host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.'))
}

fn matches_domain(host: &str, domain: &str) -> bool {
    host == domain
        || host
            .strip_suffix(domain)
            .and_then(|prefix| prefix.strip_suffix('.'))
            .is_some_and(|label| !label.is_empty())
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    const ALL_ROUTES: [(&str, RouteCategory); 49] = [
        // Agent (2)
        (RUN_SSE_PATH, RouteCategory::Agent),
        (BIDI_APPEND_PATH, RouteCategory::Agent),
        // Compatibility (4)
        (AVAILABLE_DOCS_PATH, RouteCategory::Compatibility),
        (EFFECTIVE_USER_PLUGINS_PATH, RouteCategory::Compatibility),
        (USER_PRIVACY_MODE_PATH, RouteCategory::Compatibility),
        (
            UPDATE_CONVERSATION_METADATA_PATH,
            RouteCategory::Compatibility,
        ),
        // ServerConfig (2)
        (AI_GET_SERVER_CONFIG_PATH, RouteCategory::ServerConfig),
        (
            SERVER_CONFIG_GET_SERVER_CONFIG_PATH,
            RouteCategory::ServerConfig,
        ),
        // ModelCatalog (10)
        (AI_AVAILABLE_MODELS_PATH, RouteCategory::ModelCatalog),
        (AGENT_USABLE_MODELS_PATH, RouteCategory::ModelCatalog),
        (AI_USABLE_MODELS_PATH, RouteCategory::ModelCatalog),
        (CPP_AVAILABLE_MODELS_PATH, RouteCategory::ModelCatalog),
        (MODEL_LABELS_PATH, RouteCategory::ModelCatalog),
        (LAST_DEFAULT_MODEL_NUDGE_PATH, RouteCategory::ModelCatalog),
        (
            AGENT_DEFAULT_MODEL_FOR_CLI_PATH,
            RouteCategory::ModelCatalog,
        ),
        (AI_DEFAULT_MODEL_FOR_CLI_PATH, RouteCategory::ModelCatalog),
        (DEFAULT_MODEL_PATH, RouteCategory::ModelCatalog),
        (DEFAULT_MODEL_NUDGE_DATA_PATH, RouteCategory::ModelCatalog),
        // CommitMessage (1)
        (WRITE_GIT_COMMIT_MESSAGE_PATH, RouteCategory::CommitMessage),
        // Network (1)
        (IS_CONNECTED_PATH, RouteCategory::Network),
        // Account (9)
        (GET_EMAIL_PATH, RouteCategory::Account),
        (GET_USER_META_PATH, RouteCategory::Account),
        (GET_ME_PATH, RouteCategory::Account),
        (GET_TEAMS_PATH, RouteCategory::Account),
        (GET_USER_PROFILE_PATH, RouteCategory::Account),
        (CURRENT_PERIOD_USAGE_PATH, RouteCategory::Account),
        (USAGE_LIMIT_STATUS_PATH, RouteCategory::Account),
        (FULL_STRIPE_PROFILE_PATH, RouteCategory::Account),
        (STRIPE_PROFILE_PATH, RouteCategory::Account),
        // Knowledge (4)
        (KNOWLEDGE_BASE_ADD_PATH, RouteCategory::Knowledge),
        (KNOWLEDGE_BASE_LIST_PATH, RouteCategory::Knowledge),
        (KNOWLEDGE_BASE_UPDATE_PATH, RouteCategory::Knowledge),
        (KNOWLEDGE_BASE_REMOVE_PATH, RouteCategory::Knowledge),
        // Analytics (1)
        (BOOTSTRAP_STATSIG_PATH, RouteCategory::Analytics),
        // Tab (15)
        (TAB_STREAM_CPP_PATH, RouteCategory::Tab),
        (TAB_STREAM_NEXT_CURSOR_PREDICTION_PATH, RouteCategory::Tab),
        (TAB_GET_CPP_EDIT_CLASSIFICATION_PATH, RouteCategory::Tab),
        (TAB_REFRESH_TAB_CONTEXT_PATH, RouteCategory::Tab),
        (TAB_CPP_CONFIG_PATH, RouteCategory::Tab),
        (TAB_CPP_EDIT_HISTORY_STATUS_PATH, RouteCategory::Tab),
        (TAB_CPP_APPEND_PATH, RouteCategory::Tab),
        (TAB_CPP_EDIT_HISTORY_APPEND_PATH, RouteCategory::Tab),
        (TAB_REPORT_AI_CODE_CHANGE_METRICS_PATH, RouteCategory::Tab),
        (TAB_WRITE_GIT_BRANCH_NAME_PATH, RouteCategory::Tab),
        (TAB_RECORD_CPP_FATE_PATH, RouteCategory::Tab),
        (TAB_FS_SYNC_FILE_PATH, RouteCategory::Tab),
        (TAB_FS_IS_ENABLED_FOR_USER_PATH, RouteCategory::Tab),
        (TAB_FS_CONFIG_PATH, RouteCategory::Tab),
        (TAB_FS_UPLOAD_FILE_PATH, RouteCategory::Tab),
    ];

    #[test]
    fn classifies_all_49_unique_cursor_routes() {
        let mut seen = HashSet::new();
        for (path, expected) in ALL_ROUTES {
            assert!(seen.insert(path), "duplicate route constant: {path}");
            assert_eq!(classify(path), Some(expected), "path={path}");
            assert!(is_handled_locally(path), "path={path}");
        }
        assert_eq!(seen.len(), 49);
        assert_eq!(classify(HEALTHZ_PATH), None);
        assert!(!is_handled_locally(HEALTHZ_PATH));
        assert_eq!(classify("/aiserver.v1.AiService/UnhandledPath"), None);
        assert!(!is_handled_locally("/aiserver.v1.AiService/UnhandledPath"));
    }

    #[test]
    fn tab_paths_match_tab_category_and_are_handled_locally() {
        assert_eq!(TAB_PATHS.len(), 15);
        for path in TAB_PATHS {
            assert_eq!(classify(path), Some(RouteCategory::Tab), "path={path}");
            assert!(is_handled_locally(path), "path={path}");
        }
        let tab_in_all: Vec<&str> = ALL_ROUTES
            .iter()
            .filter_map(|(path, category)| (*category == RouteCategory::Tab).then_some(*path))
            .collect();
        assert_eq!(tab_in_all, TAB_PATHS);
    }

    #[test]
    fn tab_mode_only_bypasses_tab_paths_in_direct_mode() {
        for path in TAB_PATHS {
            assert!(!should_route_locally(path, TabMode::Direct), "path={path}");
            assert!(should_route_locally(path, TabMode::Public), "path={path}");
            assert!(should_route_locally(path, TabMode::Custom), "path={path}");
        }

        for (path, category) in ALL_ROUTES {
            if category == RouteCategory::Tab {
                continue;
            }
            for mode in [TabMode::Direct, TabMode::Public, TabMode::Custom] {
                assert!(
                    should_route_locally(path, mode),
                    "path={path} mode={mode:?}"
                );
            }
        }

        // Unregistered paths on managed hosts must still go through the local
        // backend fallback so they use the configured outbound proxy.
        for mode in [TabMode::Direct, TabMode::Public, TabMode::Custom] {
            assert!(should_route_locally(
                "/aiserver.v1.AiService/UnhandledPath",
                mode
            ));
            assert!(should_route_locally("/extensions/gallery", mode));
        }
    }

    #[test]
    fn managed_host_handles_case_trailing_dots_ports_and_rejects_malformed() {
        for allowed in [
            "api2.cursor.sh",
            "API2.CURSOR.SH.",
            "api3.cursor.sh",
            "api2.cursor.sh:443",
            "API2.CURSOR.SH.:443",
            "agentn.global.api5.cursor.sh",
            "cursor.sh",
            "CURSOR.SH.",
            "cursor.sh:443",
            "marketplace.cursorapi.com",
            "cursorapi.com",
            "sub.marketplace.cursorapi.com:8443",
        ] {
            assert!(is_managed_host(allowed), "expected managed host: {allowed}");
        }

        for rejected in [
            "",
            ".",
            ".cursor.sh",
            "..cursor.sh",
            "a..cursor.sh",
            ".cursorapi.com",
            "notcursor.sh",
            "notcursorapi.com",
            "notcursor.sh.example.com",
            "example.com",
            "api2.cursor.sh:notaport",
            "api2.cursor.sh:99999",
            "evil.com@api2.cursor.sh",
            "api2.cursor.sh/path",
            "[::1]:443",
        ] {
            assert!(
                !is_managed_host(rejected),
                "expected unmanaged host: {rejected}"
            );
        }
    }
}
