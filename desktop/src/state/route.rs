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

fn percent_decode_segment(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(byte) = u8::from_str_radix(hex, 16)
        {
            out.push(byte);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn path_segments(parsed: &Url) -> Vec<String> {
    parsed
        .path()
        .trim_matches('/')
        .split('/')
        .filter(|seg| !seg.is_empty())
        .map(percent_decode_segment)
        .filter(|seg| !seg.trim().is_empty())
        .collect()
}

impl AppRoute {
    /// Parses a `krakozhia://` deep link without triple slashes into an application route.
    pub fn parse_deep_link(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with("krakozhia:///") {
            return None;
        }
        let parsed = Url::parse(trimmed).ok()?;
        if parsed.scheme() != "krakozhia" {
            return None;
        }
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return None;
        }
        let host = parsed.host_str()?;
        let segments = path_segments(&parsed);

        match host {
            "home" if segments.is_empty() => Some(Self::Home),
            "reviews" => match segments.as_slice() {
                [] => Some(Self::Reviews),
                [id] => Some(Self::ReviewDetail { id: id.clone() }),
                _ => None,
            },
            "tutorials" => match segments.as_slice() {
                [] => Some(Self::Tutorials),
                [id] => Some(Self::TutorialDetail { id: id.clone() }),
                _ => None,
            },
            "documents" => {
                if segments.is_empty() {
                    None
                } else {
                    Some(Self::Document {
                        id: segments.join("/"),
                    })
                }
            }
            "notes" => {
                if segments.is_empty() {
                    None
                } else {
                    Some(Self::Note {
                        id: segments.join("/"),
                    })
                }
            }
            "projects" => match segments.as_slice() {
                [name] => Some(Self::Project { name: name.clone() }),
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

    /// Returns the short title shown in the workspace header.
    pub fn title(&self) -> String {
        match self {
            Self::Home => "Overview".to_string(),
            Self::Project { name } => format!("Project: {name}"),
            Self::Reviews => "Code Reviews".to_string(),
            Self::ReviewDetail { id } => format!("Review {id}"),
            Self::Tutorials => "Learn the PR".to_string(),
            Self::TutorialDetail { id } => format!("Tutorial {id}"),
            Self::Document { id } => format!("Document: {id}"),
            Self::Note { id } => format!("Note: {id}"),
            Self::Learnings => "Learnings".to_string(),
            Self::Resources => "Curated Resources".to_string(),
            Self::Instructions => "Global Instructions".to_string(),
            Self::Prompts => "Prompts".to_string(),
            Self::Jobs => "Enrichment Jobs".to_string(),
            Self::Settings => "Connection & Settings".to_string(),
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
