use std::collections::BTreeMap;
use std::fmt::Write as _;

fn encode_zed_path(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        let safe = byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'_' | b'.');
        if safe {
            out.push(byte as char);
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

fn clean_relative_path(file_path: &str) -> Option<String> {
    let trimmed = file_path.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('/')
        || trimmed.contains('\\')
        || trimmed.contains('\0')
    {
        return None;
    }
    let stripped = trimmed.strip_prefix("./").unwrap_or(trimmed);
    let mut clean_parts = Vec::new();
    for seg in stripped.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return None;
        }
        clean_parts.push(seg);
    }
    if clean_parts.is_empty() {
        return None;
    }
    Some(clean_parts.join("/"))
}

/// Builds a `zed://file/<abs-path>[:<line>]` URI using `repo_map` (`repo_full_name`, then `project`).
pub fn zed_file_url(
    repo_map: &BTreeMap<String, String>,
    repo_full_name: &str,
    project: &str,
    file_path: &str,
    line: Option<i32>,
) -> Option<String> {
    let repo_key = repo_full_name.trim();
    let project_key = project.trim();
    let checkout_dir = (!repo_key.is_empty())
        .then(|| repo_map.get(repo_key))
        .flatten()
        .or_else(|| {
            (!project_key.is_empty())
                .then(|| repo_map.get(project_key))
                .flatten()
        })?
        .trim();
    if checkout_dir.is_empty() || !checkout_dir.starts_with('/') || checkout_dir.contains('\0') {
        return None;
    }

    let rel = clean_relative_path(file_path)?;
    let base = checkout_dir.trim_end_matches('/');
    let joined = if base.is_empty() {
        format!("/{rel}")
    } else {
        format!("{base}/{rel}")
    };
    let encoded = encode_zed_path(&joined);
    match line.filter(|&n| n > 0) {
        Some(n) => Some(format!("zed://file{encoded}:{n}")),
        None => Some(format!("zed://file{encoded}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zed_file_url_table() {
        let mut map = BTreeMap::new();
        map.insert(
            "rustatian/krakozhia".to_string(),
            "/Users/valery/projects/krakozhia/".to_string(),
        );
        map.insert(
            "krakozhia".to_string(),
            "/Users/valery/fallback/krakozhia".to_string(),
        );

        map.insert(
            "relative/repo".to_string(),
            "projects/krakozhia".to_string(),
        );
        map.insert("root/repo".to_string(), "/".to_string());

        struct ZedCase {
            name: &'static str,
            repo: &'static str,
            project: &'static str,
            file_path: &'static str,
            line: Option<i32>,
            expected: Option<&'static str>,
        }

        let cases = [
            ZedCase {
                name: "prefers repo_full_name over project and appends positive line",
                repo: "rustatian/krakozhia",
                project: "krakozhia",
                file_path: "desktop/src/ui/shell.rs",
                line: Some(42),
                expected: Some(
                    "zed://file/Users/valery/projects/krakozhia/desktop/src/ui/shell.rs:42",
                ),
            },
            ZedCase {
                name: "falls back to project slug and omits zero or negative line",
                repo: "other/repo",
                project: "krakozhia",
                file_path: "./README.md",
                line: Some(0),
                expected: Some("zed://file/Users/valery/fallback/krakozhia/README.md"),
            },
            ZedCase {
                name: "supports root checkout dir",
                repo: "root/repo",
                project: "",
                file_path: "etc/file.rs",
                line: Some(-5),
                expected: Some("zed://file/etc/file.rs"),
            },
            ZedCase {
                name: "encodes spaces, hash, question, percent, and unicode cleanly",
                repo: "",
                project: "krakozhia",
                file_path: "docs/my guide#1?v%20ж.md",
                line: None,
                expected: Some(
                    "zed://file/Users/valery/fallback/krakozhia/docs/my%20guide%231%3Fv%2520%D0%B6.md",
                ),
            },
            ZedCase {
                name: "rejects missing repo mapping",
                repo: "unknown/repo",
                project: "unknown",
                file_path: "src/lib.rs",
                line: Some(1),
                expected: None,
            },
            ZedCase {
                name: "rejects non-absolute checkout dir",
                repo: "relative/repo",
                project: "unknown",
                file_path: "src/lib.rs",
                line: Some(1),
                expected: None,
            },
            ZedCase {
                name: "rejects leading path traversal",
                repo: "rustatian/krakozhia",
                project: "krakozhia",
                file_path: "../secret/file.rs",
                line: Some(1),
                expected: None,
            },
            ZedCase {
                name: "rejects middle path traversal",
                repo: "rustatian/krakozhia",
                project: "krakozhia",
                file_path: "a/../secret.rs",
                line: Some(1),
                expected: None,
            },
            ZedCase {
                name: "rejects nested dot segment",
                repo: "rustatian/krakozhia",
                project: "krakozhia",
                file_path: "././a.rs",
                line: None,
                expected: None,
            },
            ZedCase {
                name: "rejects backslashes and nul bytes",
                repo: "rustatian/krakozhia",
                project: "krakozhia",
                file_path: "a\\b\0.rs",
                line: None,
                expected: None,
            },
            ZedCase {
                name: "rejects leading slash",
                repo: "rustatian/krakozhia",
                project: "krakozhia",
                file_path: "/etc/passwd",
                line: None,
                expected: None,
            },
        ];

        for case in cases {
            assert_eq!(
                zed_file_url(&map, case.repo, case.project, case.file_path, case.line),
                case.expected.map(str::to_string),
                "case '{}' mismatch",
                case.name
            );
        }
    }
}
