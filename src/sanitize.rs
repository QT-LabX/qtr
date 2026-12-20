/// Redacts likely credentials/secrets and truncates strings to a small byte bound.
/// This is defense-in-depth; callers must still avoid passing secrets in prompts.
pub fn sanitize_and_truncate(input: &str, max_bytes: usize) -> String {
    let redacted = redact_secrets(input);
    truncate_utf8(&redacted, max_bytes)
}

pub fn redact_secrets(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_private_key = false;

    for line in input.split_inclusive('\n') {
        let trimmed = line.trim();
        if trimmed.contains("-----BEGIN ") && trimmed.contains("PRIVATE KEY-----") {
            in_private_key = true;
            out.push_str("[REDACTED_PRIVATE_KEY]\n");
            continue;
        }
        if in_private_key {
            if trimmed.contains("-----END ") && trimmed.contains("PRIVATE KEY-----") {
                in_private_key = false;
            }
            continue;
        }

        let sanitized_line = redact_line_tokens(line);
        out.push_str(&sanitized_line);
    }

    out
}

fn redact_line_tokens(line: &str) -> String {
    let mut result = redact_key_value_secrets(line);
    result = redact_bearer(&result);
    result = redact_prefixed_token(&result, "sk-", 16);
    result = redact_prefixed_token(&result, "ghp_", 16);
    result = redact_prefixed_token(&result, "github_pat_", 16);
    result = redact_prefixed_token(&result, "AKIA", 16);
    result
}

fn redact_key_value_secrets(line: &str) -> String {
    let lower = line.to_ascii_lowercase();
    let sensitive_keys = [
        "api_key",
        "apikey",
        "openai_api_key",
        "anthropic_api_key",
        "password",
        "passwd",
        "secret",
        "access_token",
        "refresh_token",
        "auth_token",
        "client_secret",
        "private_key",
    ];

    for key in sensitive_keys {
        let mut search_from = 0;
        while let Some(pos) = lower[search_from..].find(key) {
            let abs = search_from + pos;
            let after = abs + key.len();
            let rest = &line[after..];
            let sep_match = rest
                .chars()
                .next()
                .is_some_and(|c| c == '=' || c == ':' || c == '"' || c == '\'');
            if sep_match && rest.contains(['=', ':']) {
                // Keep the key name and separator, redact the remainder of the value segment.
                if let Some(delim_offset) = rest.find(['=', ':']) {
                    let prefix_end = after + delim_offset + 1;
                    let value_part = &line[prefix_end..];
                    let trimmed_ws_len = value_part.len() - value_part.trim_start().len();
                    let val_start = prefix_end + trimmed_ws_len;
                    let mut val_end = val_start;
                    let chars: Vec<(usize, char)> = line[val_start..].char_indices().collect();
                    if let Some(&(_, first)) = chars.first() {
                        if first == '"' || first == '\'' {
                            val_end = val_start + 1;
                            for &(idx, ch) in chars.iter().skip(1) {
                                val_end = val_start + idx + ch.len_utf8();
                                if ch == first {
                                    break;
                                }
                            }
                        } else {
                            for &(idx, ch) in &chars {
                                if ch.is_whitespace() || ch == ',' || ch == ';' || ch == '}' {
                                    break;
                                }
                                val_end = val_start + idx + ch.len_utf8();
                            }
                        }
                    }
                    if val_end > val_start {
                        let mut out = String::with_capacity(line.len());
                        out.push_str(&line[..val_start]);
                        out.push_str("[REDACTED]");
                        out.push_str(&line[val_end..]);
                        return out;
                    }
                }
            }
            search_from = after;
        }
    }

    line.to_string()
}

fn redact_bearer(line: &str) -> String {
    let lower = line.to_ascii_lowercase();
    let needle = "bearer ";
    if let Some(pos) = lower.find(needle) {
        let val_start = pos + needle.len();
        let mut val_end = val_start;
        for (idx, ch) in line[val_start..].char_indices() {
            if ch.is_whitespace() || ch == '"' || ch == '\'' || ch == ',' || ch == ';' || ch == '}'
            {
                break;
            }
            val_end = val_start + idx + ch.len_utf8();
        }
        if val_end > val_start && &line[val_start..val_end] != "[REDACTED]" {
            let mut out = String::with_capacity(line.len());
            out.push_str(&line[..val_start]);
            out.push_str("[REDACTED]");
            out.push_str(&line[val_end..]);
            return out;
        }
    }
    line.to_string()
}

fn redact_prefixed_token(line: &str, prefix: &str, min_total_len: usize) -> String {
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    while i < line.len() {
        if let Some(rel) = line[i..].find(prefix) {
            let start = i + rel;
            let boundary_ok = start == 0
                || !line[..start]
                    .chars()
                    .next_back()
                    .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
            let mut end = start;
            for (idx, ch) in line[start..].char_indices() {
                if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                    end = start + idx + ch.len_utf8();
                } else {
                    break;
                }
            }
            if boundary_ok && end - start >= min_total_len {
                out.push_str(&line[i..start]);
                out.push_str("[REDACTED_TOKEN]");
                i = end;
                continue;
            }
            let next = start + prefix.len();
            out.push_str(&line[i..next]);
            i = next;
        } else {
            out.push_str(&line[i..]);
            break;
        }
    }
    out
}

pub fn truncate_utf8(input: &str, max_bytes: usize) -> String {
    if input.len() <= max_bytes {
        return input.to_string();
    }
    let marker = "...[truncated]";
    if max_bytes <= marker.len() {
        return marker[..max_bytes].to_string();
    }
    let mut end = max_bytes - marker.len();
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = String::with_capacity(end + marker.len());
    out.push_str(&input[..end]);
    out.push_str(marker);
    out
}

pub fn truncate_utf8_tail(input: &str, max_bytes: usize) -> String {
    if input.len() <= max_bytes {
        return input.to_string();
    }
    let marker = "...[earlier output omitted]\n";
    if max_bytes <= marker.len() {
        return marker[marker.len() - max_bytes..].to_string();
    }
    let mut start = input.len() - (max_bytes - marker.len());
    while start < input.len() && !input.is_char_boundary(start) {
        start += 1;
    }
    let mut out = String::with_capacity(marker.len() + (input.len() - start));
    out.push_str(marker);
    out.push_str(&input[start..]);
    out
}

/// Builds a bounded, secret-redacted failure excerpt from both stdout and stderr.
/// Prefers explicit error/FAIL lines plus the tail (where Jest, tsc, npm, and flutter print summaries).
pub fn sanitize_failure_snippet(stdout: &str, stderr: &str, max_bytes: usize) -> String {
    let mut parts = Vec::new();
    let out_clean = redact_secrets(stdout);
    let err_clean = redact_secrets(stderr);
    if !out_clean.trim().is_empty() {
        parts.push(out_clean.trim().to_string());
    }
    if !err_clean.trim().is_empty() {
        parts.push(err_clean.trim().to_string());
    }
    let merged = parts.join("\n");
    if merged.len() <= max_bytes {
        return merged;
    }

    let lines: Vec<&str> = merged.lines().collect();
    let is_key_line = |line: &str| {
        let t = line.trim_start();
        let lower = t.to_ascii_lowercase();
        t.starts_with("FAIL ")
            || t.starts_with("FAIL:")
            || t.starts_with("● ")
            || t.starts_with("✕ ")
            || t.starts_with("✗ ")
            || t.starts_with("✖ ")
            || t.starts_with("not ok ")
            || t.starts_with("Test Suites:")
            || t.starts_with("Tests:")
            || lower.contains("error ts")
            || lower.contains("assertionerror")
            || lower.contains("err_assertion")
            || lower.contains("syntaxerror")
            || lower.contains("typeerror")
            || lower.contains("referenceerror")
            || lower.contains("rangeerror")
            || lower.contains("command not found")
            || lower.contains("not found")
            || lower.contains("no pubspec.yaml")
            || lower.starts_with("error:")
            || lower.starts_with("expected:")
            || lower.starts_with("actual:")
            || lower.contains("failed:")
    };

    let mut key_excerpt = String::new();
    let key_budget = max_bytes / 2;
    for line in &lines {
        if !is_key_line(line) {
            continue;
        }
        let clipped = truncate_utf8(line.trim_end(), key_budget.min(220));
        let candidate_len =
            key_excerpt.len() + usize::from(!key_excerpt.is_empty()) + clipped.len();
        if candidate_len > key_budget {
            break;
        }
        if !key_excerpt.is_empty() {
            key_excerpt.push('\n');
        }
        key_excerpt.push_str(&clipped);
    }

    // Strip trailing `npm error ...` boilerplate when real test/compiler diagnostics exist,
    // so the tail keeps the actual failing test output instead of npm wrapper lines.
    let tail_source = if !key_excerpt.is_empty() {
        let trimmed_lines: Vec<&str> = lines
            .iter()
            .copied()
            .rev()
            .skip_while(|l| {
                let t = l.trim_start();
                t.is_empty() || t.starts_with("npm error") || t.starts_with("npm ERR!")
            })
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        if trimmed_lines.is_empty() {
            merged.clone()
        } else {
            trimmed_lines.join("\n")
        }
    } else {
        merged.clone()
    };

    let tail_budget = max_bytes.saturating_sub(if key_excerpt.is_empty() {
        0
    } else {
        key_excerpt.len() + 2
    });
    let tail = truncate_utf8_tail(&tail_source, tail_budget.max(max_bytes / 2));

    if key_excerpt.is_empty() {
        return tail;
    }
    // Avoid repeating key lines if they already appear verbatim in the tail.
    let all_in_tail = key_excerpt.lines().all(|l| tail.contains(l));
    if all_in_tail {
        return truncate_utf8_tail(&tail_source, max_bytes);
    }
    let combined = format!("{key_excerpt}\n\n{tail}");
    truncate_utf8_tail(&combined, max_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_common_secret_formats() {
        let raw = "OPENAI_API_KEY=sk-1234567890abcdefghijklmnop\nAuthorization: Bearer eyJhbGciOiJIUzI1NiJ9.abc\npassword=\"supersecret\"\n-----BEGIN RSA PRIVATE KEY-----\nabc\n-----END RSA PRIVATE KEY-----\nok=hello\n";
        let clean = redact_secrets(raw);
        assert!(!clean.contains("sk-1234567890"));
        assert!(!clean.contains("eyJhbGciOiJIUzI1NiJ9"));
        assert!(!clean.contains("supersecret"));
        assert!(!clean.contains("BEGIN RSA PRIVATE KEY"));
        assert!(clean.contains("[REDACTED]"));
        assert!(clean.contains("[REDACTED_PRIVATE_KEY]"));
        assert!(clean.contains("ok=hello"));
    }

    #[test]
    fn truncates_safely_on_utf8_boundary() {
        let s = "hello 🌍 world — extra padding!";
        // "hello " = 6 bytes, "🌍" = 4 bytes (6..10), marker = 14 bytes.
        // max_bytes = 22 => 22 - 14 = 8 lands inside the 4-byte emoji.
        let t = truncate_utf8(s, 22);
        assert!(t.len() <= 22);
        assert!(t.ends_with("...[truncated]"));
        assert_eq!(t, "hello ...[truncated]");
    }

    #[test]
    fn failure_snippet_preserves_fail_and_tail_over_pass_prefix() {
        let mut stdout = String::new();
        for i in 0..80 {
            stdout.push_str(&format!("PASS src/module_{i}/ok.spec.ts\n"));
        }
        stdout.push_str("FAIL src/tenant/tenant.spec.ts\n");
        stdout.push_str("  ● TenantContext › rejects spoofed role\n");
        stdout.push_str("    expect(received).toEqual(expected)\n");
        stdout.push_str("Test Suites: 1 failed, 80 passed, 81 total\n");
        stdout.push_str("Tests:       1 failed, 200 passed, 201 total\n");
        let stderr = "npm error Lifecycle script test failed with error code 1\n";

        let snippet = sanitize_failure_snippet(&stdout, stderr, 600);
        assert!(snippet.len() <= 600);
        assert!(snippet.contains("FAIL src/tenant/tenant.spec.ts"));
        assert!(snippet.contains("Test Suites: 1 failed"));
    }

    #[test]
    fn failure_snippet_preserves_node_test_failure_over_npm_boilerplate() {
        let mut stdout = String::new();
        for i in 0..60 {
            stdout.push_str(&format!("✔ passing test {i} (1.2ms)\n"));
        }
        stdout.push_str("✖ blocks resubmission after uncertain POST failure (4.1ms)\n");
        stdout
            .push_str("  AssertionError [ERR_ASSERTION]: Expected values to be strictly equal:\n");
        stdout.push_str("  expected: true\n");
        stdout.push_str("  actual: false\n");
        let stderr = "npm error Lifecycle script `test` failed with error:\nnpm error code 1\nnpm error path /tmp/repo/apps/enterprise-web\nnpm error workspace @auto/enterprise-web@0.0.1\nnpm error command failed\nnpm error command sh -c node --test test/*.test.mjs\n";

        let snippet = sanitize_failure_snippet(&stdout, stderr, 480);
        assert!(snippet.len() <= 480);
        assert!(snippet.contains("✖ blocks resubmission after uncertain POST failure"));
        assert!(snippet.contains("AssertionError"));
    }
}
