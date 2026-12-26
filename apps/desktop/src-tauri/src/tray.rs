use tauri::{
    menu::{Menu, MenuItem, PredefinedMenuItem},
    tray::TrayIconBuilder,
    AppHandle, Wry,
};

#[cfg(target_os = "windows")]
use tauri::tray::{MouseButton, MouseButtonState, TrayIconEvent};

use crate::desktop::open_main_window;

const MAIN_TRAY_ID: &str = "main";
const OPEN_MENU_ID: &str = "tray-open";
const QUIT_MENU_ID: &str = "tray-quit";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TrayLocale {
    ZhCn,
    EnUs,
    PtBr,
}

fn resolve_locale(tag: &str) -> TrayLocale {
    let primary = tag
        .trim()
        .split(['-', '_', '.', '@'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    match primary.as_str() {
        "zh" => TrayLocale::ZhCn,
        "pt" => TrayLocale::PtBr,
        _ => TrayLocale::EnUs,
    }
}

fn labels(locale: TrayLocale) -> (&'static str, &'static str) {
    match locale {
        TrayLocale::ZhCn => ("打开 Cursor BYOK", "退出"),
        TrayLocale::EnUs => ("Open Cursor BYOK", "Quit"),
        TrayLocale::PtBr => ("Abrir Cursor BYOK", "Sair"),
    }
}

fn detect_env_locale() -> Option<String> {
    for key in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(value) = std::env::var(key) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

#[cfg(target_os = "macos")]
fn detect_platform_locale() -> Option<String> {
    let output = std::process::Command::new("defaults")
        .args(["read", "-g", "AppleLocale"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let locale = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!locale.is_empty()).then_some(locale)
}

#[cfg(target_os = "windows")]
fn detect_platform_locale() -> Option<String> {
    use windows_sys::Win32::Globalization::GetUserDefaultLocaleName;

    const LOCALE_NAME_MAX_LENGTH: usize = 85;
    let mut buffer = [0u16; LOCALE_NAME_MAX_LENGTH];
    let len = unsafe { GetUserDefaultLocaleName(buffer.as_mut_ptr(), buffer.len() as i32) };
    if len <= 1 {
        return None;
    }
    let len = (len as usize - 1).min(buffer.len());
    let locale = String::from_utf16_lossy(&buffer[..len]);
    let trimmed = locale.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn detect_platform_locale() -> Option<String> {
    None
}

fn detect_system_locale() -> Option<String> {
    detect_env_locale().or_else(detect_platform_locale)
}

fn build_menu(app: &AppHandle, locale: TrayLocale) -> tauri::Result<Menu<Wry>> {
    let (open_label, quit_label) = labels(locale);
    let open = MenuItem::with_id(app, OPEN_MENU_ID, open_label, true, None::<&str>)?;
    let separator = PredefinedMenuItem::separator(app)?;
    let quit = MenuItem::with_id(app, QUIT_MENU_ID, quit_label, true, None::<&str>)?;
    Menu::with_items(app, &[&open, &separator, &quit])
}

pub fn create(app: &AppHandle) -> tauri::Result<()> {
    let locale = detect_system_locale()
        .as_deref()
        .map(resolve_locale)
        .unwrap_or(TrayLocale::EnUs);
    let menu = build_menu(app, locale)?;

    TrayIconBuilder::with_id(MAIN_TRAY_ID)
        .icon(tauri::include_image!("./icons/32x32.png"))
        .tooltip("Cursor BYOK")
        .menu(&menu)
        .show_menu_on_left_click(cfg!(target_os = "macos"))
        .on_menu_event(|app, event| match event.id().as_ref() {
            OPEN_MENU_ID => {
                let _ = open_main_window(app);
            }
            QUIT_MENU_ID => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            #[cfg(target_os = "windows")]
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                let _ = open_main_window(tray.app_handle());
            }

            #[cfg(not(target_os = "windows"))]
            let _ = (tray, event);
        })
        .build(app)?;
    Ok(())
}

pub fn set_locale(app: &AppHandle, locale: &str) -> tauri::Result<()> {
    let Some(tray) = app.tray_by_id(MAIN_TRAY_ID) else {
        return Ok(());
    };
    let menu = build_menu(app, resolve_locale(locale))?;
    tray.set_menu(Some(menu))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_locale_matches_supported_language_tags_and_falls_back_to_en_us() {
        assert_eq!(resolve_locale("zh-CN"), TrayLocale::ZhCn);
        assert_eq!(resolve_locale("zh_Hans"), TrayLocale::ZhCn);
        assert_eq!(resolve_locale("zh_CN.UTF-8"), TrayLocale::ZhCn);
        assert_eq!(resolve_locale("ZH"), TrayLocale::ZhCn);
        assert_eq!(resolve_locale("en-US"), TrayLocale::EnUs);
        assert_eq!(resolve_locale("pt-BR"), TrayLocale::PtBr);
        assert_eq!(resolve_locale("pt"), TrayLocale::PtBr);
        assert_eq!(resolve_locale("pt_PT.UTF-8"), TrayLocale::PtBr);
        assert_eq!(resolve_locale("fr"), TrayLocale::EnUs);
        assert_eq!(resolve_locale("fr-FR"), TrayLocale::EnUs);
        assert_eq!(resolve_locale("C"), TrayLocale::EnUs);
        assert_eq!(resolve_locale(""), TrayLocale::EnUs);
    }

    #[test]
    fn labels_return_localized_open_and_quit_text() {
        assert_eq!(labels(TrayLocale::ZhCn), ("打开 Cursor BYOK", "退出"));
        assert_eq!(labels(TrayLocale::EnUs), ("Open Cursor BYOK", "Quit"));
        assert_eq!(labels(TrayLocale::PtBr), ("Abrir Cursor BYOK", "Sair"));
    }
}
