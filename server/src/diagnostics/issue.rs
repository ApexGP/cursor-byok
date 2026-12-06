//! Renders the fixed GitHub issue template for a diagnostic report.

use serde_json::Value;

use crate::{
    diagnostics::{
        code::Severity,
        report::{clip_bytes, BundleLink, DiagnosticReport},
    },
    Result,
};

/// Maximum issue body length accepted by the template.
///
/// GitHub returns 500 for prefilled `issues/new` URLs around 7,000 characters,
/// and form encoding can expand a UTF-8 byte to three characters. 1,500 bytes
/// keeps the encoded URL (body + title + labels) below that limit while the
/// full evidence remains in the uploaded bundle.
pub const ISSUE_BODY_LIMIT: usize = 1500;
/// Maximum title length.
pub const ISSUE_TITLE_LIMIT: usize = 120;
/// A bundle URL longer than this is not rendered as a human link; the full
/// value remains in the diagnostic JSON block and the uploaded bundle.
const MAX_RENDERED_BUNDLE_URL: usize = 1000;

/// Fill-in variables for the fixed issue template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueDraft {
    pub title: String,
    pub body: String,
    pub labels: Vec<String>,
}

const TITLE_SUMMARY_CHARS: usize = 80;

/// Renders title, body and labels for a prefilled GitHub issue.
pub fn render_issue(
    report: &DiagnosticReport,
    bundle: Option<&BundleLink>,
    _repository: &str,
) -> Result<IssueDraft> {
    let title = render_title(report);
    let labels = render_labels(report);

    let summary = clip_sentence(first_line(&report.summary), 240);
    let environment = render_environment(report);
    let happened = render_what_happened(report);
    // The bundle link must never be clipped: a truncated URL is a dead link.
    let bundle_slot = render_bundle_slot(bundle);
    let redaction = render_redaction_notes(&report.redaction);

    // Measure the template with an empty JSON slot, then render it once with
    // the fitted JSON. This avoids searching template text for a placeholder
    // that user-controlled slots could also contain.
    let overhead = render_template(
        &summary,
        &environment,
        &happened,
        &bundle_slot,
        &redaction,
        "",
    )
    .len();
    let budget = ISSUE_BODY_LIMIT.saturating_sub(overhead).max(64);
    let diagnostic_json = crate::diagnostics::report::issue_json(report, bundle, budget)?;
    let body = render_template(
        &summary,
        &environment,
        &happened,
        &bundle_slot,
        &redaction,
        &diagnostic_json,
    );
    let body = if body.len() <= ISSUE_BODY_LIMIT {
        body
    } else {
        render_compact_body(report, bundle)?
    };

    Ok(IssueDraft {
        title,
        body,
        labels,
    })
}

/// A URL-safe fallback when the fixed template exceeds the prefill budget.
/// The full evidence remains in the uploaded bundle.
fn render_compact_body(report: &DiagnosticReport, bundle: Option<&BundleLink>) -> Result<String> {
    let summary = clip_sentence(first_line(&report.summary), 120);
    let environment = render_compact_environment(report);
    let bundle_slot = render_compact_bundle_slot(bundle);
    let redaction = "已脱敏并省略敏感内容。";
    let overhead = render_template(&summary, &environment, "", &bundle_slot, redaction, "").len();
    let budget = ISSUE_BODY_LIMIT.saturating_sub(overhead).max(2);
    let diagnostic_json = crate::diagnostics::report::issue_json(report, bundle, budget)?;
    let body = render_template(
        &summary,
        &environment,
        "",
        &bundle_slot,
        redaction,
        &diagnostic_json,
    );
    if body.len() <= ISSUE_BODY_LIMIT {
        return Ok(body);
    }
    // The final fallback still keeps the Markdown bundle link and the
    // machine-readable block so neither the user nor `gh` loses the evidence.
    Ok(format!(
        "<!-- cursor-byok-diagnostic:v1 -->\n## 概要\n{}\n\n## 诊断包\n{}\n\n## 诊断数据\n<!-- CURSOR_BYOK_DIAGNOSTIC_START -->\n```json\n{{\"schemaVersion\":1,\"errorCode\":\"{}\",\"truncated\":true}}\n```\n<!-- CURSOR_BYOK_DIAGNOSTIC_END -->\n",
        clip_sentence(&summary, 80),
        bundle_slot,
        report.error_code,
    ))
}

/// Builds a `https://github.com/<repo>/issues/new` URL for a rendered draft.
pub fn issue_url(repository: &str, draft: &IssueDraft) -> String {
    let repository = repository.trim().trim_matches('/');
    let title = clip_chars(&draft.title, ISSUE_TITLE_LIMIT);
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    serializer.append_pair("title", &title);
    serializer.append_pair("body", &draft.body);
    if !draft.labels.is_empty() {
        serializer.append_pair("labels", &draft.labels.join(","));
    }
    format!(
        "https://github.com/{repository}/issues/new?{}",
        serializer.finish()
    )
}

fn render_title(report: &DiagnosticReport) -> String {
    let summary = first_line(&report.summary);
    let fallback = report
        .error
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("diagnostic report");
    let summary = if summary.is_empty() {
        fallback
    } else {
        summary
    };
    let summary = clip_chars(summary, TITLE_SUMMARY_CHARS);
    clip_chars(
        &format!("[{}] {}", report.error_code, summary),
        ISSUE_TITLE_LIMIT,
    )
}

fn render_labels(report: &DiagnosticReport) -> Vec<String> {
    let mut labels = vec!["diagnostics".to_string(), "auto-report".to_string()];
    labels.push(format!(
        "platform:{}",
        sanitize_label(&report.app.platform, "unknown")
    ));
    labels.push(format!(
        "area:{}",
        sanitize_label(&report.context.area, "unknown")
    ));
    labels.push(format!(
        "severity:{}",
        sanitize_label(severity_label(report.severity), "error")
    ));
    labels
}

fn severity_label(severity: Severity) -> &'static str {
    match severity {
        Severity::Warning => "warning",
        Severity::Error => "error",
        Severity::Fatal => "fatal",
    }
}

fn render_environment(report: &DiagnosticReport) -> String {
    let cursor = report
        .app
        .cursor_version
        .as_deref()
        .map(|version| clip_bytes(version, 40))
        .unwrap_or_else(|| "未知".to_string());
    format!(
        "| 项 | 值 |\n| --- | --- |\n| cursor-byok | {} |\n| Cursor | {} |\n| OS | {} |\n| 模块 | {} |",
        clip_bytes(&report.app.app_version, 40),
        cursor,
        clip_bytes(
            &format!("{} {}", report.app.platform, report.app.arch),
            80
        ),
        clip_bytes(&report.context.area, 60),
    )
}

fn render_compact_environment(report: &DiagnosticReport) -> String {
    let mut parts = vec![
        format!("cursor-byok {}", clip_bytes(&report.app.app_version, 40)),
        clip_bytes(&format!("{} {}", report.app.platform, report.app.arch), 80),
        clip_bytes(&report.context.area, 60),
    ];
    if let Some(cursor) = report.app.cursor_version.as_deref() {
        parts.insert(1, format!("Cursor {}", clip_bytes(cursor, 40)));
    }
    parts.join(" · ")
}

fn render_what_happened(report: &DiagnosticReport) -> String {
    let error = &report.error;
    let mut lines = Vec::new();
    if let Some(kind) = error.get("kind").and_then(Value::as_str) {
        lines.push(format!("- 类型：{}", clip_bytes(kind, 200)));
    }
    if let Some(message) = error.get("message").and_then(Value::as_str) {
        lines.push(format!("- 信息：{}", clip_sentence(message, 800)));
    }
    if let Some(chain) = error.get("chain").and_then(Value::as_array) {
        let items: Vec<&str> = chain.iter().filter_map(Value::as_str).take(5).collect();
        if !items.is_empty() {
            lines.push("- 错误链：".to_string());
            for item in items {
                lines.push(format!("  - {}", clip_sentence(item, 300)));
            }
        }
    }
    if lines.is_empty() {
        "无可用错误详情。".to_string()
    } else {
        lines.join("\n")
    }
}

fn render_bundle_slot(bundle: Option<&BundleLink>) -> String {
    match bundle {
        Some(bundle) => format!(
            "{}\n- SHA-256：`{}`\n- 过期时间：{}（30 天后自动删除）",
            bundle_markdown_link(&bundle.url),
            bundle.sha256,
            bundle
                .expires_at
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        ),
        None => "诊断包将在创建 Issue 前自动上传并附加链接（30 天后自动删除）；本机不保留副本。"
            .to_string(),
    }
}

fn render_compact_bundle_slot(bundle: Option<&BundleLink>) -> String {
    match bundle {
        Some(bundle) => bundle_markdown_link(&bundle.url),
        None => "诊断包将在创建 Issue 前上传（30 天后自动删除）。".to_string(),
    }
}

/// Renders an explicit Markdown link so the URL cannot absorb the following
/// Chinese punctuation as part of an autolink. The URL itself is never
/// truncated; an unusable URL falls back to the JSON block.
fn bundle_markdown_link(url: &str) -> String {
    let url = url.trim();
    let usable = (url.starts_with("https://") || url.starts_with("http://"))
        && url.len() <= MAX_RENDERED_BUNDLE_URL
        && !url
            .chars()
            .any(|character| matches!(character, '<' | '>' | '\n' | '\r'));
    if usable {
        format!("诊断包：[下载诊断包](<{url}>)")
    } else {
        "诊断包链接不可用（地址过长或格式无效）。".to_string()
    }
}

fn render_redaction_notes(redaction: &Value) -> String {
    format!(
        "- 已脱敏：{}\n- 已省略：{}\n- {}",
        redaction_items(redaction, "applied"),
        redaction_items(redaction, "omitted"),
        clip_sentence(
            redaction
                .get("notes")
                .and_then(Value::as_array)
                .and_then(|items| items.first())
                .and_then(Value::as_str)
                .unwrap_or("diagnostic bundle is redacted before upload"),
            200,
        )
    )
}

/// Caps a redaction list by complete items, never by bytes.
fn redaction_items(redaction: &Value, key: &str) -> String {
    const MAX_ITEMS: usize = 6;
    let items = redaction
        .get(key)
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).collect::<Vec<_>>())
        .unwrap_or_default();
    if items.is_empty() {
        return "无".to_string();
    }
    let total = items.len();
    let shown = items
        .into_iter()
        .take(MAX_ITEMS)
        .collect::<Vec<_>>()
        .join("、");
    if total > MAX_ITEMS {
        format!("{shown} 等")
    } else {
        shown
    }
}

#[allow(clippy::too_many_arguments)]
fn render_template(
    summary: &str,
    environment: &str,
    what_happened: &str,
    bundle: &str,
    redaction: &str,
    diagnostic_json: &str,
) -> String {
    let mut sections = vec![format!(
        "<!-- cursor-byok-diagnostic:v1 -->\n## 概要\n{summary}"
    )];
    if !environment.trim().is_empty() {
        sections.push(format!("## 环境\n{environment}"));
    }
    if !what_happened.trim().is_empty() {
        sections.push(format!("## 发生了什么\n{what_happened}"));
    }
    sections.push(
        "## 复现步骤\n未提供。自动报告仅包含脱敏后的运行证据，不包含用户输入或消息正文。"
            .to_string(),
    );
    sections.push(format!(
        "## 诊断数据\n<!-- CURSOR_BYOK_DIAGNOSTIC_START -->\n```json\n{diagnostic_json}\n```\n<!-- CURSOR_BYOK_DIAGNOSTIC_END -->"
    ));
    sections.push(format!("## 诊断包\n{bundle}"));
    sections.push(format!("## 脱敏与缺失说明\n{redaction}"));
    format!("{}\n", sections.join("\n\n"))
}

fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or("").trim()
}

fn clip_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut clipped: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    clipped.push('…');
    clipped
}

/// Truncates at the last complete sentence inside the byte budget and points
/// to the bundle instead of ending mid-word.
fn clip_sentence(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let cut = text[..end]
        .char_indices()
        .filter(|(_, character)| matches!(*character, '。' | '！' | '？' | '.' | '!' | '?' | '\n'))
        .map(|(index, character)| index + character.len_utf8())
        .next_back()
        .unwrap_or(end);
    let mut clipped = text[..cut].trim_end().to_string();
    if clipped.is_empty() {
        return clip_bytes(text, max_bytes);
    }
    clipped.push_str("（已截断，完整内容见诊断包）");
    clipped
}

fn sanitize_label(raw: &str, fallback: &str) -> String {
    let cleaned: String = raw
        .trim()
        .to_lowercase()
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.' | '/') {
                character
            } else {
                '-'
            }
        })
        .collect();
    let cleaned = cleaned.trim_matches('-');
    if cleaned.is_empty() {
        fallback.to_string()
    } else {
        cleaned.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagnostics::{
        code::DiagnosticCode,
        report::test_support::{at, test_report, test_report_with_logs},
    };
    use serde_json::Value;

    fn extract_between_markers(body: &str) -> Option<&str> {
        const START: &str = "<!-- CURSOR_BYOK_DIAGNOSTIC_START -->";
        const END: &str = "<!-- CURSOR_BYOK_DIAGNOSTIC_END -->";
        let after_start = &body[body.find(START)? + START.len()..];
        let after_start = &after_start[after_start.find("```json")? + "```json".len()..];
        let after_start = after_start.trim_start();
        let end = after_start.find(END)?;
        let block = after_start[..end].trim_end();
        let block = block.strip_suffix("```")?.trim();
        Some(block)
    }

    #[test]
    fn issue_body_keeps_markers_and_valid_json_when_truncated() {
        let report = test_report_with_logs(400);
        let body = render_issue(&report, None, "ApexGP/cursor-byok")
            .unwrap()
            .body;
        assert!(
            body.len() <= ISSUE_BODY_LIMIT,
            "body is {} bytes",
            body.len()
        );
        let json = extract_between_markers(&body).unwrap();
        let parsed: Value = serde_json::from_str(json).unwrap();
        assert_eq!(parsed["schemaVersion"], 1);
        assert_eq!(parsed["logs"]["truncated"], true);
        assert!(!body.contains("conv-sentinel"));
        assert!(body.contains("CURSOR_BYOK_DIAGNOSTIC_START"));
        assert!(body.contains("CURSOR_BYOK_DIAGNOSTIC_END"));
    }

    #[test]
    fn sentinel_in_a_slot_does_not_corrupt_the_json_block() {
        let mut report = test_report(DiagnosticCode::Sync);
        report.summary = "__CURSOR_BYOK_DIAGNOSTIC_JSON__ summary".to_string();
        let body = render_issue(&report, None, "ApexGP/cursor-byok")
            .unwrap()
            .body;
        assert!(body.contains("__CURSOR_BYOK_DIAGNOSTIC_JSON__"));
        let parsed: Value = serde_json::from_str(extract_between_markers(&body).unwrap()).unwrap();
        assert_eq!(parsed["schemaVersion"], 1);
        assert!(body.len() <= ISSUE_BODY_LIMIT);
    }

    #[test]
    fn title_contains_code_and_labels_are_stable() {
        let draft = render_issue(
            &test_report(DiagnosticCode::Sync),
            None,
            "ApexGP/cursor-byok",
        )
        .unwrap();
        assert!(draft.title.starts_with("[CB-SYNC-001] "));
        assert!(draft.labels.contains(&"diagnostics".to_string()));
        assert!(draft.labels.contains(&"auto-report".to_string()));
        assert!(draft.labels.contains(&"platform:windows".to_string()));
        assert!(draft.labels.contains(&"area:sync".to_string()));
        assert!(draft.labels.contains(&"severity:error".to_string()));
    }

    #[test]
    fn title_is_capped_at_120_characters() {
        let mut report = test_report(DiagnosticCode::Sync);
        report.summary = "长".repeat(400);
        let draft = render_issue(&report, None, "ApexGP/cursor-byok").unwrap();
        assert!(
            draft.title.chars().count() <= ISSUE_TITLE_LIMIT,
            "title has {} chars",
            draft.title.chars().count()
        );
        assert!(draft.title.starts_with("[CB-SYNC-001] "));
    }

    #[test]
    fn missing_bundle_is_stated_instead_of_fabricating_a_url() {
        let body = render_issue(
            &test_report(DiagnosticCode::Sync),
            None,
            "ApexGP/cursor-byok",
        )
        .unwrap()
        .body;
        assert!(!body.contains("https://diag."));
        assert!(body.contains("上传"));
        let json = extract_between_markers(&body).unwrap();
        let parsed: Value = serde_json::from_str(json).unwrap();
        assert!(parsed.get("bundle").is_none());
    }

    #[test]
    fn bundle_link_is_rendered_into_body_and_json() {
        let bundle = BundleLink {
            url: "https://diag.example/r/r-20261111-0123456789abcdef0123456789abcdef".to_string(),
            sha256: "abc123".to_string(),
            expires_at: at("2026-12-11T12:34:56Z"),
        };
        let body = render_issue(
            &test_report(DiagnosticCode::Sync),
            Some(&bundle),
            "ApexGP/cursor-byok",
        )
        .unwrap()
        .body;
        assert!(body.contains(&format!("](<{}>)", bundle.url)));
        let parsed: Value = serde_json::from_str(extract_between_markers(&body).unwrap()).unwrap();
        assert_eq!(parsed["bundle"]["url"], bundle.url);
        assert_eq!(parsed["bundle"]["sha256"], "abc123");
        assert_eq!(parsed["bundle"]["expiresAt"], "2026-12-11T12:34:56Z");
    }

    #[test]
    fn a_long_bundle_url_is_not_truncated_and_stays_a_markdown_link() {
        let url = format!("https://diag.example/r/{}", "a".repeat(280));
        let bundle = BundleLink {
            url: url.clone(),
            sha256: "abc123".to_string(),
            expires_at: at("2026-12-11T12:34:56Z"),
        };
        let mut report = test_report(DiagnosticCode::Sync);
        report.summary = "summary sentence. ".repeat(50);
        report.error = serde_json::json!({
            "kind": "sync",
            "message": "m".repeat(4_000),
        });
        let body = render_issue(&report, Some(&bundle), "ApexGP/cursor-byok")
            .unwrap()
            .body;
        assert!(
            body.len() <= ISSUE_BODY_LIMIT,
            "body is {} bytes",
            body.len()
        );
        assert!(
            body.contains(&format!("](<{url}>)")),
            "the full URL must survive compaction: {body}"
        );
        assert!(body.contains("CURSOR_BYOK_DIAGNOSTIC_START"));
        let parsed: Value = serde_json::from_str(extract_between_markers(&body).unwrap()).unwrap();
        assert_eq!(parsed["bundle"]["url"], url);
    }

    #[test]
    fn a_long_but_renderable_bundle_url_keeps_the_link() {
        let url = format!("https://diag.example/r/{}", "a".repeat(900));
        let bundle = BundleLink {
            url: url.clone(),
            sha256: "abc123".to_string(),
            expires_at: at("2026-12-11T12:34:56Z"),
        };
        let body = render_issue(
            &test_report(DiagnosticCode::Sync),
            Some(&bundle),
            "ApexGP/cursor-byok",
        )
        .unwrap()
        .body;
        assert!(
            body.len() <= ISSUE_BODY_LIMIT,
            "body is {} bytes",
            body.len()
        );
        assert!(body.contains(&format!("](<{url}>)")), "body: {body}");
    }

    #[test]
    fn redaction_notes_are_cut_at_item_boundaries() {
        let mut report = test_report(DiagnosticCode::Sync);
        report.redaction = serde_json::json!({
            "applied": (0..12).map(|index| format!("field-{index}")).collect::<Vec<_>>(),
            "omitted": (0..12).map(|index| format!("omit-{index}")).collect::<Vec<_>>(),
            "notes": ["a complete note."],
        });
        let body = render_issue(&report, None, "ApexGP/cursor-byok")
            .unwrap()
            .body;
        let section = body.split("## 脱敏与缺失说明").nth(1).unwrap_or("");
        assert!(
            !section.contains('…'),
            "redaction was cut mid-item: {section}"
        );
        assert!(section.contains("等"));
        assert!(!section.contains("field-6"));
    }

    #[test]
    fn compact_body_keeps_the_bundle_link() {
        let bundle = BundleLink {
            url: "https://diag.example/r/r-20261111-0123456789abcdef".to_string(),
            sha256: "abc123".to_string(),
            expires_at: at("2026-12-11T12:34:56Z"),
        };
        let mut report = test_report(DiagnosticCode::Sync);
        report.summary = "摘".repeat(2_000);
        report.error = serde_json::json!({
            "kind": "sqlite",
            "message": "m".repeat(20_000),
            "chain": (0..50).map(|index| format!("chain-{index}-{}", "c".repeat(500))).collect::<Vec<_>>(),
        });
        let body = render_issue(&report, Some(&bundle), "ApexGP/cursor-byok")
            .unwrap()
            .body;
        assert!(
            body.len() <= ISSUE_BODY_LIMIT,
            "body is {} bytes",
            body.len()
        );
        assert!(body.contains(
            "诊断包：[下载诊断包](<https://diag.example/r/r-20261111-0123456789abcdef>)"
        ));
        assert!(body.contains("CURSOR_BYOK_DIAGNOSTIC_START"));
        assert!(
            body.contains("## 环境\ncursor-byok "),
            "compact body should keep a one-line environment summary: {body}"
        );
        assert!(
            !body.contains("## 发生了什么\n\n"),
            "compact body must not leave an empty heading: {body}"
        );
    }

    #[test]
    fn body_never_exceeds_the_limit_with_large_error_slots() {
        let mut report = test_report(DiagnosticCode::Sync);
        report.summary = "摘".repeat(2000);
        report.error = serde_json::json!({
            "kind": "sqlite",
            "message": "m".repeat(20_000),
            "chain": (0..50).map(|index| format!("chain-{index}-{}", "c".repeat(500))).collect::<Vec<_>>(),
            "fingerprint": "sha256:deadbeef",
        });
        let body = render_issue(&report, None, "ApexGP/cursor-byok")
            .unwrap()
            .body;
        assert!(
            body.len() <= ISSUE_BODY_LIMIT,
            "body is {} bytes",
            body.len()
        );
        let parsed: Value = serde_json::from_str(extract_between_markers(&body).unwrap()).unwrap();
        assert_eq!(parsed["schemaVersion"], 1);
    }

    #[test]
    fn issue_url_encodes_title_body_and_labels() {
        let draft = render_issue(
            &test_report(DiagnosticCode::Sync),
            None,
            "ApexGP/cursor-byok",
        )
        .unwrap();
        let url = issue_url("ApexGP/cursor-byok", &draft);
        assert!(url.starts_with("https://github.com/ApexGP/cursor-byok/issues/new?"));
        let parsed = url::Url::parse(&url).unwrap();
        let pairs: std::collections::HashMap<String, String> =
            parsed.query_pairs().into_owned().collect();
        assert_eq!(pairs["title"], draft.title);
        assert_eq!(pairs["body"], draft.body);
        assert_eq!(pairs["labels"], draft.labels.join(","));
    }

    #[test]
    fn issue_url_stays_below_githubs_prefill_limit_for_unicode() {
        let draft = IssueDraft {
            title: format!("[CB-APP-001] {}", "🚀".repeat(120)),
            body: "中".repeat(500),
            labels: vec![
                "diagnostics".into(),
                "auto-report".into(),
                "platform:windows".into(),
                "area:sync".into(),
                "severity:error".into(),
            ],
        };
        let url = issue_url("ApexGP/cursor-byok", &draft);
        assert!(
            url.chars().count() < 6900,
            "url is {} chars",
            url.chars().count()
        );
    }

    #[test]
    fn issue_url_normalizes_the_repository_slug() {
        let draft = IssueDraft {
            title: "[CB-APP-001] test".to_string(),
            body: "body".to_string(),
            labels: vec!["diagnostics".to_string()],
        };
        assert_eq!(
            issue_url("/ApexGP/cursor-byok/", &draft),
            issue_url("ApexGP/cursor-byok", &draft)
        );
    }
}
