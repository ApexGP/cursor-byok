//! Unix (macOS & Linux) process control and inspection for the Cursor desktop app.

use std::path::Path;
#[cfg(target_os = "linux")]
use std::process::Stdio;

use tokio::process::Command;

use crate::{
    local_app::{
        paths,
        strategy::{BackendStrategy, MOLTEN_GLASS_BACKEND_URL_ENV, TEST_BACKEND_URL_FLAG},
    },
    Error, Result,
};

use super::read_package_version;

#[cfg(target_os = "macos")]
pub(super) async fn cursor_version_platform() -> Result<Option<String>> {
    if let Ok(output) = Command::new("ps")
        .args(["-axo", "pid=,command="])
        .output()
        .await
    {
        if output.status.success() {
            for line in String::from_utf8_lossy(&output.stdout).lines() {
                let mut parts = line.split_whitespace();
                let _pid = parts.next();
                let Some(executable) = parts.next() else {
                    continue;
                };
                if !executable.ends_with("/Contents/MacOS/Cursor") {
                    continue;
                }
                let Some(package_json) = paths::package_json_from_executable(Path::new(executable))
                else {
                    continue;
                };
                if let Some(version) = read_package_version(package_json).await {
                    return Ok(Some(version));
                }
            }
        }
    }
    for candidate in paths::package_json_candidates() {
        if let Some(version) = read_package_version(candidate).await {
            return Ok(Some(version));
        }
    }
    Ok(None)
}

#[cfg(target_os = "linux")]
pub(super) async fn cursor_version_platform() -> Result<Option<String>> {
    for candidate in paths::package_json_candidates() {
        if let Some(version) = read_package_version(candidate).await {
            return Ok(Some(version));
        }
    }
    if let Ok(output) = Command::new("ps")
        .args(["-axo", "pid=,command="])
        .output()
        .await
    {
        if output.status.success() {
            for line in String::from_utf8_lossy(&output.stdout).lines() {
                let mut parts = line.split_whitespace();
                let _pid = parts.next();
                let Some(executable) = parts.next() else {
                    continue;
                };
                if !(executable.ends_with("/cursor") || executable.ends_with("/Cursor")) {
                    continue;
                }
                let Some(package_json) = paths::package_json_from_executable(Path::new(executable))
                else {
                    continue;
                };
                if let Some(version) = read_package_version(package_json).await {
                    return Ok(Some(version));
                }
            }
        }
    }
    Ok(None)
}

#[cfg(target_os = "macos")]
pub(super) async fn molten_backend_platform(expected: &str) -> Result<Option<bool>> {
    let Some(pid) = cursor_pid_platform().await? else {
        return Ok(Some(false));
    };
    let output = Command::new("ps")
        .args(["eww", "-p", &pid.to_string()])
        .output()
        .await?;
    if !output.status.success() {
        return Err(Error::Process(
            "failed to inspect the Cursor environment".into(),
        ));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    Ok(Some(
        parse_env_value(&text, MOLTEN_GLASS_BACKEND_URL_ENV).as_deref() == Some(expected),
    ))
}

#[cfg(target_os = "linux")]
pub(super) async fn molten_backend_platform(expected: &str) -> Result<Option<bool>> {
    let Some(pid) = cursor_pid_platform().await? else {
        return Ok(Some(false));
    };
    let data = tokio::fs::read(format!("/proc/{pid}/environ")).await?;
    let text = String::from_utf8_lossy(&data).replace('\0', " ");
    Ok(Some(
        parse_env_value(&text, MOLTEN_GLASS_BACKEND_URL_ENV).as_deref() == Some(expected),
    ))
}

async fn cursor_pid_platform() -> Result<Option<u32>> {
    for name in ["Cursor", "cursor"] {
        let output = Command::new("pgrep").args(["-x", name]).output().await?;
        if output.status.success() {
            if let Some(pid) = String::from_utf8_lossy(&output.stdout)
                .lines()
                .next()
                .and_then(|line| line.trim().parse().ok())
            {
                return Ok(Some(pid));
            }
        }
    }
    Ok(None)
}

fn parse_env_value(output: &str, key: &str) -> Option<String> {
    let prefix = format!("{key}=");
    output.split_whitespace().find_map(|part| {
        part.strip_prefix(&prefix)
            .map(|value| value.trim_matches(['"', '\'']).to_owned())
    })
}

pub(super) async fn backend_override_platform() -> Result<Option<String>> {
    let output = Command::new("ps")
        .args(["-axo", "pid=,command="])
        .output()
        .await?;
    if !output.status.success() {
        return Err(Error::Process(
            "failed to inspect the Cursor command line".into(),
        ));
    }
    Ok(parse_backend_override(&String::from_utf8_lossy(
        &output.stdout,
    )))
}

fn parse_backend_override(output: &str) -> Option<String> {
    let flag_prefix = format!("{TEST_BACKEND_URL_FLAG}=");
    for line in output.lines() {
        let mut parts = line.split_whitespace();
        let Some(_pid) = parts.next() else {
            continue;
        };
        let Some(executable) = parts.next() else {
            continue;
        };
        if !matches!(executable, "Cursor" | "cursor")
            && !executable.ends_with("/Cursor")
            && !executable.ends_with("/cursor")
        {
            continue;
        }
        while let Some(part) = parts.next() {
            if part == TEST_BACKEND_URL_FLAG {
                return parts
                    .next()
                    .map(|value| value.trim_matches(['"', '\'']).to_owned());
            }
            if let Some(value) = part.strip_prefix(&flag_prefix) {
                return Some(value.trim_matches(['"', '\'']).to_owned());
            }
        }
    }
    None
}

#[cfg(target_os = "macos")]
pub(super) async fn cursor_running_platform() -> Result<bool> {
    process_running("Cursor").await
}

#[cfg(target_os = "linux")]
pub(super) async fn cursor_running_platform() -> Result<bool> {
    Ok(process_running("cursor").await? || process_running("Cursor").await?)
}

async fn process_running(name: &str) -> Result<bool> {
    let output = Command::new("pgrep").args(["-x", name]).output().await?;
    match output.status.code() {
        Some(0) => {
            for pid in String::from_utf8_lossy(&output.stdout).lines() {
                let Ok(pid) = pid.trim().parse::<u32>() else {
                    continue;
                };
                if pid_is_live(pid).await? {
                    return Ok(true);
                }
            }
            // `pgrep` still reports zombies until their parent reaps them.
            Ok(false)
        }
        Some(1) => Ok(false),
        _ => Err(Error::Process(format!(
            "failed to inspect the {name} process"
        ))),
    }
}

#[cfg(target_os = "linux")]
async fn pid_is_live(pid: u32) -> Result<bool> {
    let stat = match tokio::fs::read_to_string(format!("/proc/{pid}/stat")).await {
        Ok(stat) => stat,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        // If the state cannot be inspected, assume the process is alive rather
        // than launching a second Cursor.
        Err(_) => return Ok(true),
    };
    let state = stat
        .rsplit_once(')')
        .and_then(|(_, rest)| rest.split_whitespace().next());
    Ok(state != Some("Z"))
}

#[cfg(target_os = "macos")]
async fn pid_is_live(pid: u32) -> Result<bool> {
    let output = Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .await?;
    if !output.status.success() {
        return Ok(false);
    }
    let state = String::from_utf8_lossy(&output.stdout);
    let state = state.trim();
    Ok(!state.is_empty() && !state.starts_with('Z'))
}

#[cfg(target_os = "macos")]
pub(super) async fn terminate_platform_cursor() -> Result<()> {
    terminate_unix_process("Cursor").await
}

#[cfg(target_os = "linux")]
pub(super) async fn terminate_platform_cursor() -> Result<()> {
    terminate_unix_process("cursor").await?;
    terminate_unix_process("Cursor").await
}

#[cfg(target_os = "macos")]
pub(super) async fn terminate_platform_cursor_forcefully() -> Result<()> {
    terminate_unix_process_forcefully("Cursor").await
}

#[cfg(target_os = "linux")]
pub(super) async fn terminate_platform_cursor_forcefully() -> Result<()> {
    terminate_unix_process_forcefully("cursor").await?;
    terminate_unix_process_forcefully("Cursor").await
}

async fn terminate_unix_process_forcefully(name: &str) -> Result<()> {
    if !process_running(name).await? {
        return Ok(());
    }
    let terminated = Command::new("pkill")
        .args(["-KILL", "-x", name])
        .status()
        .await?;
    if terminated.success() || terminated.code() == Some(1) {
        Ok(())
    } else {
        Err(Error::Process(format!(
            "failed to force-terminate the {name} process"
        )))
    }
}

async fn terminate_unix_process(name: &str) -> Result<()> {
    if !process_running(name).await? {
        return Ok(());
    }
    let terminated = Command::new("pkill").args(["-x", name]).status().await?;
    if terminated.success() || terminated.code() == Some(1) {
        Ok(())
    } else {
        Err(Error::Process(format!(
            "failed to terminate the {name} process"
        )))
    }
}

#[cfg(target_os = "macos")]
pub(super) async fn launch_platform_cursor(
    backend_url: &str,
    strategy: BackendStrategy,
) -> Result<()> {
    // The glass Settings -> Models page runs in a separate molten engine that
    // reads MOLTEN_GLASS_BACKEND_URL instead of --test-backend-url. Pass both
    // when the strategy attaches a managed local backend.
    let mut command = Command::new("open");
    for (key, value) in strategy.launch_env(backend_url) {
        let entry = format!("{key}={value}");
        command.args(["--env", entry.as_str()]);
    }
    command.args(["-a", "Cursor"]);
    let args = strategy.launch_args(backend_url);
    if !args.is_empty() {
        command.arg("--args").args(args);
    }
    let status = command.status().await?;
    if status.success() {
        Ok(())
    } else {
        Err(Error::Process(format!(
            "failed to launch Cursor with the local backend ({status})"
        )))
    }
}

#[cfg(target_os = "linux")]
pub(super) async fn launch_platform_cursor(
    backend_url: &str,
    strategy: BackendStrategy,
) -> Result<()> {
    let mut command = Command::new("cursor");
    command
        .envs(strategy.launch_env(backend_url))
        .args(strategy.launch_args(backend_url))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = command
        .spawn()
        .map_err(|error| Error::Process(format!("failed to launch Cursor: {error}")))?;
    tokio::spawn(async move {
        let _ = child.wait().await;
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{parse_backend_override, parse_env_value, pid_is_live};
    use crate::local_app::strategy::MOLTEN_GLASS_BACKEND_URL_ENV;

    #[test]
    fn parses_test_backend_url_from_ps_output() {
        let output = "\
  123 /Applications/Cursor.app/Contents/MacOS/Cursor --test-backend-url http://127.0.0.1:59112
  124 /Applications/Cursor.app/Contents/Frameworks/Cursor Helper --type=renderer
";
        assert_eq!(
            parse_backend_override(output).as_deref(),
            Some("http://127.0.0.1:59112")
        );
    }

    #[test]
    fn parses_equals_form_and_ignores_unmanaged_processes() {
        let output = "\
  42 /usr/bin/cursor --test-backend-url=http://127.0.0.1:6000
  43 /usr/bin/other-app --test-backend-url http://127.0.0.1:7000
";
        assert_eq!(
            parse_backend_override(output).as_deref(),
            Some("http://127.0.0.1:6000")
        );
        assert_eq!(parse_backend_override("  44 /usr/bin/Cursor\n"), None);
    }

    #[test]
    fn parses_molten_backend_from_process_environment() {
        let output = "PID COMMAND MOLTEN_GLASS_BACKEND_URL=http://127.0.0.1:59112 OTHER=1";
        assert_eq!(
            parse_env_value(output, MOLTEN_GLASS_BACKEND_URL_ENV).as_deref(),
            Some("http://127.0.0.1:59112")
        );
        assert_eq!(
            parse_env_value("PID COMMAND OTHER=1", MOLTEN_GLASS_BACKEND_URL_ENV),
            None
        );
    }

    #[tokio::test]
    async fn a_zombie_process_is_not_live() {
        let child = std::process::Command::new("sh")
            .args(["-c", "exit 0"])
            .spawn()
            .unwrap();
        let pid = child.id();
        for _ in 0..50 {
            if !pid_is_live(pid).await.unwrap() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(!pid_is_live(pid).await.unwrap());
        // Dropping without waiting leaves the child a zombie until the test
        // process exits, which is exactly the state Cursor can leave behind.
        drop(child);
    }

    #[tokio::test]
    async fn a_running_process_is_live() {
        let mut child = std::process::Command::new("sh")
            .args(["-c", "sleep 5"])
            .spawn()
            .unwrap();
        assert!(pid_is_live(child.id()).await.unwrap());
        let _ = child.kill();
        let _ = child.wait();
    }
}
