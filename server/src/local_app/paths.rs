//! Resolves platform-specific Cursor user data and installation paths.

use std::path::{Path, PathBuf};

use crate::{Error, Result};

/// Base `Cursor/User` directory for persisted Cursor settings and state.
pub(crate) fn cursor_user_dir() -> Result<PathBuf> {
    let home = dirs::home_dir()
        .ok_or_else(|| Error::Config("cannot resolve user home directory".into()))?;
    match std::env::consts::OS {
        "macos" => Ok(home.join("Library/Application Support/Cursor/User")),
        "windows" => Ok(std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData/Roaming"))
            .join("Cursor/User")),
        "linux" => Ok(std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"))
            .join("Cursor/User")),
        platform => Err(Error::Config(format!(
            "Cursor local integration is unsupported on {platform}"
        ))),
    }
}

/// Returns Cursor's `User/settings.json` path.
pub(crate) fn settings_path() -> Result<PathBuf> {
    Ok(cursor_user_dir()?.join("settings.json"))
}

/// Returns Cursor's `User/globalStorage/state.vscdb` path.
pub(crate) fn state_db_path() -> Result<PathBuf> {
    Ok(cursor_user_dir()?.join("globalStorage/state.vscdb"))
}

/// Returns candidate Cursor executable paths on the current platform.
pub(crate) fn cursor_executable_candidates() -> Vec<PathBuf> {
    match std::env::consts::OS {
        "macos" => vec![PathBuf::from(
            "/Applications/Cursor.app/Contents/MacOS/Cursor",
        )],
        "linux" => vec![
            PathBuf::from("/usr/share/cursor/cursor"),
            PathBuf::from("/opt/Cursor/cursor"),
            PathBuf::from("/opt/cursor/cursor"),
        ],
        "windows" => windows_cursor_executable().into_iter().collect(),
        _ => Vec::new(),
    }
}

/// Returns candidate `resources/app/package.json` paths on the current platform.
pub(crate) fn package_json_candidates() -> Vec<PathBuf> {
    match std::env::consts::OS {
        "macos" => vec![PathBuf::from(
            "/Applications/Cursor.app/Contents/Resources/app/package.json",
        )],
        "linux" => vec![
            PathBuf::from("/usr/share/cursor/resources/app/package.json"),
            PathBuf::from("/opt/Cursor/resources/app/package.json"),
            PathBuf::from("/opt/cursor/resources/app/package.json"),
        ],
        "windows" => cursor_executable_candidates()
            .into_iter()
            .filter_map(|executable| package_json_from_executable(&executable))
            .collect(),
        _ => Vec::new(),
    }
}

/// Derives Cursor's `resources/app/package.json` path from a running executable path.
pub(crate) fn package_json_from_executable(executable: &Path) -> Option<PathBuf> {
    let raw = executable.to_string_lossy();
    if let Some(bundle) = raw.strip_suffix("/Contents/MacOS/Cursor") {
        return Some(PathBuf::from(bundle).join("Contents/Resources/app/package.json"));
    }
    let parent = executable.parent()?;
    Some(parent.join("resources").join("app").join("package.json"))
}

fn windows_cursor_executable() -> Option<PathBuf> {
    windows_cursor_executable_from(std::env::var_os("LOCALAPPDATA").map(PathBuf::from))
}

fn windows_cursor_executable_from(local_app_data: Option<PathBuf>) -> Option<PathBuf> {
    local_app_data.map(|local| local.join("Programs").join("cursor").join("Cursor.exe"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derives_package_json_from_macos_linux_and_windows_executables() {
        assert_eq!(
            package_json_from_executable(Path::new(
                "/Applications/Cursor.app/Contents/MacOS/Cursor"
            )),
            Some(PathBuf::from(
                "/Applications/Cursor.app/Contents/Resources/app/package.json"
            ))
        );
        assert_eq!(
            package_json_from_executable(Path::new("/opt/Cursor/cursor")),
            Some(PathBuf::from("/opt/Cursor/resources/app/package.json"))
        );
        let windows_exe =
            windows_cursor_executable_from(Some(PathBuf::from("C:/Users/dev/AppData/Local")))
                .expect("windows executable");
        assert_eq!(
            windows_exe,
            PathBuf::from("C:/Users/dev/AppData/Local")
                .join("Programs")
                .join("cursor")
                .join("Cursor.exe")
        );
        assert_eq!(
            package_json_from_executable(&windows_exe),
            Some(
                PathBuf::from("C:/Users/dev/AppData/Local")
                    .join("Programs")
                    .join("cursor")
                    .join("resources")
                    .join("app")
                    .join("package.json")
            )
        );
    }

    #[test]
    fn settings_and_state_db_share_cursor_user_directory() {
        let user_dir = cursor_user_dir().expect("cursor user dir");
        assert_eq!(settings_path().unwrap(), user_dir.join("settings.json"));
        assert_eq!(
            state_db_path().unwrap(),
            user_dir.join("globalStorage/state.vscdb")
        );
    }
}
