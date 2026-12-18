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
