//! Finds text that looks like a key or a password. It cannot find every secret.

use regex::{Captures, Regex};
use std::{borrow::Cow, sync::LazyLock};

static SECRET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?s)-----BEGIN [A-Z ]*PRIVATE KEY-----.*?(?:-----END [A-Z ]*PRIVATE KEY-----|\z)",
        r"|\b(?:sk|rk|pk)[-_][A-Za-z0-9_-]{20,}",
        r"|\bgh[pousr]_[A-Za-z0-9]{30,}|\bgithub_pat_[A-Za-z0-9_]{30,}|\bglpat-[A-Za-z0-9_-]{20,}",
        r"|\b(?:AKIA|ASIA)[0-9A-Z]{16}\b|\bAIza[0-9A-Za-z_-]{35}|\bya29\.[0-9A-Za-z_-]{20,}",
        r"|\bxox[abeoprs]-[0-9A-Za-z-]{10,}|\bnpm_[A-Za-z0-9]{30,}|\bhf_[A-Za-z0-9]{30,}|\bfk_[0-9a-f]{64}",
        // Signed and encrypted web tokens. Markdown can put a backslash before `_`.
        r"|\beyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_\\-]*\.[A-Za-z0-9_\\.-]{10,}",
        // A label stays, and its value goes.
        r#"|(?P<label>(?i:\bbearer\s+|://[^\s/:@]+:|(?:password|passwd|passphrase|secret|token|api[_-]?key|access[_-]?key|private[_-]?key)["'`*]*\s*[:=][\s"'`*]*))(?P<value>[^\s"'`<>@$(){}\[\],;]{12,})"#,
    ))
    .expect("the secret pattern is valid")
});

/// A labelled value counts only if it looks random, so that `token: string_value` stays.
fn is_secret(found: &Captures) -> bool {
    found.name("value").is_none_or(|value| {
        let value = value.as_str();
        value.bytes().any(|b| b.is_ascii_digit()) && value.bytes().any(|b| b.is_ascii_alphabetic())
    })
}

pub fn has_secret(text: &str) -> bool {
    SECRET.captures_iter(text).any(|found| is_secret(&found))
}

pub fn redact(text: &str) -> Cow<'_, str> {
    SECRET.replace_all(text, |found: &Captures| {
        if is_secret(found) {
            format!("{}[redacted]", found.name("label").map_or("", |label| label.as_str()))
        } else {
            found[0].to_owned()
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaces_secrets_and_keeps_other_text() {
        for (text, expected) in [
            (format!("use sk-ant-{} now", "a1".repeat(20)), "use [redacted] now"),
            (format!("ghp_{}", "a1B2".repeat(9)), "[redacted]"),
            ("password = hunter2hunter2".into(), "password = [redacted]"),
            ("**Password:** `hunter2hunter2`".into(), "**Password:** `[redacted]`"),
            ("Authorization: Bearer abcdef0123456789".into(), "Authorization: Bearer [redacted]"),
            (format!("token eyJhbGciOiJkaXIi.{0}.{0}\\_{0}.{0}, set up", "a1B2".repeat(5)), "token [redacted], set up"),
            (format!("eyJhbGciOiJkaXIi..{0}.{0}.{0}", "a1B2".repeat(5)), "[redacted]"),
            ("postgres://app:s3cretvalue99@db/x".into(), "postgres://app:[redacted]@db/x"),
            ("-----BEGIN PRIVATE KEY-----\nabc\n-----END PRIVATE KEY-----!".into(), "[redacted]!"),
        ] {
            assert!(has_secret(&text), "{text}");
            assert_eq!(redact(&text), expected);
        }
        for text in ["token: string_value_here", "The password rule needs 12 characters", "sk-learn is a library"] {
            assert!(!has_secret(text), "{text}");
            assert_eq!(redact(text), text);
        }
    }
}
