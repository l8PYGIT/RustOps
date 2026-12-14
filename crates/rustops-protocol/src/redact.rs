/// Redacts credentials, tokens, passwords, and PEM keys from a single log line before sending to clients.
pub fn redact_log_line(line: &str, known_secrets: &[String]) -> String {
    let mut out = line.to_owned();

    // 1. Mask exact known secret values first (min len 4 to avoid masking trivial digits).
    for secret in known_secrets {
        if secret.len() >= 4 && out.contains(secret.as_str()) {
            out = out.replace(secret.as_str(), "[REDACTED]");
        }
    }

    // 2. Mask PEM private key headers/footers.
    if out.contains("BEGIN") && out.contains("PRIVATE KEY") {
        return "[REDACTED PRIVATE KEY]".to_owned();
    }

    // 3. Mask Bearer / Basic authorization tokens.
    for prefix in ["Bearer ", "bearer ", "Basic ", "basic "] {
        if let Some(idx) = out.find(prefix) {
            let start = idx + prefix.len();
            let end = out[start..]
                .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';'))
                .map(|rel| start + rel)
                .unwrap_or(out.len());
            if end > start {
                out.replace_range(start..end, "[REDACTED]");
            }
        }
    }

    // 4. Mask KEY=value / KEY: value patterns for sensitive keys.
    let sensitive_keys = [
        "PASSWORD",
        "PASSWD",
        "SECRET",
        "TOKEN",
        "API_KEY",
        "APIKEY",
        "PRIVATE_KEY",
        "DATABASE_URL",
        "BOT_TOKEN",
    ];
    let upper = out.to_ascii_uppercase();
    for key in sensitive_keys {
        if let Some(pos) = upper.find(key) {
            let after_key = pos + key.len();
            let tail = &out[after_key..];
            if let Some(sep_offset) = tail.find(['=', ':']) {
                let val_start = after_key + sep_offset + 1;
                let trimmed_offset = out[val_start..]
                    .find(|c: char| !c.is_whitespace())
                    .map(|o| val_start + o)
                    .unwrap_or(out.len());
                let val_end = out[trimmed_offset..]
                    .find(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '&'))
                    .map(|rel| trimmed_offset + rel)
                    .unwrap_or(out.len());
                if val_end > trimmed_offset {
                    out.replace_range(trimmed_offset..val_end, "[REDACTED]");
                    break;
                }
            }
        }
    }

    out
}

/// Redacts multi-line log output line-by-line so a single sensitive line does not clobber adjacent lines.
pub fn redact_multiline_logs(text: &str, known_secrets: &[String]) -> String {
    text.lines()
        .map(|line| redact_log_line(line, known_secrets))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_bearer_env_secrets_pem_and_known_values() {
        assert_eq!(
            redact_log_line("Authorization: Bearer eyJhbGciOi.secret.sig", &[]),
            "Authorization: Bearer [REDACTED]"
        );
        assert_eq!(
            redact_log_line("env BOT_TOKEN=123456:ABC-DEF-xyz loaded", &[]),
            "env BOT_TOKEN=[REDACTED] loaded"
        );
        assert_eq!(
            redact_log_line("-----BEGIN OPENSSH PRIVATE KEY-----", &[]),
            "[REDACTED PRIVATE KEY]"
        );
        assert_eq!(
            redact_log_line(
                "connected with supersecretvalue99",
                &["supersecretvalue99".into()]
            ),
            "connected with [REDACTED]"
        );
    }

    #[test]
    fn redact_multiline_preserves_non_sensitive_lines() {
        let raw = "panic: failed to start\nTOKEN=my_secret_tok_123\n-----BEGIN PRIVATE KEY-----\nexited with code 1";
        let redacted = redact_multiline_logs(raw, &["my_secret_tok_123".into()]);
        assert!(redacted.contains("panic: failed to start"));
        assert!(redacted.contains("exited with code 1"));
        assert!(!redacted.contains("my_secret_tok_123"));
        assert!(redacted.contains("[REDACTED PRIVATE KEY]"));
    }
}
