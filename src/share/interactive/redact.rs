//! Best-effort redaction for terminal text shown to holders of a shared link.
//! This is deliberately conservative. It cannot prove arbitrary output is safe;
//! callers still need to bound output and decide whether command output is shown.

use std::{path::Path, sync::LazyLock};

use regex::Regex;

const MAX_BYTES: usize = 256 * 1024;
const REDACTED: &str = "[REDACTED]";
const OMITTED: &str = "[output omitted: too large]";

static PRIVATE_KEY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----.*?-----END [A-Z0-9 ]*PRIVATE KEY-----")
        .expect("private-key regex")
});
static OPEN_PRIVATE_KEY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----.*").expect("open private-key regex")
});
static HEADER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)(\b(?:authorization|proxy-authorization|cookie|set-cookie|x-api-key)\s*:\s*)[^\r\n"']+"#)
        .expect("sensitive-header regex")
});
static BEARER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(\b(?:bearer|basic)\s+)[A-Za-z0-9._~+/=-]{6,}").expect("bearer regex")
});
static SHELL_FLAG: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)(--(?:password|passwd|pass|(?:access[-_]?|auth[-_]?|api[-_]?|refresh[-_]?)?token|api[-_]?key|secret|auth(?:orization)?|credential|client-secret|cookie)(?:=|\s+))(?:\\"[^\r\n]*?\\"|"(?:\\.|[^"\\\r\n])*"|'[^'\r\n]*'|[^\s;|&"']+)"#)
        .expect("shell-flag regex")
});
static CURL_USER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)((?:^|[ \t])(?:-u|--user|--proxy-user)(?:=|[ \t]+))(?:(?:"[^"\r\n]*:[^"\r\n]*")|(?:'[^'\r\n]*:[^'\r\n]*')|(?:[^\s;|&]+:[^\s;|&]+))"#)
        .expect("curl-user regex")
});
static JSON_FIELD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)((?:"[^"]*(?:secret|token|password|passwd|api[_-]?key|auth|credential|cookie)[^"]*"|'[^']*(?:secret|token|password|passwd|api[_-]?key|auth|credential|cookie)[^']*')\s*:\s*)(?:"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|[^\s,}\]]+)"#)
        .expect("json-field regex")
});
static ASSIGNMENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)(\b[A-Z0-9_]*(?:SECRET|TOKEN|PASSWORD|PASSWD|API[_-]?KEY|AUTH|CREDENTIAL|COOKIE)[A-Z0-9_]*\s*[:=]\s*)(?:\\"[^\r\n]*?\\"|"(?:\\.|[^"\\\r\n])*"|'[^'\r\n]*'|[^\s,;}&"']+)"#)
        .expect("assignment regex")
});
static URL_USERINFO: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b([a-z][a-z0-9+.-]*://)[^/@\s:]+:[^/@\s]+@").expect("url-userinfo regex")
});
static URL_QUERY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)([?&](?:[A-Za-z0-9_.-]*(?:secret|token|password|passwd|api[_-]?key|auth|credential|session|signature|sig|access[_-]?key)[A-Za-z0-9_.-]*|key|code)=)[^&#\s]+")
        .expect("url-query regex")
});
static SHARE_PATH: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(/s/)[0-9a-f]{32}\b").expect("share-path regex"));
static KNOWN_TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(?:sk-(?:proj-)?[A-Za-z0-9_-]{12,}|gh[pousr]_[A-Za-z0-9_]{20,}|github_pat_[A-Za-z0-9_]{20,}|(?:AKIA|ASIA)[A-Z0-9]{16}|xox[baprs]-[A-Za-z0-9-]{12,})\b")
        .expect("known-token regex")
});
static JWT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\b")
        .expect("jwt regex")
});
static HOME_PREFIX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)(?:/(?:home|users)/[^/\s;|&"'<>`#():\[\]{}]+|/root\b|[A-Z]:\\Users\\[^\\\s;|&"'<>`#():\[\]{}]+)"#)
        .expect("home-prefix regex")
});

pub(super) fn scrub(text: &str, root: &Path) -> String {
    if text.len() > MAX_BYTES {
        return OMITTED.to_owned();
    }
    let mut clean = strip_terminal_controls(text);
    clean = PRIVATE_KEY.replace_all(&clean, REDACTED).into_owned();
    clean = OPEN_PRIVATE_KEY.replace_all(&clean, REDACTED).into_owned();
    clean = HEADER.replace_all(&clean, "${1}[REDACTED]").into_owned();
    clean = BEARER.replace_all(&clean, "${1}[REDACTED]").into_owned();
    clean = CURL_USER.replace_all(&clean, "${1}[REDACTED]").into_owned();
    clean = SHELL_FLAG
        .replace_all(&clean, "${1}[REDACTED]")
        .into_owned();
    clean = JSON_FIELD
        .replace_all(&clean, "${1}\"[REDACTED]\"")
        .into_owned();
    clean = ASSIGNMENT
        .replace_all(&clean, "${1}[REDACTED]")
        .into_owned();
    clean = URL_USERINFO
        .replace_all(&clean, "${1}[REDACTED]@")
        .into_owned();
    clean = URL_QUERY.replace_all(&clean, "${1}[REDACTED]").into_owned();
    clean = SHARE_PATH
        .replace_all(&clean, "${1}[REDACTED]")
        .into_owned();
    clean = KNOWN_TOKEN.replace_all(&clean, REDACTED).into_owned();
    clean = JWT.replace_all(&clean, REDACTED).into_owned();

    let project = root.to_string_lossy();
    if root.is_absolute() && project.len() > 1 {
        clean = clean.replace(project.as_ref(), "[project]");
    }
    for variable in ["HOME", "USERPROFILE"] {
        if let Some(home) = std::env::var_os(variable) {
            let home = home.to_string_lossy();
            let home = home.trim_end_matches(['/', '\\']);
            if home.len() > 2 {
                clean = mask_literal_home(&clean, home);
            }
        }
    }
    clean = HOME_PREFIX.replace_all(&clean, "[home]").into_owned();
    if clean.len() > MAX_BYTES {
        OMITTED.to_owned()
    } else {
        clean
    }
}

fn mask_literal_home(text: &str, home: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut copied = 0;
    for (at, _) in text.match_indices(home) {
        let before = text[..at].chars().next_back();
        let after = text[at + home.len()..].chars().next();
        let embedded =
            before.is_some_and(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '/' | '\\'));
        let extends_name = after.is_some_and(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '-'));
        if embedded || extends_name {
            continue;
        }
        result.push_str(&text[copied..at]);
        result.push_str("[home]");
        copied = at + home.len();
    }
    result.push_str(&text[copied..]);
    result
}

fn strip_terminal_controls(text: &str) -> String {
    #[derive(Clone, Copy)]
    enum State {
        Plain,
        Escape,
        Csi,
        Osc,
        OscEscape,
        String,
        StringEscape,
    }
    let mut output = String::with_capacity(text.len());
    let mut state = State::Plain;
    for character in text.chars() {
        state = match state {
            State::Plain => match character {
                '\u{1b}' => State::Escape,
                '\u{9b}' => State::Csi,
                '\u{9d}' => State::Osc,
                '\u{90}' => State::String,
                '\n' | '\t' => {
                    output.push(character);
                    State::Plain
                }
                ch if ch.is_control()
                    || matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') =>
                {
                    State::Plain
                }
                ch => {
                    output.push(ch);
                    State::Plain
                }
            },
            State::Escape => match character {
                '[' => State::Csi,
                ']' => State::Osc,
                'P' | 'X' | '^' | '_' => State::String,
                _ => State::Plain,
            },
            State::Csi => {
                if character == '\u{1b}' {
                    State::Escape
                } else if ('@'..='~').contains(&character) {
                    State::Plain
                } else {
                    State::Csi
                }
            }
            State::Osc => match character {
                '\u{7}' | '\u{9c}' => State::Plain,
                '\u{1b}' => State::OscEscape,
                _ => State::Osc,
            },
            State::OscEscape => {
                if character == '\\' {
                    State::Plain
                } else {
                    State::Osc
                }
            }
            State::String => {
                if character == '\u{9c}' {
                    State::Plain
                } else if character == '\u{1b}' {
                    State::StringEscape
                } else {
                    State::String
                }
            }
            State::StringEscape => {
                if character == '\\' {
                    State::Plain
                } else {
                    State::String
                }
            }
        };
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> &'static Path {
        Path::new("/work/project")
    }

    #[test]
    fn preserves_ordinary_commands_unicode_and_newlines() {
        let text = "cargo test --workspace\n你好, build passed\nhttps://example.com/?q=hello&monkey=banana";
        assert_eq!(scrub(text, root()), text);
    }

    #[test]
    fn removes_terminal_controls_and_bidi() {
        let text = "\u{1b}[31mred\u{1b}[0m\n\u{1b}]0;private title\u{7}done\r\u{202e}!\n\u{1b}Psecret\u{1b}\\ok";
        assert_eq!(scrub(text, root()), "red\ndone!\nok");
        assert_eq!(scrub("before\u{1b}]unclosed secret", root()), "before");
    }

    #[test]
    fn hides_shell_flags_headers_assignments_and_json() {
        let text = "curl --token abc123 --api-key='a b' -H 'Authorization: Bearer hidden123'\nAPI_KEY=abc SECRET: secret AUTH_TOKEN=xyz\n{\"password\":\"jsonsecret\",\"ok\":42}\nCookie: session=private";
        let clean = scrub(text, root());
        for secret in [
            "abc123",
            "a b",
            "hidden123",
            "secret",
            "xyz",
            "jsonsecret",
            "session=private",
        ] {
            assert!(!clean.contains(secret), "{clean}");
        }
        assert!(clean.contains("--token [REDACTED]"));
        assert!(clean.contains("\"ok\":42"));
    }

    #[test]
    fn preserves_shell_wrappers_and_masks_common_credentials_once() {
        let line = r#"/usr/bin/zsh -lc "API_TOKEN=abc#456 curl --access-token \"two words\" -H 'Authorization: Bearer abcdef' --password=xyz""#;
        let expected = r#"/usr/bin/zsh -lc "API_TOKEN=[REDACTED] curl --access-token [REDACTED] -H 'Authorization: [REDACTED]' --password=[REDACTED]""#;
        assert_eq!(scrub(line, root()), expected);
        assert_eq!(scrub(expected, root()), expected);
    }

    #[test]
    fn hides_url_credentials_sensitive_queries_and_share_paths() {
        let text = "https://alice:password@example.com/a?access_token=hidden&lang=zh mysql://dbuser:dbpassword@db.example/data postgresql://u:p@localhost/db https://site.test/s/0123456789abcdef0123456789abcdef/";
        let clean = scrub(text, root());
        assert!(!clean.contains("alice:password"));
        assert!(!clean.contains("dbpassword"));
        assert!(!clean.contains("postgresql://u:p@"));
        assert!(!clean.contains("hidden"));
        assert!(!clean.contains("0123456789abcdef"));
        assert!(clean.contains("lang=zh"));
    }

    #[test]
    fn hides_curl_user_and_proxy_user_passwords_without_hiding_plain_user() {
        let text =
            "curl -u alice:password --proxy-user='proxy:secret' --user bob https://example.com";
        let clean = scrub(text, root());
        assert!(!clean.contains("alice:password"));
        assert!(!clean.contains("proxy:secret"));
        assert!(clean.contains("--user bob"));
    }

    #[test]
    fn hides_private_keys_known_tokens_and_home_paths() {
        let text = "-----BEGIN RSA PRIVATE KEY-----\nprivate material\n-----END RSA PRIVATE KEY-----\nsk-proj-abcdefghijklmnopqrstuvwxyz123456\nAKIAABCDEFGHIJKLMNOP\n/work/project/src/main.rs /home/alice/.ssh/key /root/.aws/credentials";
        let clean = scrub(text, root());
        for secret in [
            "private material",
            "sk-proj-",
            "AKIA",
            "/work/project",
            "/home/alice",
            "/root/.aws",
        ] {
            assert!(!clean.contains(secret), "{clean}");
        }
        assert!(clean.contains("[project]/src/main.rs"));
        assert!(clean.contains("[home]/.ssh/key"));
        assert!(clean.contains("[home]/.aws/credentials"));
    }

    #[test]
    fn home_paths_keep_workflow_help_status_and_shell_syntax() {
        let text = "cat /home/alice/.agents/skills/workflow/SKILL.md; workflow --version; workflow status\nworkflow is /home/alice/.local/bin/workflow";
        let expected = "cat [home]/.agents/skills/workflow/SKILL.md; workflow --version; workflow status\nworkflow is [home]/.local/bin/workflow";
        assert_eq!(scrub(text, Path::new("/work/other")), expected);
        assert_eq!(scrub(expected, Path::new("/work/other")), expected);
    }

    #[test]
    fn masks_only_home_or_project_prefix_across_platforms() {
        let project = Path::new("/home/alice/Workspace/workflow");
        assert_eq!(
            scrub(
                "cd /home/alice/Workspace/workflow; cat /home/alice/.config/workflow/status.json | head",
                project,
            ),
            "cd [project]; cat [home]/.config/workflow/status.json | head"
        );
        assert_eq!(
            scrub("cat /Users/maya/Documents/help.md; workflow --help", root()),
            "cat [home]/Documents/help.md; workflow --help"
        );
        assert_eq!(
            scrub(
                r"type C:\Users\Alice\Documents\help.txt&&workflow status",
                root()
            ),
            r"type [home]\Documents\help.txt&&workflow status"
        );
    }

    #[test]
    fn literal_custom_home_is_bounded_to_a_path_component() {
        assert_eq!(
            mask_literal_home(
                "cat /srv/profile/help.md; echo /srv/profile-work",
                "/srv/profile",
            ),
            "cat [home]/help.md; echo /srv/profile-work"
        );
        assert_eq!(
            mask_literal_home(
                r#"type "C:\Users\Jane Doe\Documents\help.txt"; workflow status"#,
                r"C:\Users\Jane Doe",
            ),
            r#"type "[home]\Documents\help.txt"; workflow status"#
        );
    }

    #[test]
    fn bounds_large_output_and_incomplete_private_key() {
        assert_eq!(scrub(&"x".repeat(MAX_BYTES + 1), root()), OMITTED);
        assert_eq!(scrub("-----BEGIN PRIVATE KEY-----\nabc", root()), REDACTED);
    }
}
