//! Pure secret redaction for anything leaving the daemon in panels streams.

use regex::Regex;
use std::sync::OnceLock;

fn bearer_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r#"(?i)bearer\s+[A-Za-z0-9\-_.]{8,}"#).unwrap())
}

fn key_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(r"\b(?:sk|ghp|gho|ghu|ghs|ghr|xoxb|xoxp)[-_][A-Za-z0-9_-]{12,}").unwrap()
    })
}

fn kv_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(r#"(?i)\b(password|token|secret|api_key|apikey)=("[^"]*"|'[^']*'|\S+)"#).unwrap()
    })
}

fn pem_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(r"(?s)-----BEGIN [A-Z ]*PRIVATE KEY-----.+?-----END [A-Z ]*PRIVATE KEY-----")
            .unwrap()
    })
}

/// Redact secrets from a single line of output.
///
/// Covers: bearer tokens, sk-/ghp_-style API keys, password=/token=/secret=
/// values, and PEM private key block contents (replaced wholesale).
pub fn redact(line: &str) -> String {
    let s = bearer_re()
        .replace_all(line, "Bearer [redacted]")
        .to_string();
    let s = key_re().replace_all(&s, "[redacted-key]").to_string();
    let s = kv_re().replace_all(&s, "${1}=[redacted]").to_string();
    pem_re()
        .replace_all(&s, "[redacted-private-key]")
        .to_string()
}

/// Collapse a PEM private key block (whole string) into one marker; anything
/// else falls through to [`redact`].
pub fn redact_pem_block(text: &str) -> String {
    if text.contains("-----BEGIN") && text.contains("PRIVATE KEY") {
        return "[redacted-private-key]".to_string();
    }
    redact(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_bearer_token() {
        assert_eq!(
            redact("Authorization: Bearer abc123XYZ done"),
            "Authorization: Bearer [redacted] done"
        );
    }

    #[test]
    fn redacts_sk_style_keys() {
        assert_eq!(
            redact("key sk-proj-abc123_456 end"),
            "key [redacted-key] end"
        );
        assert_eq!(
            redact("gh token ghp_ABCDEF012345 end"),
            "gh token [redacted-key] end"
        );
    }

    #[test]
    fn redacts_password_values() {
        assert_eq!(redact("password=hunter2 more"), "password=[redacted] more");
        assert_eq!(redact(r#"token="s3cr3t" x"#), "token=[redacted] x");
    }

    #[test]
    fn redacts_private_key_blocks() {
        let pem = "-----BEGIN RSA PRIVATE KEY-----\nMIIBOg...base64\n-----END RSA PRIVATE KEY-----";
        assert_eq!(redact_pem_block(pem), "[redacted-private-key]");
        assert!(redact_pem_block("nothing secret").contains("nothing secret"));
    }

    #[test]
    fn leaves_clean_lines_alone() {
        assert_eq!(redact("git status --short"), "git status --short");
        assert_eq!(redact("passwordless mode ok"), "passwordless mode ok");
    }

    #[test]
    fn redacts_multiple_hits_on_one_line() {
        let out = redact("Bearer tok12345678 sk-live-AAAAAAAA ghp_BBBBBBBBBBBB password=x");
        assert!(
            !out.contains("tok12345678") && !out.contains("AAAAAAAA") && !out.contains("BBBBB")
        );
    }
}
