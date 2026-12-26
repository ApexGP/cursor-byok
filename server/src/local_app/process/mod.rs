//! Controls the Cursor desktop process before and after an explicit takeover.

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
use std::path::PathBuf;
use std::time::Duration;

use tokio::time::{sleep, Instant};

use crate::{Error, Result};

use super::strategy::BackendStrategy;

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod unix;
#[cfg(any(target_os = "windows", test))]
mod windows;

#[cfg(any(target_os = "macos", target_os = "linux"))]
use self::unix as platform;
#[cfg(target_os = "windows")]
use self::windows as platform;

const CURSOR_EXIT_TIMEOUT: Duration = Duration::from_secs(10);
const CURSOR_FORCE_EXIT_TIMEOUT: Duration = Duration::from_secs(5);

pub async fn terminate_cursor() -> Result<()> {
    platform::terminate_platform_cursor().await
}

/// Stops Cursor and waits until its process is gone. Callers that need to
/// patch Cursor's persisted state must use this so Cursor cannot overwrite the
/// write from its in-memory applicationUser snapshot.
pub async fn stop_cursor() -> Result<()> {
    terminate_cursor().await?;
    match wait_for_cursor_exit(CURSOR_EXIT_TIMEOUT).await {
        Ok(()) => Ok(()),
        Err(_) => {
            tracing::warn!(
                "Cursor did not exit after the graceful stop timeout; forcing termination"
            );
            platform::terminate_platform_cursor_forcefully().await?;
            wait_for_cursor_exit(CURSOR_FORCE_EXIT_TIMEOUT).await
        }
    }
}

/// Launches Cursor using the configured backend attachment strategy.
pub async fn launch_cursor(backend_url: &str, strategy: BackendStrategy) -> Result<()> {
    platform::launch_platform_cursor(backend_url, strategy).await
}

pub async fn cursor_running() -> Result<bool> {
    platform::cursor_running_platform().await
}

/// Returns the installed Cursor version, if it can be read without modifying
/// the installation. Used to detect an updater relaunch, which drops the
/// `--test-backend-url` argument and silently sends Agent runs to the official
/// backend.
pub async fn cursor_version() -> Result<Option<String>> {
    platform::cursor_version_platform().await
}

/// Returns the `--test-backend-url` value of the running Cursor process, if
/// any. Used at startup to refresh a stale local URL after a service-port
/// change without touching Cursor launched for other backends.
pub async fn cursor_backend_override() -> Result<Option<String>> {
    platform::backend_override_platform().await
}

/// Returns whether the running Cursor process carries the expected
/// `MOLTEN_GLASS_BACKEND_URL`. `None` means the platform cannot inspect
/// another process's environment (Windows), so the caller must not force a
/// restart based on this value.
pub async fn cursor_has_molten_backend(expected: &str) -> Result<Option<bool>> {
    platform::molten_backend_platform(expected).await
}

pub(super) fn version_from_package_json(text: &str) -> Option<String> {
    serde_json::from_str::<serde_json::Value>(text)
        .ok()?
        .get("version")?
        .as_str()
        .map(str::to_owned)
}

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
pub(super) async fn read_package_version(path: PathBuf) -> Option<String> {
    let text = tokio::fs::read_to_string(path).await.ok()?;
    version_from_package_json(&text)
}

async fn wait_for_cursor_exit(timeout: Duration) -> Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        if !platform::cursor_running_platform().await? {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(Error::Process(
                "Cursor did not exit before the backend restart".into(),
            ));
        }
        sleep(Duration::from_millis(100)).await;
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
mod platform {
    use crate::{local_app::strategy::BackendStrategy, Error, Result};

    pub(super) async fn cursor_version_platform() -> Result<Option<String>> {
        Ok(None)
    }

    pub(super) async fn molten_backend_platform(_expected: &str) -> Result<Option<bool>> {
        Ok(None)
    }

    pub(super) async fn backend_override_platform() -> Result<Option<String>> {
        Err(Error::Config(format!(
            "inspecting the Cursor command line is unsupported on {}",
            std::env::consts::OS
        )))
    }

    pub(super) async fn cursor_running_platform() -> Result<bool> {
        Err(Error::Config(format!(
            "controlling Cursor is unsupported on {}",
            std::env::consts::OS
        )))
    }

    pub(super) async fn terminate_platform_cursor() -> Result<()> {
        Err(Error::Config(format!(
            "terminating Cursor is unsupported on {}",
            std::env::consts::OS
        )))
    }

    pub(super) async fn terminate_platform_cursor_forcefully() -> Result<()> {
        terminate_platform_cursor().await
    }

    pub(super) async fn launch_platform_cursor(
        _backend_url: &str,
        _strategy: BackendStrategy,
    ) -> Result<()> {
        Err(Error::Config(format!(
            "launching Cursor is unsupported on {}",
            std::env::consts::OS
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::version_from_package_json;

    #[test]
    fn reads_version_from_cursor_package_json() {
        assert_eq!(
            version_from_package_json(r#"{"version":"3.31.15"}"#).as_deref(),
            Some("3.31.15")
        );
        assert_eq!(version_from_package_json("{}"), None);
        assert_eq!(version_from_package_json("not json"), None);
    }
}
