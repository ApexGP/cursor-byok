//! Reads and atomically updates Cursor's `User/settings.json` using async I/O
//! and `strategy::ProxySupportPolicy`.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use serde_json::Value;

use crate::{Error, Result};

use super::{
    paths,
    strategy::{
        ProxySupportPolicy, DISABLE_HTTP2_KEY, HTTP_NO_PROXY_KEY, HTTP_PROXY_KEY,
        HTTP_PROXY_SUPPORT_KEY, LEGACY_KERBEROS_SPN_KEY, MANAGED_SETTINGS_KEYS,
        SYSTEM_CERTIFICATES_V2_KEY,
    },
};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_temp_path(target: &Path) -> PathBuf {
    let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let file_name = target
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("settings.json");
    target.with_file_name(format!(".{file_name}.{}.{seq}.tmp", std::process::id()))
}

async fn read_at(path: &Path) -> Result<BTreeMap<String, Value>> {
    let data = match tokio::fs::read_to_string(path).await {
        Ok(data) => data,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(error) => return Err(error.into()),
    };
    if data.trim().is_empty() {
        return Ok(BTreeMap::new());
    }
    json5::from_str(&data)
        .map_err(|error| Error::Config(format!("parse Cursor settings JSONC: {error}")))
}

async fn write_at(path: &Path, settings: &BTreeMap<String, Value>) -> Result<()> {
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let mut data = serde_json::to_vec_pretty(settings)?;
    data.push(b'\n');
    let temp = unique_temp_path(path);
    tokio::fs::write(&temp, &data).await?;
    if let Err(error) = tokio::fs::rename(&temp, path).await {
        let _ = tokio::fs::remove_file(&temp).await;
        return Err(error.into());
    }
    Ok(())
}

pub async fn proxy_url() -> Result<Option<String>> {
    proxy_url_at(&paths::settings_path()?).await
}

pub(crate) async fn proxy_url_at(path: &Path) -> Result<Option<String>> {
    Ok(read_at(path)
        .await?
        .get(HTTP_PROXY_KEY)
        .and_then(Value::as_str)
        .map(str::to_owned))
}

pub async fn write_proxy_settings(proxy_url: &str, policy: ProxySupportPolicy) -> Result<()> {
    write_proxy_settings_at(&paths::settings_path()?, proxy_url, policy).await
}

pub(crate) async fn write_proxy_settings_at(
    path: &Path,
    proxy_url: &str,
    policy: ProxySupportPolicy,
) -> Result<()> {
    let mut settings = read_at(path).await?;
    settings.remove(HTTP_NO_PROXY_KEY);
    remove_legacy_kerberos_setting(&mut settings);
    settings.insert(HTTP_PROXY_KEY.into(), Value::String(proxy_url.into()));
    settings.insert(
        HTTP_PROXY_SUPPORT_KEY.into(),
        Value::String(policy.as_setting_value().into()),
    );
    settings.insert(DISABLE_HTTP2_KEY.into(), Value::Bool(true));
    settings.insert(SYSTEM_CERTIFICATES_V2_KEY.into(), Value::Bool(true));
    write_at(path, &settings).await
}

pub async fn clear_proxy_settings() -> Result<()> {
    clear_proxy_settings_at(&paths::settings_path()?).await
}

pub(crate) async fn clear_proxy_settings_at(path: &Path) -> Result<()> {
    let mut settings = read_at(path).await?;
    let before = settings.len();
    for key in MANAGED_SETTINGS_KEYS {
        settings.remove(key);
    }
    remove_legacy_kerberos_setting(&mut settings);
    if settings.len() != before {
        write_at(path, &settings).await?;
    }
    Ok(())
}

pub async fn settings_match(proxy_url: &str, policy: ProxySupportPolicy) -> Result<bool> {
    settings_match_at(&paths::settings_path()?, proxy_url, policy).await
}

pub(crate) async fn settings_match_at(
    path: &Path,
    proxy_url: &str,
    policy: ProxySupportPolicy,
) -> Result<bool> {
    let settings = read_at(path).await?;
    Ok(
        settings.get(HTTP_PROXY_KEY) == Some(&Value::String(proxy_url.into()))
            && policy
                .matches_configured(settings.get(HTTP_PROXY_SUPPORT_KEY).and_then(Value::as_str))
            && settings.get(DISABLE_HTTP2_KEY) == Some(&Value::Bool(true))
            && settings.get(SYSTEM_CERTIFICATES_V2_KEY) == Some(&Value::Bool(true)),
    )
}

fn remove_legacy_kerberos_setting(settings: &mut BTreeMap<String, Value>) {
    let managed = settings
        .get(LEGACY_KERBEROS_SPN_KEY)
        .and_then(Value::as_str)
        .is_some_and(crate::network::is_loopback_url_str);
    if managed {
        settings.remove(LEGACY_KERBEROS_SPN_KEY);
    }
}

pub async fn clear_stale_managed_settings() -> Result<()> {
    clear_stale_managed_settings_at(&paths::settings_path()?).await
}

pub(crate) async fn clear_stale_managed_settings_at(path: &Path) -> Result<()> {
    let mut settings = read_at(path).await?;
    let before = settings.len();
    let managed_signature = ProxySupportPolicy::is_managed_setting_value(
        settings.get(HTTP_PROXY_SUPPORT_KEY).and_then(Value::as_str),
    ) && settings.get(DISABLE_HTTP2_KEY) == Some(&Value::Bool(true))
        && settings.get(SYSTEM_CERTIFICATES_V2_KEY) == Some(&Value::Bool(true));
    let loopback = settings
        .get(HTTP_PROXY_KEY)
        .and_then(Value::as_str)
        .is_some_and(crate::network::is_loopback_url_str);
    if managed_signature && loopback {
        for key in MANAGED_SETTINGS_KEYS {
            settings.remove(key);
        }
    }
    remove_legacy_kerberos_setting(&mut settings);
    if settings.len() != before {
        write_at(path, &settings).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn removes_only_managed_loopback_kerberos_values() {
        for loopback_url in [
            "http://127.0.0.1:58085",
            "http://localhost.:58085",
            "http://[::1]:58085",
        ] {
            let mut settings =
                BTreeMap::from([(LEGACY_KERBEROS_SPN_KEY.to_owned(), json!(loopback_url))]);
            remove_legacy_kerberos_setting(&mut settings);
            assert!(settings.is_empty(), "{loopback_url}");
        }

        let mut settings = BTreeMap::from([(
            LEGACY_KERBEROS_SPN_KEY.to_owned(),
            Value::String("HTTP/kerberos.example.com".into()),
        )]);
        remove_legacy_kerberos_setting(&mut settings);
        assert!(settings.contains_key(LEGACY_KERBEROS_SPN_KEY));
    }

    #[tokio::test]
    async fn override_policy_writes_and_matches_override_without_reverting_to_on() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let proxy_url = "http://127.0.0.1:58085";

        write_proxy_settings_at(&path, proxy_url, ProxySupportPolicy::Override)
            .await
            .unwrap();

        let saved = read_at(&path).await.unwrap();
        assert_eq!(saved.get(HTTP_PROXY_KEY), Some(&json!(proxy_url)));
        assert_eq!(saved.get(HTTP_PROXY_SUPPORT_KEY), Some(&json!("override")));
        assert_eq!(saved.get(DISABLE_HTTP2_KEY), Some(&json!(true)));
        assert_eq!(saved.get(SYSTEM_CERTIFICATES_V2_KEY), Some(&json!(true)));

        assert!(
            settings_match_at(&path, proxy_url, ProxySupportPolicy::Override)
                .await
                .unwrap()
        );
        assert!(!settings_match_at(&path, proxy_url, ProxySupportPolicy::On)
            .await
            .unwrap());

        // If settings drift back to "on", Override detects drift and restores "override".
        write_proxy_settings_at(&path, proxy_url, ProxySupportPolicy::On)
            .await
            .unwrap();
        assert!(
            !settings_match_at(&path, proxy_url, ProxySupportPolicy::Override)
                .await
                .unwrap()
        );
        write_proxy_settings_at(&path, proxy_url, ProxySupportPolicy::Override)
            .await
            .unwrap();
        assert_eq!(
            read_at(&path).await.unwrap().get(HTTP_PROXY_SUPPORT_KEY),
            Some(&json!("override"))
        );
    }

    #[tokio::test]
    async fn clears_stale_managed_settings_for_on_and_override_policies() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");

        for proxy_url in [
            "http://127.0.0.1:58085",
            "http://localhost.:58085",
            "http://[::1]:58085",
        ] {
            for policy in [ProxySupportPolicy::On, ProxySupportPolicy::Override] {
                write_proxy_settings_at(&path, proxy_url, policy)
                    .await
                    .unwrap();
                clear_stale_managed_settings_at(&path).await.unwrap();
                let saved = read_at(&path).await.unwrap();
                for key in MANAGED_SETTINGS_KEYS {
                    assert!(
                        !saved.contains_key(key),
                        "proxy_url={proxy_url} policy={policy:?} key={key}"
                    );
                }
            }
        }
    }

    #[tokio::test]
    async fn preserves_non_loopback_user_proxy_when_clearing_stale_settings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        write_proxy_settings_at(
            &path,
            "http://proxy.corp.example:8080",
            ProxySupportPolicy::On,
        )
        .await
        .unwrap();

        clear_stale_managed_settings_at(&path).await.unwrap();

        assert_eq!(
            proxy_url_at(&path).await.unwrap().as_deref(),
            Some("http://proxy.corp.example:8080")
        );
    }

    #[test]
    fn unique_temp_paths_never_collide() {
        let target = Path::new("/tmp/Cursor/User/settings.json");
        let first = unique_temp_path(target);
        let second = unique_temp_path(target);
        assert_ne!(first, second);
        assert_eq!(first.parent(), target.parent());
        assert!(first
            .file_name()
            .unwrap()
            .to_string_lossy()
            .ends_with(".tmp"));
    }
}
