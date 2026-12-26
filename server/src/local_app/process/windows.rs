//! Windows process control and inspection for the Cursor desktop app.

#[cfg(target_os = "windows")]
use std::{path::PathBuf, time::Duration};

#[cfg(target_os = "windows")]
use tokio::{process::Command, time::sleep};

#[cfg(target_os = "windows")]
use crate::{
    local_app::{paths, strategy::BackendStrategy},
    Error, Result,
};

#[cfg(target_os = "windows")]
use super::read_package_version;

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[cfg(target_os = "windows")]
fn hide_console(command: &mut Command) {
    command.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(target_os = "windows")]
pub(super) async fn cursor_version_platform() -> Result<Option<String>> {
    for candidate in paths::package_json_candidates() {
        if tokio::fs::try_exists(&candidate).await.unwrap_or(false) {
            if let Some(version) = read_package_version(candidate).await {
                return Ok(Some(version));
            }
        }
    }
    Ok(None)
}

#[cfg(target_os = "windows")]
pub(super) async fn molten_backend_platform(_expected: &str) -> Result<Option<bool>> {
    Ok(None)
}

#[cfg(target_os = "windows")]
pub(super) async fn backend_override_platform() -> Result<Option<String>> {
    // tasklist cannot expose the full command line. The startup reconciler
    // therefore treats Windows as "unknown" and leaves Cursor untouched.
    Ok(None)
}

#[cfg(target_os = "windows")]
pub(super) async fn cursor_running_platform() -> Result<bool> {
    let mut list = Command::new("tasklist");
    hide_console(&mut list);
    let processes = list
        .args(["/FI", "IMAGENAME eq Cursor.exe", "/NH", "/FO", "CSV"])
        .output()
        .await?;
    if !processes.status.success() {
        return Err(Error::Process(
            "failed to inspect the Cursor.exe process".into(),
        ));
    }
    Ok(String::from_utf8_lossy(&processes.stdout)
        .to_ascii_lowercase()
        .contains("cursor.exe"))
}

#[cfg(target_os = "windows")]
pub(super) async fn terminate_platform_cursor() -> Result<()> {
    if !cursor_running_platform().await? {
        return Ok(());
    }
    let mut last_failure = None;
    for attempt in 0..3 {
        let mut kill = Command::new("taskkill");
        hide_console(&mut kill);
        let output = kill
            .args(["/F", "/T", "/IM", "Cursor.exe"])
            .output()
            .await?;
        // taskkill returns non-zero when a child has already exited, when only
        // some instances matched, or when Cursor is elevated. The goal is that
        // no Cursor.exe remains, so re-check instead of trusting the code.
        if taskkill_outcome(output.status.success(), cursor_running_platform().await?)
            == KillOutcome::Done
        {
            return Ok(());
        }
        let detail = describe_process_failure(output.status.code(), &output.stdout, &output.stderr);
        tracing::debug!(
            attempt = attempt + 1,
            %detail,
            "taskkill did not stop Cursor"
        );
        last_failure = Some(detail);
        if attempt < 2 {
            sleep(Duration::from_millis(200)).await;
        }
    }
    Err(Error::Process(match last_failure {
        Some(detail) => format!(
            "failed to terminate the Cursor.exe process ({detail}); close Cursor manually or run Cursor BYOK with the same privilege level"
        ),
        None => "failed to terminate the Cursor.exe process".into(),
    }))
}

#[cfg(target_os = "windows")]
pub(super) async fn terminate_platform_cursor_forcefully() -> Result<()> {
    // The Windows path already uses `taskkill /F /T` on every attempt.
    terminate_platform_cursor().await
}

#[cfg(target_os = "windows")]
pub(super) async fn launch_platform_cursor(
    backend_url: &str,
    strategy: BackendStrategy,
) -> Result<()> {
    let envs = strategy.launch_env(backend_url);
    let args = strategy.launch_args(backend_url);
    if let Some(executable) = existing_windows_executable().await {
        let mut child = Command::new(executable)
            .envs(envs)
            .args(args)
            .spawn()
            .map_err(|error| Error::Process(format!("failed to launch Cursor: {error}")))?;
        tokio::spawn(async move {
            let _ = child.wait().await;
        });
        return Ok(());
    }
    let mut command = Command::new("cmd");
    hide_console(&mut command);
    let status = command
        .envs(envs)
        .args(["/C", "start", "", "Cursor.exe"])
        .args(args)
        .status()
        .await?;
    if status.success() {
        Ok(())
    } else {
        Err(Error::Process(format!(
            "failed to launch Cursor with the local backend ({status})"
        )))
    }
}

#[cfg(target_os = "windows")]
async fn existing_windows_executable() -> Option<PathBuf> {
    for candidate in paths::cursor_executable_candidates() {
        if tokio::fs::try_exists(&candidate).await.unwrap_or(false) {
            return Some(candidate);
        }
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KillOutcome {
    Done,
    Retry,
}

/// A non-zero taskkill exit code is not fatal when Cursor is already gone.
/// Races with Cursor's own updater and partial child failures both produce
/// non-zero exits even though the stop succeeded.
fn taskkill_outcome(success: bool, still_running: bool) -> KillOutcome {
    if success || !still_running {
        KillOutcome::Done
    } else {
        KillOutcome::Retry
    }
}

fn describe_process_failure(exit_code: Option<i32>, stdout: &[u8], stderr: &[u8]) -> String {
    let mut detail = match exit_code {
        Some(code) => format!("taskkill exited with {code}"),
        None => "taskkill was terminated by a signal".to_string(),
    };
    for (label, bytes) in [("stdout", stdout), ("stderr", stderr)] {
        let text = String::from_utf8_lossy(bytes).replace(['\r', '\n'], " ");
        let text = text.trim();
        if !text.is_empty() {
            detail.push_str(&format!(
                "; {label}: {}",
                text.chars().take(300).collect::<String>()
            ));
        }
    }
    detail
}

#[cfg(test)]
mod tests {
    use super::{describe_process_failure, taskkill_outcome, KillOutcome};

    #[test]
    fn taskkill_exit_code_does_not_override_the_process_state() {
        assert_eq!(taskkill_outcome(false, false), KillOutcome::Done);
        assert_eq!(taskkill_outcome(false, true), KillOutcome::Retry);
        assert_eq!(taskkill_outcome(true, false), KillOutcome::Done);
        assert_eq!(taskkill_outcome(true, true), KillOutcome::Done);
    }

    #[test]
    fn taskkill_failure_detail_keeps_exit_code_and_reason() {
        let detail = describe_process_failure(
            Some(128),
            b"",
            b"ERROR: The process \"Cursor.exe\" not found.\r\n",
        );
        assert!(detail.contains("128"));
        assert!(detail.contains("not found"));
        assert!(!detail.contains('\n'));
    }
}
