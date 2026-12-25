//! Budget-enforced Markdown rendering and secret redaction for `IMPACT.md`.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;

use krakozhia_protocol::secrets::scan_secrets;

use crate::ImpactConfig;
use crate::matchers::MergedWindow;

const REDACTED_WINDOW_BODY: &str = "[omitted: secret pattern matched]";
const BUDGET_FOOTER_RESERVE: usize = 128;

pub(crate) struct FileImpactSection {
    pub(crate) changed_path: String,
    pub(crate) callers: Vec<MergedWindow>,
    pub(crate) code_tests: Vec<MergedWindow>,
    pub(crate) contract_tests: Vec<MergedWindow>,
}

pub(crate) struct RenderResult {
    pub(crate) markdown: String,
    pub(crate) affected_tests: Vec<String>,
    pub(crate) truncated: bool,
}

struct SubsectionRender<'a> {
    heading: &'static str,
    windows: &'a [MergedWindow],
    cap: usize,
    is_test_section: bool,
    content_by_path: &'a HashMap<&'a str, &'a str>,
}

pub(crate) fn render_impact_markdown(
    sections: &[FileImpactSection],
    content_by_path: &HashMap<&str, &str>,
    config: &ImpactConfig,
) -> RenderResult {
    let header = "# Deterministic Impact Graph\n\nUntouched callers and tests linked to changed files by imports, symbols, contracts, and UI literals.\n";
    let mut out = String::from(header);
    let mut truncated = false;
    let mut omitted_entries = 0usize;
    let mut omitted_files: HashSet<&str> = HashSet::new();
    let mut affected_tests = BTreeSet::new();
    let soft_limit = config.max_total_bytes.saturating_sub(BUDGET_FOOTER_RESERVE);

    for section in sections {
        let mut section_buf = String::new();
        let display_changed = if scan_secrets(&section.changed_path).is_some() {
            "[redacted-path]"
        } else {
            section.changed_path.as_str()
        };
        let _ = writeln!(section_buf, "\n## `{display_changed}`");
        let mut section_has_content = false;
        let mut section_omitted = 0usize;

        let subsections = [
            SubsectionRender {
                heading: "Untouched Callers",
                windows: &section.callers,
                cap: config.max_callers_per_file,
                is_test_section: false,
                content_by_path,
            },
            SubsectionRender {
                heading: "Untouched Tests (Code)",
                windows: &section.code_tests,
                cap: config.max_code_tests_per_file,
                is_test_section: true,
                content_by_path,
            },
            SubsectionRender {
                heading: "Untouched Tests (Contract/UI)",
                windows: &section.contract_tests,
                cap: config.max_contract_tests_per_file,
                is_test_section: true,
                content_by_path,
            },
        ];

        for sub in subsections {
            if sub.windows.is_empty() {
                continue;
            }
            let eligible_count = sub.windows.len().min(sub.cap);
            let capped_extra = sub.windows.len().saturating_sub(sub.cap);
            if eligible_count == 0 {
                section_omitted += sub.windows.len();
                truncated = true;
                continue;
            }

            let mut sub_buf = format!("\n### {}\n", sub.heading);
            let mut written_in_sub = 0usize;
            for win in sub.windows.iter().take(eligible_count) {
                if scan_secrets(&win.path).is_some() {
                    section_omitted += 1;
                    truncated = true;
                    continue;
                }
                if out.len() + section_buf.len() + sub_buf.len() >= soft_limit {
                    section_omitted += (eligible_count - written_in_sub) + capped_extra;
                    truncated = true;
                    break;
                }
                let entry_text = render_window(win, sub.content_by_path);
                if out.len() + section_buf.len() + sub_buf.len() + entry_text.len() > soft_limit {
                    section_omitted += (eligible_count - written_in_sub) + capped_extra;
                    truncated = true;
                    break;
                }
                sub_buf.push_str(&entry_text);
                if sub.is_test_section {
                    affected_tests.insert(win.path.clone());
                }
                written_in_sub += 1;
            }
            if written_in_sub > 0 {
                if written_in_sub == eligible_count && capped_extra > 0 {
                    let note = format!(
                        "\n... truncated {capped_extra} additional entries (cap: {})\n",
                        sub.cap
                    );
                    if out.len() + section_buf.len() + sub_buf.len() + note.len() <= soft_limit {
                        sub_buf.push_str(&note);
                    } else {
                        section_omitted += capped_extra;
                    }
                    truncated = true;
                }
                section_buf.push_str(&sub_buf);
                section_has_content = true;
            }
        }

        if section_has_content {
            out.push_str(&section_buf);
        }
        if section_omitted > 0 {
            omitted_entries += section_omitted;
            omitted_files.insert(section.changed_path.as_str());
        }
    }

    if omitted_entries > 0 {
        let footer = format!(
            "\n> Truncated: omitted {omitted_entries} entries across {} files to stay within {} byte budget.\n",
            omitted_files.len(),
            config.max_total_bytes
        );
        if out.len() + footer.len() <= config.max_total_bytes {
            out.push_str(&footer);
        }
    }

    if out.len() > config.max_total_bytes {
        truncate_utf8_boundary(&mut out, config.max_total_bytes);
        truncated = true;
    }

    RenderResult {
        markdown: out,
        affected_tests: affected_tests.into_iter().collect(),
        truncated,
    }
}

fn render_window(win: &MergedWindow, content_by_path: &HashMap<&str, &str>) -> String {
    let reasons = win
        .reasons
        .iter()
        .map(|r| sanitize_reason(r))
        .collect::<Vec<_>>()
        .join(", ");
    let mut text = String::new();
    let _ = writeln!(
        text,
        "\n- `{}:{}-{}` ({reasons})",
        win.path, win.start_line, win.end_line
    );

    let excerpt = content_by_path
        .get(win.path.as_str())
        .map(|content| build_numbered_excerpt(content, win.start_line, win.end_line))
        .unwrap_or_default();
    if excerpt.is_empty() {
        return text;
    }
    let body = if scan_secrets(&excerpt).is_some() {
        REDACTED_WINDOW_BODY.to_string()
    } else {
        excerpt
    };
    let fence = markdown_fence_for(&body);
    let _ = writeln!(text, "{fence}\n{body}\n{fence}");
    text
}

fn sanitize_reason(reason: &str) -> String {
    if scan_secrets(reason).is_some() {
        "matched [redacted]".to_string()
    } else {
        reason.to_string()
    }
}

fn build_numbered_excerpt(content: &str, start_line: usize, end_line: usize) -> String {
    let mut lines = Vec::new();
    for (idx, line) in content.lines().enumerate() {
        let line_no = idx + 1;
        if line_no < start_line {
            continue;
        }
        if line_no > end_line {
            break;
        }
        lines.push(format!("{line_no:>4} | {line}"));
    }
    lines.join("\n")
}

fn markdown_fence_for(body: &str) -> String {
    let mut max_run = 2usize;
    let mut current = 0usize;
    for b in body.bytes() {
        if b == b'`' {
            current += 1;
            max_run = max_run.max(current);
        } else {
            current = 0;
        }
    }
    "`".repeat(max_run + 1)
}

fn truncate_utf8_boundary(s: &mut String, max_bytes: usize) {
    if s.len() <= max_bytes {
        return;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s.truncate(end);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_redacts_secrets_and_enforces_caps() {
        let secret = concat!(
            "xox",
            "b-123456789012-123456789012-abcdefghijklmnopqrstuvwx"
        );
        let secret_file = format!("const ok = 1;\nconst token = \"{secret}\";\nconst end = 2;\n");
        let mut map = HashMap::new();
        map.insert("a.ts", secret_file.as_str());
        let w = render_window(
            &MergedWindow {
                path: "a.ts".to_string(),
                start_line: 1,
                end_line: 3,
                score_millis: 0,
                reasons: vec![format!("ui literal `{secret}`")],
            },
            &map,
        );
        assert!(w.contains(REDACTED_WINDOW_BODY));
        assert!(w.contains("matched [redacted]"));
        assert!(scan_secrets(&w).is_none());
        assert_eq!(markdown_fence_for("```md\nbody\n```"), "````");
    }
}
