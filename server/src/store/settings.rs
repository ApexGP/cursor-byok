//! Persists application settings.
use serde::{de::DeserializeOwned, Deserialize, Deserializer, Serialize};

use crate::Result;

use super::{now_ms, Store};

const PORT_SETTINGS_KEY: &str = "network_ports";
const PROXY_SETTINGS_KEY: &str = "outbound_proxy";
const TAB_SETTINGS_KEY: &str = "cursor_tab";
const DESKTOP_SETTINGS_KEY: &str = "desktop_lifecycle";
const COMMIT_SETTINGS_KEY: &str = "commit_settings";
const CURSOR_TAKEOVER_ENABLED_KEY: &str = "cursor_takeover_enabled";
const PRICING_SETTINGS_KEY: &str = "token_pricing";
pub(crate) const DEFAULT_MODEL_ID_KEY: &str = "default_model";
const CURSOR_VERSION_KEY: &str = "cursor_version";
const DETAILED_LOGGING_KEY: &str = "llm_detailed_logging";

const SELECT_SETTING_SQL: &str = "SELECT value_json FROM service_settings WHERE setting_key = ?";
const UPSERT_SETTING_SQL: &str =
    "INSERT INTO service_settings(setting_key, value_json, updated_at_ms) VALUES (?, ?, ?)
     ON CONFLICT(setting_key) DO UPDATE SET
     value_json = excluded.value_json, updated_at_ms = excluded.updated_at_ms";

/// Embedded default system prompts for commit message generation.
pub const DEFAULT_COMMIT_PROMPT_ZH_CN: &str = include_str!("../../prompt/cursor/commit/zh-CN.md");
pub const DEFAULT_COMMIT_PROMPT_EN_US: &str = include_str!("../../prompt/cursor/commit/en-US.md");

pub const PUBLIC_TAB_SERVICE_URL: &str = "https://tab.leokun.cn";

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
pub struct PortSettings {
    pub proxy_port: u16,
    pub service_port: u16,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub struct TokenPricingSettings {
    pub input_per_million: f64,
    pub output_per_million: f64,
    pub cache_read_per_million: f64,
    pub cache_write_per_million: f64,
}

impl Default for TokenPricingSettings {
    fn default() -> Self {
        Self {
            input_per_million: 5.0,
            output_per_million: 25.0,
            cache_read_per_million: 0.5,
            cache_write_per_million: 6.25,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProxyMode {
    #[default]
    Default,
    Custom,
}

impl ProxyMode {
    pub fn is_custom(self) -> bool {
        self == Self::Custom
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TabMode {
    #[default]
    Public,
    Direct,
    Custom,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
pub struct TabSettings {
    pub mode: TabMode,
    pub address: String,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct DesktopSettings {
    #[serde(default)]
    pub silent_start: bool,
    #[serde(default = "default_true")]
    pub show_dock_icon: bool,
}

impl Default for DesktopSettings {
    fn default() -> Self {
        Self {
            silent_start: false,
            show_dock_icon: true,
        }
    }
}

fn default_true() -> bool {
    true
}

impl TabSettings {
    pub fn service_url(&self) -> Option<&str> {
        match self.mode {
            TabMode::Public => Some(PUBLIC_TAB_SERVICE_URL),
            TabMode::Direct => None,
            TabMode::Custom => Some(&self.address),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub enum CommitPromptLocale {
    #[default]
    #[serde(rename = "zh-CN")]
    ZhCn,
    #[serde(rename = "en-US")]
    EnUs,
}

impl CommitPromptLocale {
    pub fn from_interface_language(value: &str) -> Self {
        if value.eq_ignore_ascii_case("zh-CN") {
            Self::ZhCn
        } else {
            Self::EnUs
        }
    }

    pub fn default_prompt(self) -> &'static str {
        match self {
            Self::ZhCn => DEFAULT_COMMIT_PROMPT_ZH_CN.trim(),
            Self::EnUs => DEFAULT_COMMIT_PROMPT_EN_US.trim(),
        }
    }
}

impl<'de> Deserialize<'de> for CommitPromptLocale {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Ok(Self::from_interface_language(&value))
    }
}

/// User preferences for Git commit message generation.
///
/// Empty `model_id` means 直连: forward the original Cursor RPC unchanged.
/// A non-empty value is the stable identifier of a configured model, and the
/// request is generated locally through that model.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
pub struct CommitSettings {
    #[serde(default)]
    pub model_id: String,
    #[serde(default)]
    pub prompt: String,
    #[serde(default)]
    pub prompt_locale: CommitPromptLocale,
}

impl CommitSettings {
    pub fn is_direct(&self) -> bool {
        self.model_id.trim().is_empty()
    }

    pub fn effective_prompt(&self) -> &str {
        let trimmed = self.prompt.trim();
        if trimmed.is_empty() {
            self.prompt_locale.default_prompt()
        } else {
            trimmed
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
pub struct ProxySettingsInput {
    pub mode: ProxyMode,
    pub address: String,
    pub auth_enabled: bool,
    pub username: String,
    pub password: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ProxySettings {
    pub mode: ProxyMode,
    pub address: String,
    pub auth_enabled: bool,
    pub username: String,
    pub has_password: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub(crate) struct ProxySettingsSecret {
    pub mode: ProxyMode,
    pub address: String,
    pub auth_enabled: bool,
    pub username: String,
    pub password: String,
}

impl From<ProxySettingsSecret> for ProxySettings {
    fn from(settings: ProxySettingsSecret) -> Self {
        Self {
            mode: settings.mode,
            address: settings.address,
            auth_enabled: settings.auth_enabled,
            username: settings.username,
            has_password: !settings.password.is_empty(),
        }
    }
}

/// Reads the persisted outbound proxy row, falling back to "no proxy" when it
/// no longer parses.
///
/// `mode` is a closed enum whose stored wire value has already changed once, so
/// a row written by an older build can be unreadable by this one. Propagating
/// that error would be unrecoverable rather than merely noisy: every outbound
/// client is built from this value, and `set_proxy_settings` reads the row
/// before it writes, so the settings page could neither load nor replace the
/// row that broke it.
fn read_proxy_settings(value: &str) -> ProxySettingsSecret {
    serde_json::from_str(value).unwrap_or_else(|error| {
        tracing::warn!(%error, "ignoring unreadable outbound proxy settings");
        ProxySettingsSecret::default()
    })
}

impl Store {
    async fn get_setting<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>> {
        let value = sqlx::query_scalar::<_, String>(SELECT_SETTING_SQL)
            .bind(key)
            .fetch_optional(&self.pool)
            .await?;
        value
            .map(|value| serde_json::from_str(&value).map_err(Into::into))
            .transpose()
    }

    async fn get_setting_or<T: DeserializeOwned>(
        &self,
        key: &str,
        default: impl FnOnce() -> T,
    ) -> Result<T> {
        Ok(self.get_setting(key).await?.unwrap_or_else(default))
    }

    async fn put_setting<T: Serialize + ?Sized>(&self, key: &str, value: &T) -> Result<()> {
        let value_json = serde_json::to_string(value)?;
        let _write = self.writes.lock().await;
        sqlx::query(UPSERT_SETTING_SQL)
            .bind(key)
            .bind(value_json)
            .bind(now_ms())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn update_setting<T>(
        &self,
        key: &str,
        default: impl FnOnce() -> T,
        update: impl FnOnce(&mut T) -> Result<()>,
    ) -> Result<T>
    where
        T: DeserializeOwned + Serialize,
    {
        self.update_setting_with(
            key,
            |raw| match raw {
                Some(value) => Ok(serde_json::from_str(value)?),
                None => Ok(default()),
            },
            update,
        )
        .await
    }

    async fn update_setting_with<T>(
        &self,
        key: &str,
        decode: impl FnOnce(Option<&str>) -> Result<T>,
        update: impl FnOnce(&mut T) -> Result<()>,
    ) -> Result<T>
    where
        T: Serialize,
    {
        let _write = self.writes.lock().await;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let raw = sqlx::query_scalar::<_, String>(SELECT_SETTING_SQL)
            .bind(key)
            .fetch_optional(&mut *tx)
            .await?;
        let mut value = decode(raw.as_deref())?;
        update(&mut value)?;
        let value_json = serde_json::to_string(&value)?;
        sqlx::query(UPSERT_SETTING_SQL)
            .bind(key)
            .bind(value_json)
            .bind(now_ms())
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(value)
    }

    pub async fn detailed_logging(&self) -> Result<bool> {
        self.get_setting_or(DETAILED_LOGGING_KEY, || false).await
    }

    pub async fn set_detailed_logging(&self, enabled: bool) -> Result<()> {
        self.put_setting(DETAILED_LOGGING_KEY, &enabled).await
    }

    /// Returns the explicitly persisted default model ID, if any. Callers must
    /// still resolve it against the currently configured models: the model may
    /// have been deleted since the value was written.
    pub async fn default_model_id(&self) -> Result<Option<String>> {
        Ok(self
            .get_setting::<Option<String>>(DEFAULT_MODEL_ID_KEY)
            .await?
            .flatten())
    }

    pub async fn set_default_model_id(&self, model_id: Option<&str>) -> Result<()> {
        let model_id = model_id.map(str::trim).filter(|value| !value.is_empty());
        self.put_setting(DEFAULT_MODEL_ID_KEY, &model_id).await
    }

    /// Last Cursor version observed while takeover was active. A change means
    /// Cursor's updater relaunched it without `--test-backend-url`.
    pub(crate) async fn cursor_version(&self) -> Result<Option<String>> {
        Ok(self
            .get_setting::<Option<String>>(CURSOR_VERSION_KEY)
            .await?
            .flatten())
    }

    pub(crate) async fn set_cursor_version(&self, version: &str) -> Result<()> {
        self.put_setting(CURSOR_VERSION_KEY, version).await
    }

    pub(crate) async fn cursor_takeover_enabled(&self) -> Result<bool> {
        self.get_setting_or(CURSOR_TAKEOVER_ENABLED_KEY, || true)
            .await
    }

    pub(crate) async fn set_cursor_takeover_enabled(&self, enabled: bool) -> Result<()> {
        self.put_setting(CURSOR_TAKEOVER_ENABLED_KEY, &enabled)
            .await
    }

    pub(crate) async fn proxy_settings_secret(&self) -> Result<ProxySettingsSecret> {
        let value = sqlx::query_scalar::<_, String>(SELECT_SETTING_SQL)
            .bind(PROXY_SETTINGS_KEY)
            .fetch_optional(&self.pool)
            .await?;
        Ok(value
            .as_deref()
            .map_or_else(ProxySettingsSecret::default, read_proxy_settings))
    }

    pub async fn proxy_settings(&self) -> Result<ProxySettings> {
        Ok(self.proxy_settings_secret().await?.into())
    }

    pub async fn set_proxy_settings(&self, input: ProxySettingsInput) -> Result<ProxySettings> {
        let address = input.address.trim().to_owned();
        if input.mode.is_custom() {
            let parsed = url::Url::parse(&address)
                .map_err(|error| crate::Error::Config(format!("invalid proxy address: {error}")))?;
            if !matches!(parsed.scheme(), "http" | "https" | "socks5" | "socks5h") {
                return Err(crate::Error::Config(
                    "proxy address must use http, https, socks5, or socks5h".into(),
                ));
            }
            reqwest::Proxy::all(&address)?;
        }
        let username = input.username.trim().to_owned();
        let saved = self
            .update_setting_with(
                PROXY_SETTINGS_KEY,
                |raw| Ok(raw.map_or_else(ProxySettingsSecret::default, read_proxy_settings)),
                |existing| {
                    let password = if input.auth_enabled {
                        input
                            .password
                            .filter(|password| !password.is_empty())
                            .unwrap_or_else(|| std::mem::take(&mut existing.password))
                    } else {
                        String::new()
                    };
                    *existing = ProxySettingsSecret {
                        mode: input.mode,
                        address,
                        auth_enabled: input.auth_enabled,
                        username,
                        password,
                    };
                    Ok(())
                },
            )
            .await?;
        Ok(saved.into())
    }

    pub async fn tab_settings(&self) -> Result<TabSettings> {
        self.get_setting_or(TAB_SETTINGS_KEY, TabSettings::default)
            .await
    }

    pub async fn set_tab_settings(&self, mut settings: TabSettings) -> Result<TabSettings> {
        settings.address = settings.address.trim().trim_end_matches('/').to_owned();
        if settings.mode == TabMode::Custom {
            let parsed = url::Url::parse(&settings.address).map_err(|error| {
                crate::Error::Config(format!("invalid TAB service address: {error}"))
            })?;
            if !matches!(parsed.scheme(), "http" | "https") {
                return Err(crate::Error::Config(
                    "TAB service address must use http or https".into(),
                ));
            }
            if parsed.host_str().is_none()
                || parsed.query().is_some()
                || parsed.fragment().is_some()
            {
                return Err(crate::Error::Config(
                    "TAB service address must be a base URL without a query or fragment".into(),
                ));
            }
        }
        self.put_setting(TAB_SETTINGS_KEY, &settings).await?;
        Ok(settings)
    }

    pub async fn port_settings(&self) -> Result<PortSettings> {
        self.get_setting_or(PORT_SETTINGS_KEY, PortSettings::default)
            .await
    }

    pub async fn set_port_settings(&self, settings: PortSettings) -> Result<()> {
        self.put_setting(PORT_SETTINGS_KEY, &settings).await
    }

    pub async fn set_service_port(&self, port: u16) -> Result<()> {
        self.update_setting(PORT_SETTINGS_KEY, PortSettings::default, |settings| {
            settings.service_port = port;
            Ok(())
        })
        .await?;
        Ok(())
    }

    pub async fn set_proxy_port(&self, port: u16) -> Result<()> {
        self.update_setting(PORT_SETTINGS_KEY, PortSettings::default, |settings| {
            settings.proxy_port = port;
            Ok(())
        })
        .await?;
        Ok(())
    }

    pub async fn desktop_settings(&self) -> Result<DesktopSettings> {
        self.get_setting_or(DESKTOP_SETTINGS_KEY, DesktopSettings::default)
            .await
    }

    pub async fn set_desktop_settings(&self, settings: DesktopSettings) -> Result<()> {
        self.put_setting(DESKTOP_SETTINGS_KEY, &settings).await
    }

    pub async fn commit_settings(&self) -> Result<CommitSettings> {
        self.get_setting_or(COMMIT_SETTINGS_KEY, CommitSettings::default)
            .await
    }

    pub async fn set_commit_settings(&self, settings: CommitSettings) -> Result<CommitSettings> {
        let settings = CommitSettings {
            model_id: settings.model_id.trim().to_owned(),
            prompt: settings.prompt.trim().to_owned(),
            prompt_locale: settings.prompt_locale,
        };
        self.put_setting(COMMIT_SETTINGS_KEY, &settings).await?;
        Ok(settings)
    }

    pub async fn pricing_settings(&self) -> Result<TokenPricingSettings> {
        self.get_setting_or(PRICING_SETTINGS_KEY, TokenPricingSettings::default)
            .await
    }

    pub async fn set_pricing_settings(
        &self,
        settings: TokenPricingSettings,
    ) -> Result<TokenPricingSettings> {
        self.put_setting(PRICING_SETTINGS_KEY, &settings).await?;
        Ok(settings)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        read_proxy_settings, CommitPromptLocale, CommitSettings, PortSettings, ProxyMode,
        ProxySettingsInput, ProxySettingsSecret, Store, TokenPricingSettings,
        DEFAULT_COMMIT_PROMPT_EN_US, DEFAULT_COMMIT_PROMPT_ZH_CN, DETAILED_LOGGING_KEY,
        PROXY_SETTINGS_KEY,
    };

    /// The `outbound_proxy` row exactly as builds before the `system` -> `default`
    /// rename wrote it.
    const LEGACY_PROXY_ROW: &str =
        r#"{"mode":"system","address":"","auth_enabled":false,"username":"","password":""}"#;

    #[test]
    fn commit_prompt_locale_maps_unknown_interface_languages_to_english() {
        assert_eq!(
            serde_json::from_str::<CommitPromptLocale>(r#""zh-CN""#).unwrap(),
            CommitPromptLocale::ZhCn
        );
        assert_eq!(
            serde_json::from_str::<CommitPromptLocale>(r#""en-US""#).unwrap(),
            CommitPromptLocale::EnUs
        );
        assert_eq!(
            serde_json::from_str::<CommitPromptLocale>(r#""pt-BR""#).unwrap(),
            CommitPromptLocale::EnUs
        );
        assert_eq!(
            serde_json::to_string(&CommitPromptLocale::EnUs).unwrap(),
            r#""en-US""#
        );
    }

    #[test]
    fn default_commit_prompt_follows_its_saved_locale() {
        for (prompt_locale, expected) in [
            (CommitPromptLocale::ZhCn, DEFAULT_COMMIT_PROMPT_ZH_CN),
            (CommitPromptLocale::EnUs, DEFAULT_COMMIT_PROMPT_EN_US),
        ] {
            let settings = CommitSettings {
                prompt_locale,
                ..CommitSettings::default()
            };
            assert_eq!(settings.effective_prompt(), expected.trim());
        }
    }

    #[test]
    fn custom_commit_prompt_does_not_change_with_locale() {
        for prompt_locale in [CommitPromptLocale::ZhCn, CommitPromptLocale::EnUs] {
            let settings = CommitSettings {
                prompt: "custom prompt".into(),
                prompt_locale,
                ..CommitSettings::default()
            };
            assert_eq!(settings.effective_prompt(), "custom prompt");
        }
    }

    #[test]
    fn default_proxy_mode_uses_the_default_wire_value() {
        assert_eq!(ProxyMode::default(), ProxyMode::Default);
        assert_eq!(
            serde_json::to_string(&ProxyMode::default()).unwrap(),
            "\"default\""
        );
        assert_eq!(
            serde_json::from_str::<ProxyMode>("\"default\"").unwrap(),
            ProxyMode::Default
        );
        assert!(serde_json::from_str::<ProxyMode>("\"system\"").is_err());
    }

    #[test]
    fn an_unreadable_proxy_row_reads_as_no_proxy() {
        assert!(serde_json::from_str::<ProxySettingsSecret>(LEGACY_PROXY_ROW).is_err());

        let settings = read_proxy_settings(LEGACY_PROXY_ROW);
        assert_eq!(settings.mode, ProxyMode::Default);
        assert!(settings.address.is_empty());
        assert!(!settings.auth_enabled);
    }

    #[tokio::test]
    async fn a_proxy_row_from_an_older_build_stays_replaceable() {
        let directory = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", directory.path().join("test.db").display());
        let store = Store::connect(&url).await.unwrap();
        sqlx::query(
            "INSERT INTO service_settings(setting_key, value_json, updated_at_ms) VALUES (?, ?, 0)",
        )
        .bind(PROXY_SETTINGS_KEY)
        .bind(LEGACY_PROXY_ROW)
        .execute(store.pool())
        .await
        .unwrap();

        // Reading must not fail: every outbound client is built from this value.
        assert_eq!(
            store.proxy_settings().await.unwrap().mode,
            ProxyMode::Default
        );

        // And the settings page must be able to overwrite the row that broke it.
        let saved = store
            .set_proxy_settings(ProxySettingsInput {
                mode: ProxyMode::Custom,
                address: "http://127.0.0.1:7890".into(),
                auth_enabled: false,
                username: String::new(),
                password: None,
            })
            .await
            .unwrap();
        assert_eq!(saved.mode, ProxyMode::Custom);
        assert_eq!(saved.address, "http://127.0.0.1:7890");
    }

    #[tokio::test]
    async fn token_pricing_settings_persists_and_reads_back() {
        let directory = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", directory.path().join("test.db").display());
        let store = Store::connect(&url).await.unwrap();

        assert_eq!(
            store.pricing_settings().await.unwrap(),
            TokenPricingSettings::default()
        );

        let custom = TokenPricingSettings {
            input_per_million: 3.0,
            output_per_million: 15.0,
            cache_read_per_million: 0.3,
            cache_write_per_million: 3.75,
        };
        let saved = store.set_pricing_settings(custom).await.unwrap();
        assert_eq!(saved, custom);

        assert_eq!(store.pricing_settings().await.unwrap(), custom);
    }

    #[tokio::test]
    async fn default_model_id_persists_and_can_be_cleared() {
        let directory = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", directory.path().join("test.db").display());
        let store = Store::connect(&url).await.unwrap();

        assert_eq!(store.default_model_id().await.unwrap(), None);
        store.set_default_model_id(Some("model-id")).await.unwrap();
        assert_eq!(
            store.default_model_id().await.unwrap().as_deref(),
            Some("model-id")
        );
        store.set_default_model_id(Some("   ")).await.unwrap();
        assert_eq!(store.default_model_id().await.unwrap(), None);
        store.set_default_model_id(Some("model-id")).await.unwrap();
        store.set_default_model_id(None).await.unwrap();
        assert_eq!(
            Store::connect(&url)
                .await
                .unwrap()
                .default_model_id()
                .await
                .unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn detailed_logging_defaults_to_false_when_row_is_missing_and_round_trips() {
        let directory = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", directory.path().join("test.db").display());
        let store = Store::connect(&url).await.unwrap();

        sqlx::query("DELETE FROM service_settings WHERE setting_key = ?")
            .bind(DETAILED_LOGGING_KEY)
            .execute(store.pool())
            .await
            .unwrap();
        assert!(!store.detailed_logging().await.unwrap());

        store.set_detailed_logging(true).await.unwrap();
        assert!(store.detailed_logging().await.unwrap());

        store.set_detailed_logging(false).await.unwrap();
        assert!(!store.detailed_logging().await.unwrap());
    }

    #[tokio::test]
    async fn concurrent_port_updates_preserve_each_other_atomically() {
        let directory = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", directory.path().join("test.db").display());
        let store = Store::connect(&url).await.unwrap();

        let (service_res, proxy_res) =
            tokio::join!(store.set_service_port(18080), store.set_proxy_port(17890));
        service_res.unwrap();
        proxy_res.unwrap();

        assert_eq!(
            store.port_settings().await.unwrap(),
            PortSettings {
                proxy_port: 17890,
                service_port: 18080,
            }
        );
    }

    #[tokio::test]
    async fn set_proxy_settings_preserves_and_clears_password_atomically() {
        let directory = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", directory.path().join("test.db").display());
        let store = Store::connect(&url).await.unwrap();

        let saved = store
            .set_proxy_settings(ProxySettingsInput {
                mode: ProxyMode::Custom,
                address: "http://127.0.0.1:7890".into(),
                auth_enabled: true,
                username: "alice".into(),
                password: Some("secret".into()),
            })
            .await
            .unwrap();
        assert!(saved.has_password);

        let kept = store
            .set_proxy_settings(ProxySettingsInput {
                mode: ProxyMode::Custom,
                address: "http://127.0.0.1:7891".into(),
                auth_enabled: true,
                username: "alice".into(),
                password: None,
            })
            .await
            .unwrap();
        assert!(kept.has_password);
        assert_eq!(
            store.proxy_settings_secret().await.unwrap().password,
            "secret"
        );

        let cleared = store
            .set_proxy_settings(ProxySettingsInput {
                mode: ProxyMode::Custom,
                address: "http://127.0.0.1:7891".into(),
                auth_enabled: false,
                username: String::new(),
                password: None,
            })
            .await
            .unwrap();
        assert!(!cleared.has_password);
        assert!(store
            .proxy_settings_secret()
            .await
            .unwrap()
            .password
            .is_empty());
    }
}
