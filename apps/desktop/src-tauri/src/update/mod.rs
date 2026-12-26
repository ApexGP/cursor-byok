use std::process::ExitCode;

#[cfg(any(target_os = "windows", test))]
use std::{
    fs,
    io::{Cursor, Read},
    path::Path,
};
#[cfg(target_os = "windows")]
use std::{fs::OpenOptions, io::Write, path::PathBuf, process::Command};

use serde::Serialize;
use tauri::AppHandle;

#[cfg(target_os = "windows")]
use tauri_plugin_updater::UpdaterExt;

#[cfg(any(target_os = "windows", test))]
mod replacement;

#[cfg(target_os = "windows")]
const DEFAULT_PORTABLE_UPDATE_ENDPOINT: &str =
    "https://github.com/ApexGP/cursor-byok/releases/latest/download/portable-latest.json";
#[cfg(any(target_os = "windows", test))]
const WINDOWS_PAYLOAD_NAME: &str = "cursor-byok-desktop.exe";
#[cfg(any(target_os = "windows", test))]
const STAGING_DIR_PREFIX: &str = "cursor-byok-portable-update-";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PortableUpdateInfo {
    version: String,
}

pub fn run_replacement_if_requested() -> Option<ExitCode> {
    #[cfg(target_os = "windows")]
    {
        match replacement::request_from_args() {
            Ok(Some(request)) => return Some(replacement::run(request)),
            Ok(None) => {}
            Err(error) => {
                eprintln!("invalid portable update replacement request: {error}");
                return Some(ExitCode::FAILURE);
            }
        }
    }
    None
}

pub(crate) fn signal_ready_if_requested() -> std::io::Result<()> {
    #[cfg(target_os = "windows")]
    if let Some(path) = replacement::ready_marker_from_args() {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, b"ready")?;
    }
    Ok(())
}

pub(crate) fn cleanup_stale_staging_dirs() {
    #[cfg(target_os = "windows")]
    {
        let active_dir = std::env::current_exe()
            .ok()
            .and_then(|path| path.parent().map(Path::to_path_buf));
        cleanup_stale_staging_dirs_in(&std::env::temp_dir(), active_dir.as_deref());
    }
}

#[cfg(any(target_os = "windows", test))]
fn cleanup_stale_staging_dirs_in(base_dir: &Path, active_dir: Option<&Path>) {
    let Ok(entries) = fs::read_dir(base_dir) else {
        return;
    };
    let canonical_active =
        active_dir.map(|dir| fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf()));

    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !name.starts_with(STAGING_DIR_PREFIX) {
            continue;
        }
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        let path = entry.path();
        let is_active = canonical_active.as_deref().is_some_and(|active| {
            path == active
                || fs::canonicalize(&path)
                    .map(|canonical| canonical == active)
                    .unwrap_or(false)
        });
        if is_active {
            continue;
        }
        let _ = fs::remove_dir_all(&path);
    }
}

#[tauri::command]
pub(crate) async fn check_portable_update(
    app: AppHandle,
) -> Result<Option<PortableUpdateInfo>, String> {
    #[cfg(target_os = "windows")]
    {
        let update = portable_update(&app).await?;
        Ok(update.map(|update| PortableUpdateInfo {
            version: update.version,
        }))
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = app;
        Err("portable updates are only supported on Windows".into())
    }
}

#[tauri::command]
pub(crate) async fn install_portable_update(
    app: AppHandle,
    expected_version: String,
) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        let update = portable_update(&app)
            .await?
            .ok_or_else(|| "the selected update is no longer available".to_string())?;
        if update.version != expected_version {
            return Err(format!(
                "available update changed from {expected_version} to {}",
                update.version
            ));
        }

        let target = std::env::current_exe()
            .map_err(|error| format!("failed to locate the running executable: {error}"))?;
        ensure_target_writable(&target)
            .map_err(|error| format!("the application directory is not writable: {error}"))?;

        let bytes = update
            .download(|_, _| {}, || {})
            .await
            .map_err(|error| format!("failed to download or verify the update: {error}"))?;
        let payload = extract_windows_payload(&bytes)
            .map_err(|error| format!("invalid Windows update archive: {error}"))?;
        let (staging_dir, staged) = stage_payload(&target, &payload)
            .map_err(|error| format!("failed to stage the update: {error}"))?;

        let handshake = staged.with_extension("started");
        let _ = fs::remove_file(&handshake);
        let mut replacement = Command::new(&staged)
            .arg(replacement::APPLY_ARG)
            .arg(replacement::TARGET_ARG)
            .arg(&target)
            .arg(replacement::PID_ARG)
            .arg(std::process::id().to_string())
            .arg(replacement::HANDSHAKE_ARG)
            .arg(&handshake)
            .spawn()
            .map_err(|error| format!("failed to start the update replacement process: {error}"))?;
        wait_for_replacement_start(&mut replacement, &handshake).await?;

        let _ = staging_dir.keep();
        app.exit(0);
        Ok(())
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (app, expected_version);
        Err("portable updates are only supported on Windows".into())
    }
}

#[cfg(any(target_os = "windows", test))]
fn portable_endpoint_from_manifest_url(url: &str) -> Option<String> {
    let mut parsed = url::Url::parse(url).ok()?;
    let prefix = parsed.path().strip_suffix("/latest.json")?;
    let portable_path = format!("{prefix}/portable-latest.json");
    parsed.set_path(&portable_path);
    Some(parsed.into())
}

#[cfg(target_os = "windows")]
fn portable_update_endpoint(app: &AppHandle) -> Result<url::Url, String> {
    let configured = app
        .config()
        .plugins
        .0
        .get("updater")
        .and_then(|updater| updater.get("endpoints"))
        .and_then(serde_json::Value::as_array)
        .and_then(|endpoints| endpoints.first())
        .and_then(serde_json::Value::as_str)
        .and_then(portable_endpoint_from_manifest_url);
    let endpoint = configured
        .as_deref()
        .unwrap_or(DEFAULT_PORTABLE_UPDATE_ENDPOINT);
    endpoint
        .parse()
        .map_err(|error| format!("invalid portable update endpoint: {error}"))
}

#[cfg(target_os = "windows")]
async fn portable_update(app: &AppHandle) -> Result<Option<tauri_plugin_updater::Update>, String> {
    let endpoint = portable_update_endpoint(app)?;
    let updater = app
        .updater_builder()
        .endpoints(vec![endpoint])
        .map_err(|error| format!("failed to configure the updater: {error}"))?
        .build()
        .map_err(|error| format!("failed to initialize the updater: {error}"))?;
    updater
        .check()
        .await
        .map_err(|error| format!("failed to check for updates: {error}"))
}

#[cfg(target_os = "windows")]
async fn wait_for_replacement_start(
    child: &mut std::process::Child,
    handshake: &Path,
) -> Result<(), String> {
    let wait = async {
        loop {
            if handshake.is_file() {
                return Ok(());
            }
            if let Some(status) = child
                .try_wait()
                .map_err(|error| format!("failed to inspect replacement process: {error}"))?
            {
                return Err(format!(
                    "update replacement process exited before it was ready: {status}"
                ));
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    };
    let result = match tokio::time::timeout(std::time::Duration::from_secs(5), wait).await {
        Ok(result) => result,
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err("update replacement process did not become ready".into());
        }
    };
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

#[cfg(target_os = "windows")]
fn ensure_target_writable(target: &Path) -> std::io::Result<()> {
    let parent = target
        .parent()
        .ok_or_else(|| std::io::Error::other("application executable has no parent directory"))?;
    let probe = parent.join(format!(
        ".cursor-byok-update-write-test-{}",
        std::process::id()
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)?;
    file.write_all(b"test")?;
    drop(file);
    fs::remove_file(probe)
}

#[cfg(any(target_os = "windows", test))]
fn extract_windows_payload(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))
        .map_err(|error| format!("failed to open ZIP: {error}"))?;
    if archive.len() != 1 {
        return Err("archive must contain exactly one file".into());
    }
    let mut entry = archive
        .by_index(0)
        .map_err(|error| format!("failed to read ZIP entry: {error}"))?;
    let name = Path::new(entry.name())
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| "archive entry has an invalid file name".to_string())?;
    if name != WINDOWS_PAYLOAD_NAME || entry.is_dir() {
        return Err(format!(
            "expected {WINDOWS_PAYLOAD_NAME}, found {}",
            entry.name()
        ));
    }
    let mut payload = Vec::with_capacity(entry.size() as usize);
    entry
        .read_to_end(&mut payload)
        .map_err(|error| format!("failed to extract executable: {error}"))?;
    if payload.len() < 2 || &payload[..2] != b"MZ" {
        return Err("payload is not a Windows executable".into());
    }
    Ok(payload)
}

#[cfg(target_os = "windows")]
fn stage_payload(target: &Path, payload: &[u8]) -> std::io::Result<(tempfile::TempDir, PathBuf)> {
    let directory = tempfile::Builder::new()
        .prefix(STAGING_DIR_PREFIX)
        .tempdir()?;
    let name = target
        .file_name()
        .ok_or_else(|| std::io::Error::other("application executable has no file name"))?;
    let path = directory.path().join(name);
    fs::write(&path, payload)?;
    Ok((directory, path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn update_zip(name: &str, payload: &[u8]) -> Vec<u8> {
        let mut bytes = Cursor::new(Vec::new());
        {
            let mut archive = zip::ZipWriter::new(&mut bytes);
            archive
                .start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            archive.write_all(payload).unwrap();
            archive.finish().unwrap();
        }
        bytes.into_inner()
    }

    #[test]
    fn extracts_the_single_expected_windows_executable() {
        let bytes = update_zip(WINDOWS_PAYLOAD_NAME, b"MZpayload");
        assert_eq!(extract_windows_payload(&bytes).unwrap(), b"MZpayload");
    }

    #[test]
    fn rejects_unexpected_or_non_executable_payloads() {
        let wrong_name = update_zip("other.exe", b"MZpayload");
        assert!(extract_windows_payload(&wrong_name).is_err());
        let wrong_content = update_zip(WINDOWS_PAYLOAD_NAME, b"not an executable");
        assert!(extract_windows_payload(&wrong_content).is_err());
    }

    #[test]
    fn derives_portable_endpoint_from_manifest_url() {
        assert_eq!(
            portable_endpoint_from_manifest_url(
                "https://github.com/ApexGP/cursor-byok/releases/latest/download/latest.json"
            )
            .as_deref(),
            Some(
                "https://github.com/ApexGP/cursor-byok/releases/latest/download/portable-latest.json"
            )
        );
        assert_eq!(
            portable_endpoint_from_manifest_url(
                "https://example.com/releases/latest.json?channel=stable"
            )
            .as_deref(),
            Some("https://example.com/releases/portable-latest.json?channel=stable")
        );
        assert_eq!(
            portable_endpoint_from_manifest_url("https://example.com/portable-latest.json"),
            None
        );
        assert_eq!(
            portable_endpoint_from_manifest_url("https://example.com/custom.json"),
            None
        );
        assert_eq!(portable_endpoint_from_manifest_url("not a url"), None);
    }

    #[test]
    fn cleanup_removes_stale_staging_dirs_and_preserves_active_and_unrelated_entries() {
        let base = tempfile::tempdir().unwrap();
        let active = base.path().join(format!("{STAGING_DIR_PREFIX}active"));
        let stale = base.path().join(format!("{STAGING_DIR_PREFIX}stale"));
        let unrelated_dir = base.path().join("other-temp-dir");
        let prefixed_file = base.path().join(format!("{STAGING_DIR_PREFIX}file.tmp"));

        fs::create_dir(&active).unwrap();
        fs::write(active.join(WINDOWS_PAYLOAD_NAME), b"active").unwrap();
        fs::create_dir(&stale).unwrap();
        fs::write(stale.join(WINDOWS_PAYLOAD_NAME), b"stale").unwrap();
        fs::create_dir(&unrelated_dir).unwrap();
        fs::write(&prefixed_file, b"keep").unwrap();

        cleanup_stale_staging_dirs_in(base.path(), Some(&active));

        assert!(active.is_dir());
        assert!(!stale.exists());
        assert!(unrelated_dir.is_dir());
        assert!(prefixed_file.is_file());
    }
}
