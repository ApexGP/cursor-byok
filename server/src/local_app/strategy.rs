//! Centralizes Cursor takeover strategies, setting keys, and launch policies.

/// Cursor `settings.json` keys managed by local proxy takeover.
pub const HTTP_PROXY_KEY: &str = "http.proxy";
pub const HTTP_PROXY_SUPPORT_KEY: &str = "http.proxySupport";
pub const HTTP_NO_PROXY_KEY: &str = "http.noProxy";
pub const DISABLE_HTTP2_KEY: &str = "cursor.general.disableHttp2";
pub const SYSTEM_CERTIFICATES_V2_KEY: &str = "http.experimental.systemCertificatesV2";
/// Older builds wrote the local proxy URL into the Kerberos SPN setting. It
/// must not survive, while a real user-configured SPN is preserved.
pub const LEGACY_KERBEROS_SPN_KEY: &str = "http.proxyKerberosServicePrincipal";

pub const MANAGED_SETTINGS_KEYS: [&str; 4] = [
    HTTP_PROXY_KEY,
    HTTP_PROXY_SUPPORT_KEY,
    DISABLE_HTTP2_KEY,
    SYSTEM_CERTIFICATES_V2_KEY,
];

/// CLI flag passed to Cursor so its extension-host transport targets the local backend.
pub const TEST_BACKEND_URL_FLAG: &str = "--test-backend-url";
/// Environment variable consumed by Cursor's molten Settings -> Models engine.
pub const MOLTEN_GLASS_BACKEND_URL_ENV: &str = "MOLTEN_GLASS_BACKEND_URL";

/// Policy governing Cursor's `http.proxySupport` value during takeover.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProxySupportPolicy {
    /// Sets `"http.proxySupport": "on"` (current default).
    #[default]
    On,
    /// Sets `"http.proxySupport": "override"` so extensions honor the managed
    /// proxy and supervisor drift checks never revert it back to `"on"`.
    Override,
}

impl ProxySupportPolicy {
    pub const fn as_setting_value(self) -> &'static str {
        match self {
            Self::On => "on",
            Self::Override => "override",
        }
    }

    /// Returns whether the configured `http.proxySupport` value matches this policy.
    pub fn matches_configured(self, configured: Option<&str>) -> bool {
        configured == Some(self.as_setting_value())
    }

    /// Returns whether `configured` matches any `http.proxySupport` value that
    /// Cursor BYOK may have written across supported policies.
    pub fn is_managed_setting_value(configured: Option<&str>) -> bool {
        matches!(configured, Some("on" | "override"))
    }
}

/// Controls how Cursor is attached to the local BYOK backend.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BackendStrategy {
    /// Launches Cursor with `--test-backend-url` and `MOLTEN_GLASS_BACKEND_URL`
    /// pointing at the local HTTP backend, paired with the local MITM proxy.
    #[default]
    ManagedLocalBackend,
    /// Relies on the local proxy without passing `--test-backend-url` or
    /// restarting on Cursor version updates.
    ProxyOnly,
}

impl BackendStrategy {
    pub fn launch_args(self, service_url: &str) -> Vec<String> {
        match self {
            Self::ManagedLocalBackend => {
                vec![TEST_BACKEND_URL_FLAG.to_owned(), service_url.to_owned()]
            }
            Self::ProxyOnly => Vec::new(),
        }
    }

    pub fn launch_env(self, service_url: &str) -> Vec<(&'static str, String)> {
        match self {
            Self::ManagedLocalBackend => {
                vec![(MOLTEN_GLASS_BACKEND_URL_ENV, service_url.to_owned())]
            }
            Self::ProxyOnly => Vec::new(),
        }
    }

    pub fn should_restart_cursor(
        self,
        proxy_changed: bool,
        current_override: Option<&str>,
        service_url: &str,
        molten_ok: Option<bool>,
    ) -> bool {
        match self {
            Self::ManagedLocalBackend => {
                proxy_changed
                    || current_override.is_some_and(|url| {
                        is_managed_local_backend(url)
                            && (url != service_url || molten_ok == Some(false))
                    })
            }
            Self::ProxyOnly => proxy_changed,
        }
    }

    pub const fn should_restart_on_version_change(self) -> bool {
        match self {
            Self::ManagedLocalBackend => true,
            Self::ProxyOnly => false,
        }
    }

    pub const fn should_patch_backend_urls(self) -> bool {
        match self {
            Self::ManagedLocalBackend => true,
            Self::ProxyOnly => false,
        }
    }
}

pub fn is_managed_local_backend(url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    matches!(parsed.scheme(), "http" | "https")
        && parsed.port().is_some()
        && crate::network::is_loopback_url(&parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxy_support_policy_matches_only_its_expected_setting_value() {
        assert_eq!(ProxySupportPolicy::On.as_setting_value(), "on");
        assert_eq!(ProxySupportPolicy::Override.as_setting_value(), "override");

        assert!(ProxySupportPolicy::On.matches_configured(Some("on")));
        assert!(!ProxySupportPolicy::On.matches_configured(Some("override")));
        assert!(!ProxySupportPolicy::On.matches_configured(None));

        assert!(ProxySupportPolicy::Override.matches_configured(Some("override")));
        assert!(!ProxySupportPolicy::Override.matches_configured(Some("on")));
        assert!(!ProxySupportPolicy::Override.matches_configured(None));

        assert!(ProxySupportPolicy::is_managed_setting_value(Some("on")));
        assert!(ProxySupportPolicy::is_managed_setting_value(Some(
            "override"
        )));
        assert!(!ProxySupportPolicy::is_managed_setting_value(Some("off")));
        assert!(!ProxySupportPolicy::is_managed_setting_value(None));
    }

    #[test]
    fn recognizes_only_managed_local_backend_urls() {
        assert!(is_managed_local_backend("http://127.0.0.1:59112"));
        assert!(is_managed_local_backend("http://127.0.0.2:59112"));
        assert!(is_managed_local_backend("http://localhost:59112"));
        assert!(is_managed_local_backend("http://localhost.:59112"));
        assert!(is_managed_local_backend("https://localhost:8000"));
        assert!(is_managed_local_backend("http://[::1]:59112"));
        assert!(is_managed_local_backend("https://[::1]:8443"));
        assert!(!is_managed_local_backend("http://127.0.0.1"));
        assert!(!is_managed_local_backend("http://[::1]"));
        assert!(!is_managed_local_backend("ws://127.0.0.1:59112"));
        assert!(!is_managed_local_backend("https://api2.cursor.sh"));
        assert!(!is_managed_local_backend(
            "https://127.0.0.1.example.com:59112"
        ));
    }

    #[test]
    fn managed_backend_restarts_only_for_changed_proxy_or_stale_managed_backend() {
        let strategy = BackendStrategy::ManagedLocalBackend;
        let service = "http://127.0.0.1:59112";
        assert!(strategy.should_restart_cursor(true, None, service, None));
        assert!(strategy.should_restart_cursor(
            false,
            Some("http://127.0.0.1:58085"),
            service,
            None
        ));
        assert!(!strategy.should_restart_cursor(false, Some(service), service, Some(true)));
        assert!(strategy.should_restart_cursor(false, Some(service), service, Some(false)));
        assert!(!strategy.should_restart_cursor(false, None, service, None));
        assert!(!strategy.should_restart_cursor(
            false,
            Some("https://api2.cursor.sh"),
            service,
            Some(false)
        ));
        assert!(strategy.should_restart_on_version_change());
        assert!(strategy.should_patch_backend_urls());
        assert_eq!(
            strategy.launch_args(service),
            vec![TEST_BACKEND_URL_FLAG, service]
        );
        assert_eq!(
            strategy.launch_env(service),
            vec![(MOLTEN_GLASS_BACKEND_URL_ENV, service.to_owned())]
        );
    }

    #[test]
    fn proxy_only_strategy_avoids_backend_override_flags_and_version_restarts() {
        let strategy = BackendStrategy::ProxyOnly;
        let service = "http://127.0.0.1:59112";
        assert!(strategy.should_restart_cursor(true, None, service, None));
        assert!(!strategy.should_restart_cursor(
            false,
            Some("http://127.0.0.1:58085"),
            service,
            Some(false)
        ));
        assert!(!strategy.should_restart_on_version_change());
        assert!(!strategy.should_patch_backend_urls());
        assert!(strategy.launch_args(service).is_empty());
        assert!(strategy.launch_env(service).is_empty());
    }
}
