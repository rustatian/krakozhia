use std::collections::VecDeque;

use url::Url;

const MAX_NAV_HISTORY: usize = 64;

/// Top-level navigation section highlighted in the sidebar rail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NavSection {
    Home,
    Reviews,
    Tutorials,
    GitHub,
    Learnings,
    Resources,
    Instructions,
    Prompts,
    Jobs,
    Settings,
}

/// Interactive segment displayed in the macOS titlebar breadcrumb trail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BreadcrumbSegment {
    pub label: String,
    pub route: Option<AppRoute>,
}

/// Bounded back/forward navigation stack preserving recent desktop routes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NavHistory {
    back: VecDeque<AppRoute>,
    forward: VecDeque<AppRoute>,
}

impl NavHistory {
    /// Records the previous route before moving to a new destination and clears forward history.
    pub fn push(&mut self, previous: AppRoute) {
        if self.back.back() != Some(&previous) {
            self.back.push_back(previous);
            while self.back.len() > MAX_NAV_HISTORY {
                self.back.pop_front();
            }
        }
        self.forward.clear();
    }

    /// Pops the previous route and pushes `current` onto the forward stack.
    pub fn go_back(&mut self, current: AppRoute) -> Option<AppRoute> {
        let target = self.back.pop_back()?;
        self.forward.push_back(current);
        while self.forward.len() > MAX_NAV_HISTORY {
            self.forward.pop_front();
        }
        Some(target)
    }

    /// Pops the next route from forward history and pushes `current` onto the back stack.
    pub fn go_forward(&mut self, current: AppRoute) -> Option<AppRoute> {
        let target = self.forward.pop_back()?;
        self.back.push_back(current);
        while self.back.len() > MAX_NAV_HISTORY {
            self.back.pop_front();
        }
        Some(target)
    }

    /// Returns true when at least one previous route can be popped.
    pub fn can_back(&self) -> bool {
        !self.back.is_empty()
    }

    /// Returns true when at least one forward route can be popped.
    pub fn can_forward(&self) -> bool {
        !self.forward.is_empty()
    }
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
    GitHub,
    GitHubItem {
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
            "github" => match segments.as_slice() {
                [] => Some(Self::GitHub),
                [owner, repo, kind, number_str]
                    if !owner.contains('/')
                        && !owner.contains('#')
                        && !owner.contains(':')
                        && !repo.contains('/')
                        && !repo.contains('#')
                        && !repo.contains(':')
                        && matches!(kind.as_str(), "pr" | "issue" | "discussion")
                        && !number_str.is_empty()
                        && !number_str.starts_with('0')
                        && number_str.bytes().all(|b| b.is_ascii_digit()) =>
                {
                    let number = number_str.parse::<i32>().ok()?;
                    (number > 0).then(|| Self::GitHubItem {
                        id: format!("{owner}/{repo}#{kind}:{number}"),
                    })
                }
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
            Self::GitHub | Self::GitHubItem { .. } => NavSection::GitHub,
            Self::Learnings => NavSection::Learnings,
            Self::Resources => NavSection::Resources,
            Self::Instructions => NavSection::Instructions,
            Self::Prompts => NavSection::Prompts,
            Self::Jobs => NavSection::Jobs,
            Self::Settings => NavSection::Settings,
        }
    }

    /// Returns clickable breadcrumb segments with optional live titles for entity routes.
    pub fn breadcrumb_segments(&self, detail_title: Option<&str>) -> Vec<BreadcrumbSegment> {
        let root = BreadcrumbSegment {
            label: "Krakozhia".to_string(),
            route: Some(Self::Home),
        };
        let resolved_detail = |fallback: &str| -> String {
            detail_title
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .unwrap_or(fallback)
                .to_string()
        };

        match self {
            Self::Home => vec![
                root,
                BreadcrumbSegment {
                    label: "Dashboard".to_string(),
                    route: None,
                },
            ],
            Self::Project { name } => vec![
                root,
                BreadcrumbSegment {
                    label: "Projects".to_string(),
                    route: Some(Self::Home),
                },
                BreadcrumbSegment {
                    label: name.clone(),
                    route: None,
                },
            ],
            Self::Reviews => vec![
                root,
                BreadcrumbSegment {
                    label: "Reviews".to_string(),
                    route: None,
                },
            ],
            Self::ReviewDetail { id } => vec![
                root,
                BreadcrumbSegment {
                    label: "Reviews".to_string(),
                    route: Some(Self::Reviews),
                },
                BreadcrumbSegment {
                    label: resolved_detail(id),
                    route: None,
                },
            ],
            Self::Tutorials => vec![
                root,
                BreadcrumbSegment {
                    label: "Tutorials".to_string(),
                    route: None,
                },
            ],
            Self::TutorialDetail { id } => vec![
                root,
                BreadcrumbSegment {
                    label: "Tutorials".to_string(),
                    route: Some(Self::Tutorials),
                },
                BreadcrumbSegment {
                    label: resolved_detail(id),
                    route: None,
                },
            ],
            Self::GitHub => vec![
                root,
                BreadcrumbSegment {
                    label: "GitHub".to_string(),
                    route: None,
                },
            ],
            Self::GitHubItem { id } => vec![
                root,
                BreadcrumbSegment {
                    label: "GitHub".to_string(),
                    route: Some(Self::GitHub),
                },
                BreadcrumbSegment {
                    label: resolved_detail(id),
                    route: None,
                },
            ],
            Self::Document { id } => vec![
                root,
                BreadcrumbSegment {
                    label: "Documents".to_string(),
                    route: Some(Self::Home),
                },
                BreadcrumbSegment {
                    label: resolved_detail(id),
                    route: None,
                },
            ],
            Self::Note { id } => vec![
                root,
                BreadcrumbSegment {
                    label: "Notes".to_string(),
                    route: Some(Self::Home),
                },
                BreadcrumbSegment {
                    label: resolved_detail(id),
                    route: None,
                },
            ],
            Self::Learnings => vec![
                root,
                BreadcrumbSegment {
                    label: "Learnings".to_string(),
                    route: None,
                },
            ],
            Self::Resources => vec![
                root,
                BreadcrumbSegment {
                    label: "Resources".to_string(),
                    route: None,
                },
            ],
            Self::Instructions => vec![
                root,
                BreadcrumbSegment {
                    label: "Instructions".to_string(),
                    route: None,
                },
            ],
            Self::Prompts => vec![
                root,
                BreadcrumbSegment {
                    label: "Prompts".to_string(),
                    route: None,
                },
            ],
            Self::Jobs => vec![
                root,
                BreadcrumbSegment {
                    label: "Jobs".to_string(),
                    route: None,
                },
            ],
            Self::Settings => vec![
                root,
                BreadcrumbSegment {
                    label: "Settings".to_string(),
                    route: None,
                },
            ],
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

    #[test]
    fn nav_history_tracks_back_forward_and_bounds() {
        let mut history = NavHistory::default();
        assert!(!history.can_back());
        assert!(!history.can_forward());

        history.push(AppRoute::Home);
        history.push(AppRoute::Reviews);
        assert!(history.can_back());
        assert!(!history.can_forward());

        let prev = history.go_back(AppRoute::ReviewDetail {
            id: "rev_1".to_string(),
        });
        assert_eq!(prev, Some(AppRoute::Reviews));
        assert!(history.can_back());
        assert!(history.can_forward());

        let fwd = history.go_forward(AppRoute::Reviews);
        assert_eq!(
            fwd,
            Some(AppRoute::ReviewDetail {
                id: "rev_1".to_string()
            })
        );
        assert!(!history.can_forward());

        // New navigation clears forward stack.
        let _ = history.go_back(AppRoute::ReviewDetail {
            id: "rev_1".to_string(),
        });
        history.push(AppRoute::Tutorials);
        assert!(!history.can_forward());

        for idx in 0..80 {
            history.push(AppRoute::Project {
                name: format!("proj_{idx}"),
            });
        }
        let mut popped = 0;
        while history.go_back(AppRoute::Home).is_some() {
            popped += 1;
        }
        assert_eq!(popped, MAX_NAV_HISTORY);
    }

    #[test]
    fn breadcrumb_segments_use_detail_titles_and_clickable_parents() {
        let segs = AppRoute::ReviewDetail {
            id: "rev_abc".to_string(),
        }
        .breadcrumb_segments(Some("Fix auth race"));
        assert_eq!(
            segs,
            vec![
                BreadcrumbSegment {
                    label: "Krakozhia".to_string(),
                    route: Some(AppRoute::Home),
                },
                BreadcrumbSegment {
                    label: "Reviews".to_string(),
                    route: Some(AppRoute::Reviews),
                },
                BreadcrumbSegment {
                    label: "Fix auth race".to_string(),
                    route: None,
                },
            ]
        );
    }

    #[test]
    fn parse_deep_link_github_valid_and_malformed() {
        let cases = [
            DeepLinkCase {
                name: "github list",
                input: "krakozhia://github",
                expected: Some(AppRoute::GitHub),
            },
            DeepLinkCase {
                name: "github pr item",
                input: "krakozhia://github/rapira-rs/rapira/pr/42",
                expected: Some(AppRoute::GitHubItem {
                    id: "rapira-rs/rapira#pr:42".to_string(),
                }),
            },
            DeepLinkCase {
                name: "github issue item",
                input: "krakozhia://github/rustatian/krakozhia/issue/7",
                expected: Some(AppRoute::GitHubItem {
                    id: "rustatian/krakozhia#issue:7".to_string(),
                }),
            },
            DeepLinkCase {
                name: "github discussion item",
                input: "krakozhia://github/rustatian/krakozhia/discussion/12",
                expected: Some(AppRoute::GitHubItem {
                    id: "rustatian/krakozhia#discussion:12".to_string(),
                }),
            },
            DeepLinkCase {
                name: "missing segment rejected",
                input: "krakozhia://github/rapira-rs/rapira/pr",
                expected: None,
            },
            DeepLinkCase {
                name: "extra segment rejected",
                input: "krakozhia://github/rapira-rs/rapira/pr/42/comments",
                expected: None,
            },
            DeepLinkCase {
                name: "unknown kind rejected",
                input: "krakozhia://github/rapira-rs/rapira/commit/42",
                expected: None,
            },
            DeepLinkCase {
                name: "encoded hash in owner rejected",
                input: "krakozhia://github/a%23b/repo/pr/1",
                expected: None,
            },
            DeepLinkCase {
                name: "encoded colon in repo rejected",
                input: "krakozhia://github/owner/c%3Ad/pr/1",
                expected: None,
            },
            DeepLinkCase {
                name: "leading zeros in number rejected",
                input: "krakozhia://github/owner/repo/pr/0042",
                expected: None,
            },
            DeepLinkCase {
                name: "zero number rejected",
                input: "krakozhia://github/rapira-rs/rapira/pr/0",
                expected: None,
            },
            DeepLinkCase {
                name: "negative number rejected",
                input: "krakozhia://github/rapira-rs/rapira/pr/-3",
                expected: None,
            },
            DeepLinkCase {
                name: "plus-prefixed number rejected",
                input: "krakozhia://github/rapira-rs/rapira/pr/+42",
                expected: None,
            },
            DeepLinkCase {
                name: "non-numeric number rejected",
                input: "krakozhia://github/rapira-rs/rapira/pr/abc",
                expected: None,
            },
            DeepLinkCase {
                name: "query string rejected",
                input: "krakozhia://github/rapira-rs/rapira/pr/42?tab=checks",
                expected: None,
            },
            DeepLinkCase {
                name: "dotdot traversal rejected",
                input: "krakozhia://github/rapira-rs/../pr/42",
                expected: None,
            },
            DeepLinkCase {
                name: "non-krakozhia scheme rejected",
                input: "https://github/rapira-rs/rapira/pr/42",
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
