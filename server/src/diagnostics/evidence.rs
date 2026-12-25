//! Basic, non-secret environment evidence for diagnostic reports.

use crate::diagnostics::redact::Redactor;

/// Environment facts included in diagnostic reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaseEvidence {
    pub app_version: String,
    pub platform: String,
    pub arch: String,
    pub cursor_version: Option<String>,
}

/// Collects the base environment evidence.
///
/// `app_version` is passed by the caller because the desktop version differs
/// from the server crate version. `cursor_version` comes from runtime or local
/// Cursor probing and remains `None` when Cursor is not installed.
pub fn collect_base_evidence(app_version: &str, cursor_version: Option<&str>) -> BaseEvidence {
    let redactor = Redactor::new();
    let cursor_version = cursor_version
        .map(str::trim)
        .filter(|version| !version.is_empty())
        .map(|version| redactor.redact(version));
    BaseEvidence {
        app_version: app_version.to_string(),
        platform: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        cursor_version,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collect_base_evidence_uses_caller_version_and_build_target() {
        let evidence = collect_base_evidence("1.2.3", None);
        assert_eq!(evidence.app_version, "1.2.3");
        assert_eq!(evidence.platform, std::env::consts::OS);
        assert_eq!(evidence.arch, std::env::consts::ARCH);
        assert_eq!(evidence.cursor_version, None);
    }

    #[test]
    fn collect_base_evidence_records_detected_cursor_version_and_ignores_blank() {
        let detected = collect_base_evidence("1.2.3", Some(" 3.31.15 "));
        assert_eq!(detected.cursor_version.as_deref(), Some("3.31.15"));

        let blank = collect_base_evidence("1.2.3", Some("   "));
        assert_eq!(blank.cursor_version, None);
    }
}
