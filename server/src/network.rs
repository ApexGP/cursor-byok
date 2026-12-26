//! Owns reusable outbound HTTP clients configured from persisted proxy settings.

use std::{
    collections::HashMap,
    hash::{Hash, Hasher},
    sync::Arc,
    time::{Duration, Instant},
};

use tokio::sync::RwLock;

use crate::{
    store::{ProxySettingsSecret, Store},
    Error, Result,
};

const LOCAL_NO_PROXY: &str = "localhost,127.0.0.0/8,::1";

/// How often cached clients re-check the effective proxy configuration.
///
/// reqwest resolves the OS system proxy once when a `Client` is built and
/// freezes it into the connector, so a running process never notices when a
/// system-wide proxy is toggled (e.g. Clash on/off or a port change).
const FINGERPRINT_CHECK_INTERVAL: Duration = Duration::from_secs(2);
/// A dead local proxy or upstream node should fail quickly so Cursor can retry
/// instead of showing a reconnecting state for the OS-level TCP timeout.
const OUTBOUND_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Detect half-open proxy connections after sleep/wake before the next RPC.
const OUTBOUND_TCP_KEEPALIVE: Duration = Duration::from_secs(30);
/// Drop stale pooled connections sooner; a long-lived pool otherwise reuses a
/// connection the local proxy closed while the machine was suspended.
const OUTBOUND_POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
/// Cap distinct timeout-keyed provider clients so different request timeouts
/// coexist without evicting each other or growing unboundedly.
const MAX_CACHED_PROVIDER_CLIENTS: usize = 8;

const PROXY_ENV_KEYS: [&str; 8] = [
    "HTTP_PROXY",
    "http_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "ALL_PROXY",
    "all_proxy",
    "NO_PROXY",
    "no_proxy",
];

#[derive(Clone)]
pub struct NetworkClients {
    store: Store,
    cache: Arc<RwLock<ClientCache>>,
}

#[derive(Default)]
struct ClientCache {
    default: Option<reqwest::Client>,
    cursor: Option<reqwest::Client>,
    provider: HashMap<Duration, reqwest::Client>,
    /// Fingerprint of the proxy configuration the cached clients were built
    /// with, and when it was last recomputed.
    fingerprint: Option<(u64, Instant)>,
}

impl NetworkClients {
    pub fn new(store: Store) -> Self {
        Self {
            store,
            cache: Arc::new(RwLock::new(ClientCache::default())),
        }
    }

    pub async fn default_client(&self) -> Result<reqwest::Client> {
        self.invalidate_if_proxy_changed().await;
        if let Some(client) = self.cache.read().await.default.clone() {
            return Ok(client);
        }
        let mut cache = self.cache.write().await;
        if let Some(client) = cache.default.clone() {
            return Ok(client);
        }
        let client = client_builder(&self.store).await?.build()?;
        cache.default = Some(client.clone());
        Ok(client)
    }

    pub async fn cursor_client(&self) -> Result<reqwest::Client> {
        self.invalidate_if_proxy_changed().await;
        if let Some(client) = self.cache.read().await.cursor.clone() {
            return Ok(client);
        }
        let mut cache = self.cache.write().await;
        if let Some(client) = cache.cursor.clone() {
            return Ok(client);
        }
        let client = client_builder(&self.store)
            .await?
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        cache.cursor = Some(client.clone());
        Ok(client)
    }

    pub async fn provider_client(&self, timeout: Duration) -> Result<reqwest::Client> {
        self.invalidate_if_proxy_changed().await;
        if let Some(client) = self.cache.read().await.provider.get(&timeout).cloned() {
            return Ok(client);
        }
        let mut cache = self.cache.write().await;
        if let Some(client) = cache.provider.get(&timeout).cloned() {
            return Ok(client);
        }
        let client = client_builder(&self.store)
            .await?
            .timeout(timeout)
            .build()?;
        if cache.provider.len() >= MAX_CACHED_PROVIDER_CLIENTS {
            cache.provider.clear();
        }
        cache.provider.insert(timeout, client.clone());
        Ok(client)
    }

    pub async fn invalidate(&self) {
        *self.cache.write().await = ClientCache::default();
    }

    /// Drops cached clients when the effective proxy configuration changed
    /// since they were built. Rate-limited to one fingerprint computation per
    /// `FINGERPRINT_CHECK_INTERVAL`; read failures keep the current cache.
    async fn invalidate_if_proxy_changed(&self) {
        {
            let cache = self.cache.read().await;
            if let Some((_, checked_at)) = cache.fingerprint {
                if checked_at.elapsed() < FINGERPRINT_CHECK_INTERVAL {
                    return;
                }
            }
        }
        let Some(fingerprint) = proxy_fingerprint(&self.store).await else {
            return;
        };
        let mut cache = self.cache.write().await;
        match cache.fingerprint {
            Some((cached, _)) if cached == fingerprint => {
                cache.fingerprint = Some((fingerprint, Instant::now()));
            }
            previous => {
                if previous.is_some() {
                    tracing::info!("proxy configuration changed; rebuilding cached HTTP clients");
                }
                *cache = ClientCache {
                    fingerprint: Some((fingerprint, Instant::now())),
                    ..ClientCache::default()
                };
            }
        }
    }
}

/// Hashes everything that influences how outbound clients route requests:
/// persisted custom proxy settings, proxy environment variables, and the live
/// OS system proxy configuration.
async fn proxy_fingerprint(store: &Store) -> Option<u64> {
    let settings = store.proxy_settings_secret().await.ok()?;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    settings.mode.is_custom().hash(&mut hasher);
    if settings.mode.is_custom() {
        settings.address.hash(&mut hasher);
        settings.auth_enabled.hash(&mut hasher);
        settings.username.hash(&mut hasher);
        settings.password.hash(&mut hasher);
    }
    hash_proxy_env(&mut hasher);
    #[cfg(target_os = "macos")]
    macos::hash_system_proxy(&mut hasher);
    #[cfg(target_os = "windows")]
    windows::hash_system_proxy(&mut hasher);
    Some(hasher.finish())
}

fn hash_proxy_env(hasher: &mut impl Hasher) {
    hash_proxy_env_with(hasher, |key| std::env::var(key).ok());
}

fn hash_proxy_env_with(hasher: &mut impl Hasher, mut get: impl FnMut(&str) -> Option<String>) {
    for key in PROXY_ENV_KEYS {
        key.hash(hasher);
        get(key).hash(hasher);
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use std::hash::{Hash, Hasher};

    use system_configuration::core_foundation::array::CFArray;
    use system_configuration::core_foundation::base::{CFType, TCFType};
    use system_configuration::core_foundation::dictionary::CFDictionary;
    use system_configuration::core_foundation::number::CFNumber;
    use system_configuration::core_foundation::string::{CFString, CFStringRef};
    use system_configuration::dynamic_store::SCDynamicStoreBuilder;
    use system_configuration::sys::schema_definitions::{
        kSCPropNetProxiesExceptionsList, kSCPropNetProxiesHTTPEnable, kSCPropNetProxiesHTTPPort,
        kSCPropNetProxiesHTTPProxy, kSCPropNetProxiesHTTPSEnable, kSCPropNetProxiesHTTPSPort,
        kSCPropNetProxiesHTTPSProxy, kSCPropNetProxiesProxyAutoConfigEnable,
        kSCPropNetProxiesProxyAutoConfigURLString, kSCPropNetProxiesSOCKSEnable,
        kSCPropNetProxiesSOCKSPort, kSCPropNetProxiesSOCKSProxy,
    };

    pub fn hash_system_proxy(hasher: &mut impl Hasher) {
        let Some(store) = SCDynamicStoreBuilder::new("cursor-byok").build() else {
            return;
        };
        let Some(proxies) = store.get_proxies() else {
            return;
        };
        unsafe {
            hash_setting(
                &proxies,
                kSCPropNetProxiesHTTPEnable,
                kSCPropNetProxiesHTTPProxy,
                kSCPropNetProxiesHTTPPort,
                hasher,
            );
            hash_setting(
                &proxies,
                kSCPropNetProxiesHTTPSEnable,
                kSCPropNetProxiesHTTPSProxy,
                kSCPropNetProxiesHTTPSPort,
                hasher,
            );
            hash_setting(
                &proxies,
                kSCPropNetProxiesSOCKSEnable,
                kSCPropNetProxiesSOCKSProxy,
                kSCPropNetProxiesSOCKSPort,
                hasher,
            );
            hash_pac_setting(
                &proxies,
                kSCPropNetProxiesProxyAutoConfigEnable,
                kSCPropNetProxiesProxyAutoConfigURLString,
                hasher,
            );
            hash_exceptions_list(&proxies, kSCPropNetProxiesExceptionsList, hasher);
        }
    }

    fn hash_setting(
        proxies: &CFDictionary<CFString, CFType>,
        enable_key: CFStringRef,
        host_key: CFStringRef,
        port_key: CFStringRef,
        hasher: &mut impl Hasher,
    ) {
        let enabled = proxies
            .find(enable_key)
            .and_then(|flag| flag.downcast::<CFNumber>())
            .and_then(|flag| flag.to_i32())
            .unwrap_or(0);
        enabled.hash(hasher);
        if enabled == 1 {
            let host = proxies
                .find(host_key)
                .and_then(|host| host.downcast::<CFString>())
                .map(|host| host.to_string());
            host.hash(hasher);
            let port = proxies
                .find(port_key)
                .and_then(|port| port.downcast::<CFNumber>())
                .and_then(|port| port.to_i32());
            port.hash(hasher);
        }
    }

    fn hash_pac_setting(
        proxies: &CFDictionary<CFString, CFType>,
        enable_key: CFStringRef,
        url_key: CFStringRef,
        hasher: &mut impl Hasher,
    ) {
        let enabled = proxies
            .find(enable_key)
            .and_then(|flag| flag.downcast::<CFNumber>())
            .and_then(|flag| flag.to_i32())
            .unwrap_or(0);
        enabled.hash(hasher);
        if enabled == 1 {
            let url = proxies
                .find(url_key)
                .and_then(|url| url.downcast::<CFString>())
                .map(|url| url.to_string());
            url.hash(hasher);
        }
    }

    fn hash_exceptions_list(
        proxies: &CFDictionary<CFString, CFType>,
        key: CFStringRef,
        hasher: &mut impl Hasher,
    ) {
        let Some(exceptions) = proxies
            .find(key)
            .and_then(|value| value.downcast::<CFArray>())
        else {
            0usize.hash(hasher);
            return;
        };
        exceptions.len().hash(hasher);
        for item in exceptions.iter() {
            if item.is_null() {
                continue;
            }
            // SAFETY: Elements of `kSCPropNetProxiesExceptionsList` are
            // CoreFoundation objects owned by the dictionary; `wrap_under_get_rule`
            // retains each element safely for this scope.
            let value = unsafe { CFType::wrap_under_get_rule(*item) };
            if let Some(entry) = value.downcast::<CFString>() {
                entry.to_string().hash(hasher);
            }
        }
    }
}

#[cfg(target_os = "windows")]
mod windows {
    use std::hash::{Hash, Hasher};

    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, REG_DWORD,
        REG_EXPAND_SZ, REG_SZ, REG_VALUE_TYPE,
    };

    const INTERNET_SETTINGS_SUBKEY: &str =
        "Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings";
    const MAX_REG_STRING_BYTES: u32 = 64 * 1024;

    struct RegKeyGuard(HKEY);

    impl Drop for RegKeyGuard {
        fn drop(&mut self) {
            unsafe {
                RegCloseKey(self.0);
            }
        }
    }

    pub fn hash_system_proxy(hasher: &mut impl Hasher) {
        let subkey = wide(INTERNET_SETTINGS_SUBKEY);
        let mut raw_key: HKEY = std::ptr::null_mut();
        let status = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                subkey.as_ptr(),
                0,
                KEY_READ,
                &mut raw_key,
            )
        };
        if status != ERROR_SUCCESS || raw_key.is_null() {
            return;
        }
        let key = RegKeyGuard(raw_key);
        query_dword(key.0, "ProxyEnable").hash(hasher);
        query_string(key.0, "ProxyServer").hash(hasher);
        query_string(key.0, "ProxyOverride").hash(hasher);
        query_string(key.0, "AutoConfigURL").hash(hasher);
    }

    fn wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn query_dword(key: HKEY, name: &str) -> Option<u32> {
        let wide_name = wide(name);
        let mut value_type: REG_VALUE_TYPE = 0;
        let mut value: u32 = 0;
        let mut size = std::mem::size_of::<u32>() as u32;
        let status = unsafe {
            RegQueryValueExW(
                key,
                wide_name.as_ptr(),
                std::ptr::null(),
                &mut value_type,
                (&mut value as *mut u32).cast::<u8>(),
                &mut size,
            )
        };
        if status == ERROR_SUCCESS
            && value_type == REG_DWORD
            && size == std::mem::size_of::<u32>() as u32
        {
            Some(value)
        } else {
            None
        }
    }

    fn query_string(key: HKEY, name: &str) -> Option<String> {
        let wide_name = wide(name);
        let mut value_type: REG_VALUE_TYPE = 0;
        let mut size: u32 = 0;
        let status = unsafe {
            RegQueryValueExW(
                key,
                wide_name.as_ptr(),
                std::ptr::null(),
                &mut value_type,
                std::ptr::null_mut(),
                &mut size,
            )
        };
        if status != ERROR_SUCCESS
            || !matches!(value_type, REG_SZ | REG_EXPAND_SZ)
            || size > MAX_REG_STRING_BYTES
        {
            return None;
        }
        if size == 0 {
            return Some(String::new());
        }
        let mut buffer = vec![0u16; (size as usize).div_ceil(2)];
        let mut buf_bytes = u32::try_from(buffer.len() * 2).ok()?;
        let status = unsafe {
            RegQueryValueExW(
                key,
                wide_name.as_ptr(),
                std::ptr::null(),
                &mut value_type,
                buffer.as_mut_ptr().cast::<u8>(),
                &mut buf_bytes,
            )
        };
        if status != ERROR_SUCCESS || !matches!(value_type, REG_SZ | REG_EXPAND_SZ) {
            return None;
        }
        let units = (buf_bytes as usize / 2).min(buffer.len());
        let slice = &buffer[..units];
        let end = slice
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(slice.len());
        Some(String::from_utf16_lossy(&slice[..end]))
    }
}

pub async fn client_builder(store: &Store) -> Result<reqwest::ClientBuilder> {
    let settings = store.proxy_settings_secret().await?;
    // Use the platform TLS stack for compatibility with provider gateways that
    // only offer legacy TLS 1.2 cipher suites unsupported by rustls.
    let mut builder = reqwest::Client::builder()
        .use_native_tls()
        .connect_timeout(OUTBOUND_CONNECT_TIMEOUT)
        .tcp_keepalive(OUTBOUND_TCP_KEEPALIVE)
        .pool_idle_timeout(OUTBOUND_POOL_IDLE_TIMEOUT);
    if settings.mode.is_custom() {
        builder = builder.proxy(custom_proxy(&settings)?);
    }
    Ok(builder)
}

pub async fn client(store: &Store) -> Result<reqwest::Client> {
    Ok(client_builder(store).await?.build()?)
}

pub async fn blocking_client_builder(store: &Store) -> Result<reqwest::blocking::ClientBuilder> {
    let settings = store.proxy_settings_secret().await?;
    let mut builder = reqwest::blocking::Client::builder()
        .use_native_tls()
        .connect_timeout(OUTBOUND_CONNECT_TIMEOUT)
        .tcp_keepalive(OUTBOUND_TCP_KEEPALIVE)
        .pool_idle_timeout(OUTBOUND_POOL_IDLE_TIMEOUT);
    if settings.mode.is_custom() {
        builder = builder.proxy(custom_proxy(&settings)?);
    }
    Ok(builder)
}

fn custom_proxy(settings: &ProxySettingsSecret) -> Result<reqwest::Proxy> {
    let mut proxy = reqwest::Proxy::all(&settings.address)?
        .no_proxy(reqwest::NoProxy::from_string(LOCAL_NO_PROXY));
    if settings.auth_enabled {
        proxy = proxy.basic_auth(&settings.username, &settings.password);
    }
    Ok(proxy)
}

pub fn reject_self_proxy(address: &str, local_proxy_port: u16) -> Result<()> {
    if local_proxy_port == 0 {
        return Ok(());
    }
    let url = url::Url::parse(address)
        .map_err(|error| Error::Config(format!("invalid proxy address: {error}")))?;
    if url.port_or_known_default() == Some(local_proxy_port) && is_loopback_url(&url) {
        return Err(Error::Config(
            "proxy address cannot point to the Cursor BYOK local proxy".into(),
        ));
    }
    Ok(())
}

pub fn is_loopback_url(url: &url::Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(host)) => {
            host.trim_end_matches('.').eq_ignore_ascii_case("localhost")
        }
        Some(url::Host::Ipv4(address)) => address.is_loopback(),
        Some(url::Host::Ipv6(address)) => address.is_loopback(),
        None => false,
    }
}

pub fn is_loopback_url_str(value: &str) -> bool {
    url::Url::parse(value)
        .map(|url| is_loopback_url(&url))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;
    use crate::store::ProxyMode;

    fn custom_settings(address: String) -> ProxySettingsSecret {
        ProxySettingsSecret {
            mode: ProxyMode::Custom,
            address,
            auth_enabled: false,
            username: String::new(),
            password: String::new(),
        }
    }

    #[test]
    fn rejects_only_own_loopback_proxy_port() {
        for address in [
            "http://localhost:15721",
            "http://localhost.:15721",
            "http://127.0.0.2:15721",
            "http://[::1]:15721",
        ] {
            assert!(reject_self_proxy(address, 15721).is_err(), "{address}");
        }
        assert!(reject_self_proxy("http://127.0.0.1:7890", 15721).is_ok());
        assert!(reject_self_proxy("http://192.168.1.2:15721", 15721).is_ok());
        assert!(reject_self_proxy("http://127.0.0.1:15721", 0).is_ok());
    }

    #[tokio::test]
    async fn proxy_fingerprint_tracks_persisted_settings() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::connect(&format!(
            "sqlite://{}",
            directory.path().join("network.db").display()
        ))
        .await
        .unwrap();
        let baseline = proxy_fingerprint(&store).await.unwrap();
        assert_eq!(baseline, proxy_fingerprint(&store).await.unwrap());

        store
            .set_proxy_settings(crate::store::ProxySettingsInput {
                mode: ProxyMode::Custom,
                address: "http://127.0.0.1:7890".into(),
                auth_enabled: false,
                username: String::new(),
                password: None,
            })
            .await
            .unwrap();
        assert_ne!(baseline, proxy_fingerprint(&store).await.unwrap());
    }

    #[tokio::test]
    async fn custom_proxy_bypasses_loopback_destinations() {
        let proxy_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_address = proxy_listener.local_addr().unwrap();
        let target_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_address = target_listener.local_addr().unwrap();
        let target = tokio::spawn(async move {
            let (mut socket, _) = target_listener.accept().await.unwrap();
            let mut request = [0_u8; 1024];
            let _ = socket.read(&mut request).await.unwrap();
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .await
                .unwrap();
        });
        let settings = custom_settings(format!("http://{proxy_address}"));
        let client = reqwest::Client::builder()
            .proxy(custom_proxy(&settings).unwrap())
            .build()
            .unwrap();

        let body = client
            .get(format!("http://{target_address}"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();

        assert_eq!(body, "ok");
        target.await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(50), proxy_listener.accept())
                .await
                .is_err(),
            "loopback destination unexpectedly reached the configured proxy"
        );
    }

    #[test]
    fn recognizes_loopback_urls_including_ipv6_and_trailing_dot() {
        for value in [
            "http://localhost:15721",
            "http://LOCALHOST.:15721",
            "http://127.0.0.1:15721",
            "http://127.0.0.2:15721",
            "http://[::1]:15721",
            "https://[::1]:8443",
        ] {
            let parsed = url::Url::parse(value).unwrap();
            assert!(is_loopback_url(&parsed), "{value}");
            assert!(is_loopback_url_str(value), "{value}");
        }
        for value in [
            "https://api2.cursor.sh",
            "https://127.0.0.1.example.com:59112",
            "http://192.168.1.2:15721",
            "http://[::2]:15721",
            "HTTP/kerberos.example.com",
            "not a url",
        ] {
            assert!(!is_loopback_url_str(value), "{value}");
        }
    }

    #[test]
    fn proxy_env_hash_detects_upper_and_lowercase_changes() {
        let hash_for = |pairs: &[(&str, &str)]| {
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            hash_proxy_env_with(&mut hasher, |key| {
                pairs
                    .iter()
                    .find_map(|(k, v)| (*k == key).then(|| (*v).to_owned()))
            });
            hasher.finish()
        };

        let empty = hash_for(&[]);
        assert_eq!(empty, hash_for(&[]));
        for key in PROXY_ENV_KEYS {
            assert_ne!(
                empty,
                hash_for(&[(key, "http://127.0.0.1:7890")]),
                "changing {key} must change the proxy fingerprint"
            );
        }
        assert_ne!(
            hash_for(&[("HTTP_PROXY", "http://127.0.0.1:7890")]),
            hash_for(&[("HTTP_PROXY", "http://127.0.0.1:7891")])
        );
    }

    #[tokio::test]
    async fn provider_client_cache_retains_distinct_timeouts_and_enforces_cap() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::connect(&format!(
            "sqlite://{}",
            directory.path().join("network-cache.db").display()
        ))
        .await
        .unwrap();
        let clients = NetworkClients::new(store);

        let _ = clients
            .provider_client(Duration::from_secs(30))
            .await
            .unwrap();
        let _ = clients
            .provider_client(Duration::from_secs(60))
            .await
            .unwrap();
        {
            let cache = clients.cache.read().await;
            assert_eq!(cache.provider.len(), 2);
            assert!(cache.provider.contains_key(&Duration::from_secs(30)));
            assert!(cache.provider.contains_key(&Duration::from_secs(60)));
        }

        for secs in 1..=(MAX_CACHED_PROVIDER_CLIENTS as u64 + 1) {
            let _ = clients
                .provider_client(Duration::from_secs(100 + secs))
                .await
                .unwrap();
            let cache = clients.cache.read().await;
            assert!(cache.provider.len() <= MAX_CACHED_PROVIDER_CLIENTS);
        }
        let cache = clients.cache.read().await;
        assert_eq!(cache.provider.len(), 3);
        assert!(cache.provider.contains_key(&Duration::from_secs(
            100 + MAX_CACHED_PROVIDER_CLIENTS as u64 + 1
        )));
    }
}
