use std::{
    path::{Path, PathBuf},
    process::ExitCode,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
    time::Duration,
};

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
use std::process::Command;

use tauri::{
    async_runtime::JoinHandle, webview::Color, AppHandle, Manager, RunEvent, WebviewUrl,
    WebviewWindow, WebviewWindowBuilder,
};
use tokio_util::sync::CancellationToken;

#[cfg(dev)]
use cursor_server::config::ConsoleSource;
use cursor_server::{
    local_app::{CaState, CursorHarness},
    store::DesktopSettings,
    App, Config, Result,
};

#[cfg(not(dev))]
use crate::frontend;
use crate::startup::{self, StartupDiagnostics};
use crate::tray;

pub(crate) const MAIN_WINDOW_LABEL: &str = "main";
const AUTOSTART_ARG: &str = "--autostart";

struct DesktopRuntime {
    shutdown: CancellationToken,
    server: Mutex<Option<JoinHandle<Result<()>>>>,
    exiting: AtomicBool,
    server_addr: std::net::SocketAddr,
    harness: CursorHarness,
}

#[tauri::command]
async fn open_ca_install_terminal(
    runtime: tauri::State<'_, DesktopRuntime>,
) -> std::result::Result<(), String> {
    let status = runtime
        .harness
        .status()
        .await
        .map_err(|error| format!("failed to inspect local CA status: {error}"))?;
    if matches!(status.ca, CaState::Missing | CaState::Invalid) {
        return Err("local CA certificate is not initialized".into());
    }
    if status.ca_install_command.is_none() {
        return Err("CA installation terminal is not supported on this platform".into());
    }
    let cert_path = managed_ca_cert_path()?;
    if !cert_path.is_file() {
        return Err("local CA certificate file is missing".into());
    }
    launch_ca_install_terminal(&cert_path)
}

fn managed_ca_cert_path() -> std::result::Result<PathBuf, String> {
    let data_dir = cursor_server::config::managed_data_dir()
        .map_err(|error| format!("failed to resolve local CA directory: {error}"))?;
    Ok(data_dir.join("ca").join("ca.crt"))
}

#[cfg(any(target_os = "macos", test))]
fn shell_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

#[cfg(any(target_os = "macos", test))]
fn macos_ca_install_script(cert_path: &Path) -> String {
    let escaped = shell_single_quote(&cert_path.to_string_lossy());
    format!(
        "#!/bin/sh\nset -x\nsudo security add-trusted-cert -d -r trustRoot -p ssl -k /Library/Keychains/System.keychain {escaped}\n"
    )
}

#[cfg(target_os = "macos")]
fn write_macos_ca_install_script(cert_path: &Path) -> std::io::Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt;

    let dir = cert_path
        .parent()
        .ok_or_else(|| std::io::Error::other("CA certificate path has no parent directory"))?;
    let script_path = dir.join("install-ca.command");
    let temp_path = dir.join(format!(".install-ca.{}.tmp", std::process::id()));
    let script = macos_ca_install_script(cert_path);
    std::fs::write(&temp_path, script.as_bytes())?;
    std::fs::set_permissions(&temp_path, std::fs::Permissions::from_mode(0o700))?;
    std::fs::rename(&temp_path, &script_path)?;
    std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o700))?;
    Ok(script_path)
}

#[cfg(target_os = "macos")]
fn launch_ca_install_terminal(cert_path: &Path) -> std::result::Result<(), String> {
    let script_path = write_macos_ca_install_script(cert_path)
        .map_err(|error| format!("failed to prepare CA install script: {error}"))?;
    let status = Command::new("open")
        .args(["-a", "Terminal"])
        .arg(&script_path)
        .status()
        .map_err(|error| format!("failed to open Terminal: {error}"))?;
    if !status.success() {
        return Err(format!("Terminal exited with status {status}"));
    }
    Ok(())
}

#[cfg(any(target_os = "windows", test))]
fn validate_windows_ca_cert_path(cert_path: &Path) -> std::result::Result<&str, String> {
    let cert = cert_path
        .to_str()
        .ok_or_else(|| "local CA certificate path contains invalid UTF-8".to_string())?;
    if cert.contains(['"', '\r', '\n', '\0']) {
        return Err("local CA certificate path contains unsupported characters".into());
    }
    Ok(cert)
}

#[cfg(target_os = "windows")]
fn launch_ca_install_terminal(cert_path: &Path) -> std::result::Result<(), String> {
    use std::os::windows::process::CommandExt;

    const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
    let cert = validate_windows_ca_cert_path(cert_path)?;
    Command::new("cmd.exe")
        .creation_flags(CREATE_NEW_CONSOLE)
        .env("CURSOR_BYOK_CA_CERT", cert)
        .args(["/D", "/K"])
        .raw_arg("certutil -addstore -f Root \"%CURSOR_BYOK_CA_CERT%\"")
        .spawn()
        .map_err(|error| format!("failed to open Command Prompt: {error}"))?;
    Ok(())
}

#[cfg(any(target_os = "linux", test))]
fn linux_anchor_and_refresh() -> (PathBuf, &'static str) {
    const LINUX_ANCHOR_NAME: &str = "cursor-byok-local-ca.crt";
    if Path::new("/etc/pki/ca-trust/source/anchors").is_dir() {
        (
            PathBuf::from("/etc/pki/ca-trust/source/anchors").join(LINUX_ANCHOR_NAME),
            "sudo cp -- \"$1\" \"$2\" && sudo update-ca-trust extract; exec bash",
        )
    } else if Path::new("/etc/ca-certificates/trust-source/anchors").is_dir() {
        (
            PathBuf::from("/etc/ca-certificates/trust-source/anchors").join(LINUX_ANCHOR_NAME),
            "sudo cp -- \"$1\" \"$2\" && sudo update-ca-trust extract; exec bash",
        )
    } else {
        (
            PathBuf::from("/usr/local/share/ca-certificates").join(LINUX_ANCHOR_NAME),
            "sudo cp -- \"$1\" \"$2\" && sudo update-ca-certificates; exec bash",
        )
    }
}

#[cfg(target_os = "linux")]
fn launch_ca_install_terminal(cert_path: &Path) -> std::result::Result<(), String> {
    const TERMINALS: &[(&str, &[&str])] = &[
        ("x-terminal-emulator", &["-e"]),
        ("gnome-terminal", &["--"]),
        ("konsole", &["-e"]),
        ("xfce4-terminal", &["--execute"]),
        ("alacritty", &["-e"]),
        ("kitty", &[]),
    ];
    let (anchor_path, script) = linux_anchor_and_refresh();
    for (terminal, separator) in TERMINALS {
        let mut process = Command::new(terminal);
        process.args(*separator);
        process
            .arg("bash")
            .arg("-c")
            .arg(script)
            .arg("cursor-byok-ca-install")
            .arg(cert_path)
            .arg(&anchor_path);
        match process.spawn() {
            Ok(_) => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(format!("failed to launch {terminal}: {error}")),
        }
    }
    Err("no supported terminal emulator found".into())
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
fn launch_ca_install_terminal(_cert_path: &Path) -> std::result::Result<(), String> {
    Err("CA installation terminal is not supported on this platform".into())
}

#[tauri::command]
fn set_tray_locale(app: AppHandle, locale: String) -> std::result::Result<(), String> {
    tray::set_locale(&app, &locale)
        .map_err(|error| format!("failed to update tray locale: {error}"))
}

async fn bootstrap(
    config: Config,
    app_handle: AppHandle,
) -> std::result::Result<(DesktopRuntime, DesktopSettings), Box<dyn std::error::Error>> {
    let server = App::new(config).await?;
    #[cfg(not(dev))]
    let server = server.merge_router(frontend::router(app_handle.clone()));
    let listener = server.bind().await?;
    let address = listener.local_addr()?;
    let harness = server.harness();
    harness.set_backend_addr(address);
    if let Err(error) = harness.cleanup_stale_settings().await {
        tracing::warn!(%error, "failed to clean stale Cursor proxy settings");
    }
    if let Err(error) = harness.restore().await {
        tracing::warn!(%error, "failed to restore Cursor takeover at startup");
    }
    let desktop_settings = server.store().desktop_settings().await.unwrap_or_default();
    let shutdown = CancellationToken::new();
    let server_shutdown = shutdown.clone();
    let task = tauri::async_runtime::spawn(async move {
        let result = server.serve_on(listener, server_shutdown).await;
        if let Err(error) = &result {
            tracing::error!(%error, "desktop server stopped unexpectedly");
            app_handle.exit(1);
        }
        result
    });
    Ok((
        DesktopRuntime {
            shutdown,
            server: Mutex::new(Some(task)),
            exiting: AtomicBool::new(false),
            server_addr: address,
            harness,
        },
        desktop_settings,
    ))
}

fn create_main_window(
    app: &AppHandle,
    address: std::net::SocketAddr,
) -> tauri::Result<WebviewWindow> {
    let url = format!("http://{address}/__byok-api__/")
        .parse()
        .expect("local frontend URL");
    let builder = WebviewWindowBuilder::new(app, MAIN_WINDOW_LABEL, WebviewUrl::External(url))
        .title("Cursor BYOK")
        .inner_size(820.0, 558.0)
        .min_inner_size(820.0, 558.0)
        .center()
        .background_color(Color(20, 20, 20, 255))
        .decorations(cfg!(target_os = "macos"))
        .shadow(true)
        .resizable(true)
        .visible(false);

    #[cfg(target_os = "macos")]
    let builder = builder
        .title_bar_style(tauri::TitleBarStyle::Overlay)
        .hidden_title(true);

    builder.build()
}

/// 按需打开主窗口:webview 仅在需要界面时创建,关闭窗口即销毁释放内存。
pub(crate) fn open_main_window(app: &AppHandle) -> tauri::Result<()> {
    if let Some(window) = app.get_webview_window(MAIN_WINDOW_LABEL) {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
        return Ok(());
    }
    let address = app.state::<DesktopRuntime>().server_addr;
    let window = create_main_window(app, address)?;
    window.show()?;
    window.set_focus()?;
    Ok(())
}

pub fn run() -> ExitCode {
    let diagnostics = match StartupDiagnostics::initialize() {
        Ok(diagnostics) => diagnostics,
        Err(error) => {
            startup::report_logging_failure(error.as_ref());
            return ExitCode::FAILURE;
        }
    };
    #[cfg(unix)]
    {
        let open_file_limit = match crate::resource_limits::raise_open_file_limit() {
            Ok(limit) => limit,
            Err(error) => {
                diagnostics.report_fatal(&error);
                return ExitCode::FAILURE;
            }
        };
        tracing::info!(
            requested = crate::resource_limits::REQUESTED_OPEN_FILE_LIMIT,
            previous = open_file_limit.previous,
            effective = open_file_limit.effective,
            hard = open_file_limit.hard,
            "open file limit configured"
        );
    }
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        os = std::env::consts::OS,
        architecture = std::env::consts::ARCH,
        log_directory = %diagnostics.log_directory().display(),
        "desktop starting"
    );

    let started_by_autostart = std::env::args_os().any(|arg| arg == AUTOSTART_ARG);

    let app = tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            open_ca_install_terminal,
            set_tray_locale,
            crate::update::check_portable_update,
            crate::update::install_portable_update,
        ])
        .plugin(tauri_plugin_single_instance::init(|app, args, _| {
            if !args.iter().any(|arg| arg == AUTOSTART_ARG) {
                let _ = open_main_window(app);
            }
        }))
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .setup(move |app| {
            app.handle().plugin(tauri_plugin_autostart::init(
                tauri_plugin_autostart::MacosLauncher::LaunchAgent,
                Some(vec![AUTOSTART_ARG]),
            ))?;
            let config = {
                let mut config = Config::desktop()?;
                // 插件的 minAppVersion 按桌面应用版本判定,而不是内嵌 server 库的版本。
                config.app_version = env!("CARGO_PKG_VERSION").into();
                config
            };
            #[cfg(dev)]
            let config = {
                let mut config = config;
                config.console = Some(ConsoleSource::Proxy(
                    "http://127.0.0.1:1420"
                        .parse()
                        .expect("Vite development URL"),
                ));
                config
            };
            let (runtime, desktop_settings) =
                tauri::async_runtime::block_on(bootstrap(config, app.handle().clone()))?;
            #[cfg(target_os = "macos")]
            app.handle()
                .set_dock_visibility(desktop_settings.show_dock_icon)?;
            app.manage(runtime);
            if desktop_settings.silent_start && started_by_autostart {
                tracing::info!("silent autostart enabled; starting without the main window");
            } else {
                open_main_window(app.handle())?;
            }
            tray::create(app.handle())?;
            crate::update::signal_ready_if_requested()?;
            crate::update::cleanup_stale_staging_dirs();
            Ok(())
        })
        .build(tauri::generate_context!());
    let app = match app {
        Ok(app) => app,
        Err(error) => {
            diagnostics.report_fatal(&error);
            return ExitCode::FAILURE;
        }
    };

    app.run(|app, event| match event {
        // code 为 None 表示所有窗口已被关闭(轻量模式),阻止退出,
        // 转发服务继续在托盘后台运行;code 为 Some 时是显式退出请求。
        RunEvent::ExitRequested { code, api, .. } => match code {
            None => api.prevent_exit(),
            Some(exit_code) => {
                let runtime = app.state::<DesktopRuntime>();
                if !runtime.exiting.swap(true, Ordering::AcqRel) {
                    api.prevent_exit();
                    runtime.shutdown.cancel();
                    let server = runtime
                        .server
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .take();
                    let app = app.clone();
                    tauri::async_runtime::spawn(async move {
                        if let Some(server) = server {
                            match tokio::time::timeout(Duration::from_secs(11), server).await {
                                Ok(Ok(Ok(()))) => {}
                                Ok(Ok(Err(error))) => {
                                    tracing::error!(%error, "desktop server shutdown failed")
                                }
                                Ok(Err(error)) => {
                                    tracing::error!(%error, "desktop server task failed")
                                }
                                Err(_) => tracing::warn!("desktop server shutdown timed out"),
                            }
                        }
                        app.exit(exit_code);
                    });
                }
            }
        },
        #[cfg(target_os = "macos")]
        RunEvent::Reopen {
            has_visible_windows: false,
            ..
        } => {
            let _ = open_main_window(app);
        }
        _ => {}
    });

    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_ca_install_script_quotes_special_path_characters() {
        let path = Path::new("/Users/o'malley $(id) `uname`; rm -rf /ca.crt");
        let script = macos_ca_install_script(path);
        assert!(script.starts_with("#!/bin/sh\nset -x\n"));
        assert!(script.contains(
            "sudo security add-trusted-cert -d -r trustRoot -p ssl -k /Library/Keychains/System.keychain '/Users/o'\\''malley $(id) `uname`; rm -rf /ca.crt'\n"
        ));
    }

    #[test]
    fn windows_ca_cert_path_validation_rejects_control_and_quote_chars() {
        assert!(validate_windows_ca_cert_path(Path::new(
            r"C:\Users\Alice & Bob\.cursor-byok-v3\ca\ca.crt"
        ))
        .is_ok());
        assert!(validate_windows_ca_cert_path(Path::new("C:\\bad\"path\\ca.crt")).is_err());
        assert!(validate_windows_ca_cert_path(Path::new("C:\\bad\npath\\ca.crt")).is_err());
    }

    #[test]
    fn linux_refresh_script_uses_positional_args_without_interpolation() {
        let (anchor, script) = linux_anchor_and_refresh();
        assert_eq!(
            anchor.file_name().and_then(|name| name.to_str()),
            Some("cursor-byok-local-ca.crt")
        );
        assert!(script.contains("sudo cp -- \"$1\" \"$2\""));
    }
}
