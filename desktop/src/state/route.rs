use url::Url;

/// Top-level navigation section highlighted in the sidebar rail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NavSection {
    Home,
    Reviews,
    Tutorials,
    Learnings,
    Resources,
    Instructions,
    Prompts,
    Jobs,
    Settings,
}

/// Desktop application route state and deep-link target.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum AppRoute {
    #[default]
    Home,
    Project {
        name: String,
    },
    Reviews,
    ReviewDetail {
        id: String,
    },
    Tutorials,
    TutorialDetail {
        id: String,
    },
    Document {
        id: String,
    },
    Note {
        id: String,
    },
    Learnings,
    Resources,
    Instructions,
    Prompts,
    Jobs,
    Settings,
}

fn has_empty_explicit_port(trimmed: &str) -> bool {
    let Some((_, after_scheme)) = trimmed.split_once("://") else {
        return false;
    };
    let authority = after_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default();
    if let Some(after_bracket) = authority.strip_prefix('[') {
        after_bracket.ends_with("]:")
    } else {
        authority.ends_with(':')
    }
}

fn percent_decode_strict(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok()?;
            let byte = u8::from_str_radix(hex, 16).ok()?;
            out.push(byte);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).ok()
}

fn is_valid_part(part: &str) -> bool {
    !part.trim().is_empty()
        && part != "."
        && part != ".."
        && !part.contains('\\')
        && !part.chars().any(|c| c.is_control())
}

fn raw_path_from_trimmed(trimmed: &str) -> &str {
    let Some((_, after_scheme)) = trimmed.split_once("://") else {
        return "";
    };
    match after_scheme.find('/') {
        Some(idx) => &after_scheme[idx..],
        None => "",
    }
}

fn parse_path_segments(raw_path: &str) -> Option<Vec<String>> {
    if raw_path.is_empty() || raw_path == "/" {
        return Some(Vec::new());
    }
    let body = raw_path.strip_prefix('/').unwrap_or(raw_path);
    let body = body.strip_suffix('/').unwrap_or(body);
    if body.is_empty() {
        return Some(Vec::new());
    }
    let mut out = Vec::new();
    for raw_seg in body.split('/') {
        if raw_seg.is_empty() {
            return None;
        }
        let decoded = percent_decode_strict(raw_seg)?;
        if !is_valid_part(&decoded) {
            return None;
        }
        out.push(decoded);
    }
    Some(out)
}

impl AppRoute {
    /// Parses a `krakozhia://` deep link without triple slashes into an application route.
    pub fn parse_deep_link(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("krakozhia:///")
            || has_empty_explicit_port(trimmed)
            || trimmed.contains('?')
            || trimmed.contains('#')
        {
            return None;
        }
        let parsed = Url::parse(trimmed).ok()?;
        if parsed.scheme() != "krakozhia" {
            return None;
        }
        if !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.port().is_some()
            || parsed.query().is_some()
            || parsed.fragment().is_some()
        {
            return None;
        }
        let host = parsed.host_str()?;
        let segments = parse_path_segments(raw_path_from_trimmed(trimmed))?;

        match host {
            "home" if segments.is_empty() => Some(Self::Home),
            "reviews" => match segments.as_slice() {
                [] => Some(Self::Reviews),
                [id] if !id.contains('/') => Some(Self::ReviewDetail { id: id.clone() }),
                _ => None,
            },
            "tutorials" => match segments.as_slice() {
                [] => Some(Self::Tutorials),
                [id] if !id.contains('/') => Some(Self::TutorialDetail { id: id.clone() }),
                _ => None,
            },
            "documents" if !segments.is_empty() => {
                let id = segments.join("/");
                id.split('/')
                    .all(is_valid_part)
                    .then_some(Self::Document { id })
            }
            "notes" if !segments.is_empty() => {
                let id = segments.join("/");
                id.split('/')
                    .all(is_valid_part)
                    .then_some(Self::Note { id })
            }
            "projects" => match segments.as_slice() {
                [name] if !name.contains('/') => Some(Self::Project { name: name.clone() }),
                _ => None,
            },
            "learnings" if segments.is_empty() => Some(Self::Learnings),
            "resources" if segments.is_empty() => Some(Self::Resources),
            "instructions" if segments.is_empty() => Some(Self::Instructions),
            "prompts" if segments.is_empty() => Some(Self::Prompts),
            "jobs" if segments.is_empty() => Some(Self::Jobs),
            "settings" if segments.is_empty() => Some(Self::Settings),
            _ => None,
        }
    }

    /// Returns the sidebar section associated with this route.
    pub fn nav_section(&self) -> NavSection {
        match self {
            Self::Home | Self::Project { .. } | Self::Document { .. } | Self::Note { .. } => {
                NavSection::Home
            }
            Self::Reviews | Self::ReviewDetail { .. } => NavSection::Reviews,
            Self::Tutorials | Self::TutorialDetail { .. } => NavSection::Tutorials,
            Self::Learnings => NavSection::Learnings,
            Self::Resources => NavSection::Resources,
            Self::Instructions => NavSection::Instructions,
            Self::Prompts => NavSection::Prompts,
            Self::Jobs => NavSection::Jobs,
            Self::Settings => NavSection::Settings,
        }
    }

    /// Returns the breadcrumb string shown in the macOS titlebar.
    pub fn breadcrumb(&self) -> String {
        match self {
            Self::Home => "Krakozhia / Overview".to_string(),
            Self::Project { name } => format!("Krakozhia / Projects / {name}"),
            Self::Reviews => "Krakozhia / Reviews".to_string(),
            Self::ReviewDetail { id } => format!("Krakozhia / Reviews / {id}"),
            Self::Tutorials => "Krakozhia / Tutorials".to_string(),
            Self::TutorialDetail { id } => format!("Krakozhia / Tutorials / {id}"),
            Self::Document { id } => format!("Krakozhia / Documents / {id}"),
            Self::Note { id } => format!("Krakozhia / Notes / {id}"),
            Self::Learnings => "Krakozhia / Learnings".to_string(),
            Self::Resources => "Krakozhia / Resources".to_string(),
            Self::Instructions => "Krakozhia / Instructions".to_string(),
            Self::Prompts => "Krakozhia / Prompts".to_string(),
            Self::Jobs => "Krakozhia / Jobs".to_string(),
            Self::Settings => "Krakozhia / Settings".to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct DeepLinkCase {
        name: &'static str,
        input: &'static str,
        expected: Option<AppRoute>,
    }

    #[test]
    fn parse_deep_link_table() {
        let cases = [
            DeepLinkCase {
                name: "home",
                input: "krakozhia://home",
                expected: Some(AppRoute::Home),
            },
            DeepLinkCase {
                name: "reviews list",
                input: "krakozhia://reviews",
                expected: Some(AppRoute::Reviews),
            },
            DeepLinkCase {
                name: "review detail",
                input: "krakozhia://reviews/rev_42",
                expected: Some(AppRoute::ReviewDetail {
                    id: "rev_42".to_string(),
                }),
            },
            DeepLinkCase {
                name: "tutorials list",
                input: "krakozhia://tutorials",
                expected: Some(AppRoute::Tutorials),
            },
            DeepLinkCase {
                name: "tutorial detail",
                input: "krakozhia://tutorials/tut_7",
                expected: Some(AppRoute::TutorialDetail {
                    id: "tut_7".to_string(),
                }),
            },
            DeepLinkCase {
                name: "document slash id",
                input: "krakozhia://documents/krakozhia/gpui-plan",
                expected: Some(AppRoute::Document {
                    id: "krakozhia/gpui-plan".to_string(),
                }),
            },
            DeepLinkCase {
                name: "document percent-encoded slash",
                input: "krakozhia://documents/krakozhia%2Fgpui-plan",
                expected: Some(AppRoute::Document {
                    id: "krakozhia/gpui-plan".to_string(),
                }),
            },
            DeepLinkCase {
                name: "note id",
                input: "krakozhia://notes/infra/vip-notes",
                expected: Some(AppRoute::Note {
                    id: "infra/vip-notes".to_string(),
                }),
            },
            DeepLinkCase {
                name: "project detail",
                input: "krakozhia://projects/krakozhia",
                expected: Some(AppRoute::Project {
                    name: "krakozhia".to_string(),
                }),
            },
            DeepLinkCase {
                name: "learnings",
                input: "krakozhia://learnings",
                expected: Some(AppRoute::Learnings),
            },
            DeepLinkCase {
                name: "resources",
                input: "krakozhia://resources",
                expected: Some(AppRoute::Resources),
            },
            DeepLinkCase {
                name: "instructions",
                input: "krakozhia://instructions",
                expected: Some(AppRoute::Instructions),
            },
            DeepLinkCase {
                name: "prompts",
                input: "krakozhia://prompts",
                expected: Some(AppRoute::Prompts),
            },
            DeepLinkCase {
                name: "jobs",
                input: "krakozhia://jobs",
                expected: Some(AppRoute::Jobs),
            },
            DeepLinkCase {
                name: "settings",
                input: "krakozhia://settings",
                expected: Some(AppRoute::Settings),
            },
            DeepLinkCase {
                name: "triple slash rejected",
                input: "krakozhia:///reviews/rev_42",
                expected: None,
            },
            DeepLinkCase {
                name: "trailing extra review segment rejected",
                input: "krakozhia://reviews/a/b",
                expected: None,
            },
            DeepLinkCase {
                name: "empty documents rejected",
                input: "krakozhia://documents/",
                expected: None,
            },
            DeepLinkCase {
                name: "empty notes rejected",
                input: "krakozhia://notes",
                expected: None,
            },
            DeepLinkCase {
                name: "foreign https scheme rejected",
                input: "https://kb.lab.rustatian.me/reviews/rev_42",
                expected: None,
            },
            DeepLinkCase {
                name: "userinfo rejected",
                input: "krakozhia://user@reviews/rev_42",
                expected: None,
            },
            DeepLinkCase {
                name: "unknown host rejected",
                input: "krakozhia://unknown",
                expected: None,
            },
            DeepLinkCase {
                name: "empty string rejected",
                input: "",
                expected: None,
            },
            DeepLinkCase {
                name: "encoded slash in single-segment review rejected",
                input: "krakozhia://reviews/a%2Fb",
                expected: None,
            },
            DeepLinkCase {
                name: "encoded slash in single-segment tutorial rejected",
                input: "krakozhia://tutorials/a%2Fb",
                expected: None,
            },
            DeepLinkCase {
                name: "encoded slash in single-segment project rejected",
                input: "krakozhia://projects/a%2Fb",
                expected: None,
            },
            DeepLinkCase {
                name: "encoded backslash rejected",
                input: "krakozhia://documents/a%5Cb",
                expected: None,
            },
            DeepLinkCase {
                name: "whitespace-only segment rejected",
                input: "krakozhia://documents/%20/doc",
                expected: None,
            },
            DeepLinkCase {
                name: "dot segment rejected",
                input: "krakozhia://documents/./doc",
                expected: None,
            },
            DeepLinkCase {
                name: "dotdot segment rejected",
                input: "krakozhia://documents/../doc",
                expected: None,
            },
            DeepLinkCase {
                name: "encoded traversal segment rejected",
                input: "krakozhia://documents/..%2Fsecret",
                expected: None,
            },
            DeepLinkCase {
                name: "double slash segment rejected",
                input: "krakozhia://documents/a//b",
                expected: None,
            },
            DeepLinkCase {
                name: "malformed percent escape rejected",
                input: "krakozhia://reviews/rev%2G",
                expected: None,
            },
            DeepLinkCase {
                name: "control byte rejected",
                input: "krakozhia://reviews/rev%00",
                expected: None,
            },
            DeepLinkCase {
                name: "unexpected port rejected",
                input: "krakozhia://reviews:9090/rev_42",
                expected: None,
            },
            DeepLinkCase {
                name: "unexpected empty port rejected",
                input: "krakozhia://reviews:/rev_42",
                expected: None,
            },
            DeepLinkCase {
                name: "unexpected query rejected",
                input: "krakozhia://reviews/rev_42?tab=diff",
                expected: None,
            },
            DeepLinkCase {
                name: "unexpected fragment rejected",
                input: "krakozhia://reviews/rev_42#L1",
                expected: None,
            },
        ];

        for case in cases {
            assert_eq!(
                AppRoute::parse_deep_link(case.input),
                case.expected,
                "case '{}' mismatch",
                case.name
            );
        }
    }
}
