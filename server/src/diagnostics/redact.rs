//! Redacts credentials, user paths, and email addresses from diagnostic text.

use std::sync::OnceLock;

use regex::Regex;

/// Stateless, deterministic redactor.
///
/// Compiled patterns are shared through a process-wide cache so hot paths only
/// pay for the replacements, not for regex compilation.
pub struct Redactor;

impl Redactor {
    /// Creates a redactor. Pattern compilation happens once per process.
    pub fn new() -> Self {
        Self
    }

    /// Returns a redacted copy of `value`.
    ///
    /// The operation is deterministic and idempotent for already-redacted input.
    pub fn redact(&self, value: &str) -> String {
        let patterns = patterns();
        let mut output = patterns
            .authorization
            .replace_all(value, "[REDACTED]")
            .into_owned();
        output = patterns
            .key_value
            .replace_all(&output, "${prefix}[REDACTED]")
            .into_owned();
        output = patterns.jwt.replace_all(&output, "[REDACTED]").into_owned();
        output = patterns
            .provider_key
            .replace_all(&output, "[REDACTED]")
            .into_owned();
        output = patterns
            .windows_user_path
            .replace_all(&output, "%USERPROFILE%")
            .into_owned();
        output = patterns
            .macos_user_path
            .replace_all(&output, "~")
            .into_owned();
        output = patterns
            .linux_user_path
            .replace_all(&output, "${prefix}~")
            .into_owned();
        patterns.email.replace_all(&output, "[email]").into_owned()
    }
}

impl Default for Redactor {
    fn default() -> Self {
        Self::new()
    }
}

struct Patterns {
    authorization: Regex,
    key_value: Regex,
    jwt: Regex,
    provider_key: Regex,
    windows_user_path: Regex,
    macos_user_path: Regex,
    linux_user_path: Regex,
    email: Regex,
}

fn patterns() -> &'static Patterns {
    static PATTERNS: OnceLock<Patterns> = OnceLock::new();
    PATTERNS.get_or_init(|| Patterns {
        // Authorization values may contain multiple tokens, quoted parameters,
        // commas, and unknown schemes, so consume the entire rest of the line.
        // Over-redacting trailing fields on that line is intentional.
        authorization: Regex::new(
            r#"(?i)(?:\bauthorization["']?\s*[:=][^\r\n]*|\bbearer\s+(?:"[^"\r\n]*"|'[^'\r\n]*'|[^\s,;]+))"#,
        )
        .expect("valid authorization regex"),
        key_value: Regex::new(
            r#"(?i)(?P<prefix>^|[^A-Za-z0-9])["']?(?:api[_-]?key|access[_-]?token|refresh[_-]?token|client[_-]?secret|key|token|password|passwd|secret|jwt)["']?\s*[:=]\s*(?:"[^"\r\n]*"|'[^'\r\n]*'|[^\s,;]+)"#,
        )
        .expect("valid key/value regex"),
        jwt: Regex::new(r"\beyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+")
            .expect("valid jwt regex"),
        provider_key: Regex::new(
            r"(?i)\b(?:(?:sk-|xai-|gsk_)[a-z0-9_-]{6,}|aiza[a-z0-9_-]{10,})",
        )
        .expect("valid provider key regex"),
        windows_user_path: Regex::new(r"(?i)\b[a-z]:[\\/]+users[\\/]+[^\\/\s]+")
            .expect("valid windows path regex"),
        macos_user_path: Regex::new(r"(?i)/users/[^/\s]+").expect("valid macos path regex"),
        // Require a path-start boundary (start of text, delimiter, or empty-authority
        // URI prefix like `file:///home/...` / `sqlite:///home/...`) so nested `/home/`
        // segments inside URLs or repo paths (e.g. `/src/features/home/HomePage.tsx`)
        // are not redacted. Exclude every single-character prefix delimiter from the
        // username class so adjacent delimited paths (e.g. `PATH=/home/a:/home/b`)
        // are all matched.
        linux_user_path: Regex::new(
            r#"(?i)(?P<prefix>^|[\s"'`(\[{<>=:,;|]|://|\bfile://localhost)/home/[^/\s"'`()\[\]{}<>=:,;|&?#]+"#,
        )
        .expect("valid linux path regex"),
        email: Regex::new(r"[A-Za-z0-9._%+\-]+@[A-Za-z0-9.\-]+\.[A-Za-z]{2,}")
            .expect("valid email regex"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_common_credentials_and_user_paths() {
        let input = concat!(
            "Authorization: Bearer sk-live-SENTINEL\n",
            "api_key=abc123 token=def456 ",
            "jwt=eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.signature ",
            r"path C:\Users\alice\AppData\Local ",
            "linux path /home/bob/project ",
            "email report@example.com"
        );
        let output = Redactor::new().redact(input);
        for secret in [
            "SENTINEL",
            "abc123",
            "def456",
            "eyJhbGci",
            "alice",
            "bob",
            "report@example.com",
        ] {
            assert!(!output.contains(secret), "leaked {secret}: {output}");
        }
        assert!(output.contains("[REDACTED]"));
        assert!(output.contains("%USERPROFILE%"));
    }

    #[test]
    fn redacts_url_query_and_macos_paths() {
        let output = Redactor::new()
            .redact("https://example.test/v1?api_key=SENTINEL&x=1 /Users/alice/Library");
        assert!(!output.contains("SENTINEL"), "leaked secret: {output}");
        assert!(!output.contains("alice"), "leaked user: {output}");
        assert!(output.contains("[REDACTED]"));
        assert!(output.contains('~'));
    }

    #[test]
    fn redacts_non_bearer_authorization_schemes() {
        let output = Redactor::new()
            .redact("Authorization: Basic QWxhZGRpbjpvcGVuIHNlc2FtZQ== more context");
        assert!(
            !output.contains("QWxhZGRpbjpvcGVuIHNlc2FtZQ=="),
            "leaked Basic credential: {output}"
        );
        assert!(output.contains("[REDACTED]"));
    }

    #[test]
    fn redacts_multi_token_digest_authorization() {
        let output = Redactor::new().redact(
            r#"Authorization: Digest username="Mufasa", realm="x", response="digest-SENTINEL""#,
        );
        for secret in ["Mufasa", "digest-SENTINEL", "realm"] {
            assert!(!output.contains(secret), "leaked {secret}: {output}");
        }
        assert_eq!(output, "[REDACTED]");
    }

    #[test]
    fn redacts_aws4_authorization() {
        let output = Redactor::new().redact(
            "Authorization: AWS4-HMAC-SHA256 Credential=AKIA-SENTINEL/20261111/us-east-1/s3/aws4_request, SignedHeaders=host, Signature=aws4-SENTINEL",
        );
        for secret in ["AKIA-SENTINEL", "aws4-SENTINEL", "SignedHeaders"] {
            assert!(!output.contains(secret), "leaked {secret}: {output}");
        }
        assert_eq!(output, "[REDACTED]");
    }

    #[test]
    fn redacts_unknown_authorization_scheme() {
        let output = Redactor::new().redact("Authorization: SSWS unknown-SENTINEL, extra=context");
        for secret in ["unknown-SENTINEL", "extra=context", "SSWS"] {
            assert!(!output.contains(secret), "leaked {secret}: {output}");
        }
        assert_eq!(output, "[REDACTED]");
    }

    #[test]
    fn redacts_quoted_json_sensitive_keys() {
        let output = Redactor::new().redact(r#"{"api_key": "json-SENTINEL", "ok": true}"#);
        assert!(
            !output.contains("json-SENTINEL"),
            "leaked JSON key: {output}"
        );
        assert!(output.contains("[REDACTED]"));
    }

    #[test]
    fn redacts_quoted_values_containing_spaces() {
        let output = Redactor::new().redact(r#"password="my secret SENTINEL" next=field"#);
        assert!(
            !output.contains("SENTINEL"),
            "leaked quoted value: {output}"
        );
        assert!(!output.contains("secret SENTINEL"), "leaked tail: {output}");
        assert!(output.contains("[REDACTED]"));
        assert!(output.contains("next=field"), "over-redacted: {output}");
    }

    #[test]
    fn redacts_standalone_provider_keys_and_jwts() {
        let output = Redactor::new().redact(
            "sk-live-standalone xai-key-123456 gsk_abcdefgh AIzaSyABCDEFGHIJK eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.sig",
        );
        for secret in [
            "sk-live-standalone",
            "xai-key-123456",
            "gsk_abcdefgh",
            "AIzaSyABCDEFGHIJK",
            "eyJhbGciOiJIUzI1NiJ9",
        ] {
            assert!(!output.contains(secret), "leaked {secret}: {output}");
        }
    }

    #[test]
    fn redacts_linux_home_paths_across_boundaries() {
        let redactor = Redactor::new();
        let cases = [
            ("/home/alice/project/foo.rs", "~/project/foo.rs"),
            ("/home/alice", "~"),
            ("/home/alice/", "~/"),
            ("at /home/alice/app.rs:10", "at ~/app.rs:10"),
            ("line1\n/home/alice/app.rs", "line1\n~/app.rs"),
            (r#""/home/alice/.ssh/id_rsa""#, r#""~/.ssh/id_rsa""#),
            (r#""/home/alice""#, r#""~""#),
            ("'/home/alice/.bashrc'", "'~/.bashrc'"),
            ("`/home/alice/work`", "`~/work`"),
            ("(/home/alice/x)", "(~/x)"),
            ("(/home/alice)", "(~)"),
            ("[/home/alice/x]", "[~/x]"),
            ("{/home/alice}", "{~}"),
            ("<dir>/home/alice</dir>", "<dir>~</dir>"),
            ("HOME=/home/alice", "HOME=~"),
            ("path:/home/alice/a", "path:~/a"),
            (
                "PATH=/usr/bin:/home/alice/bin:/home/bob",
                "PATH=/usr/bin:~/bin:~",
            ),
            ("dirs=/home/alice,/home/bob", "dirs=~,~"),
            ("cd /home/alice;/home/bob/run", "cd ~;~/run"),
            ("file:///home/alice/foo.rs", "file://~/foo.rs"),
            ("file:///home/alice", "file://~"),
            ("FILE:///HOME/Alice/foo.rs", "FILE://~/foo.rs"),
            (
                "file://localhost/home/alice/foo.rs",
                "file://localhost~/foo.rs",
            ),
            (
                "sqlite:///home/alice/.local/share/cursor-byok/app.db",
                "sqlite://~/.local/share/cursor-byok/app.db",
            ),
            ("/HOME/Alice/work", "~/work"),
            ("/Home/Alice.Smith_01/work", "~/work"),
            (
                "https://example.test/open?dir=/home/alice&line=10",
                "https://example.test/open?dir=~&line=10",
            ),
            (
                "/home/alice/project/src/features/home/HomePage.tsx:85:42",
                "~/project/src/features/home/HomePage.tsx:85:42",
            ),
        ];

        for (input, expected) in cases {
            let output = redactor.redact(input);
            assert_eq!(output, expected, "input: {input}");
            assert_eq!(
                redactor.redact(&output),
                output,
                "redaction not idempotent for: {input}"
            );
        }
    }

    #[test]
    fn preserves_nested_home_segments_in_urls_and_paths() {
        let redactor = Redactor::new();
        let preserved = [
            "http://127.0.0.1:59112/__byok-api__/src/features/home/HomePage.tsx:85:42",
            "/app/src/features/home/useOverview.ts:12",
            "/src/features/home/HomePage.tsx:85:42",
            "src/features/home/HomePage.tsx:85:42",
            "./home/HomePage.tsx:85:42",
            "../home/HomePage.tsx:85:42",
            "http://127.0.0.1:59112/home/HomePage.tsx:85:42",
            "https://example.test/home/dashboard",
            "http://127.0.0.1:59112/#/home/dashboard",
            "http://home/page",
            concat!(
                "TypeError: Cannot read properties of undefined\n",
                "    at HomePage (http://127.0.0.1:59112/__byok-api__/src/features/home/HomePage.tsx:85:42)\n",
                "    at useOverview (http://127.0.0.1:59112/__byok-api__/src/features/home/useOverview.ts:12:5)"
            ),
        ];

        for input in preserved {
            assert_eq!(redactor.redact(input), input, "over-redacted: {input}");
        }

        let mixed = concat!(
            "cwd=/home/alice/cursor-byok\n",
            "    at HomePage (http://127.0.0.1:59112/__byok-api__/src/features/home/HomePage.tsx:85:42)"
        );
        let output = redactor.redact(mixed);
        assert_eq!(
            output,
            concat!(
                "cwd=~/cursor-byok\n",
                "    at HomePage (http://127.0.0.1:59112/__byok-api__/src/features/home/HomePage.tsx:85:42)"
            )
        );
    }
}
