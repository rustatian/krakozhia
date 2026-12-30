//! Supported LSP languages, manifest matching, and workspace target discovery.

use std::collections::{BTreeSet, HashSet};
use std::path::Path;

use krakozhia_protocol::lang::normalize_language;
use walkdir::WalkDir;

use crate::workspace::paths::{
    MarkerSearchMode, find_ancestor_with_marker, is_ignored_repo_dir, path_to_posix,
};

/// Supported language servers managed by `krakozhia-lsp`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum LspLanguage {
    Rust,
    Go,
    TypeScript,
    C,
    Swift,
}

impl LspLanguage {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::Go => "go",
            Self::TypeScript => "typescript",
            Self::C => "c",
            Self::Swift => "swift",
        }
    }

    pub(crate) const fn server_name(self) -> &'static str {
        match self {
            Self::Rust => "rust-analyzer",
            Self::Go => "gopls",
            Self::TypeScript => "typescript-language-server",
            Self::C => "clangd",
            Self::Swift => "sourcekit-lsp",
        }
    }

    pub(crate) fn from_file_path(rel_path: &str) -> Option<Self> {
        let ext = file_extension(rel_path);
        match ext {
            e if e.eq_ignore_ascii_case("rs") => Some(Self::Rust),
            e if e.eq_ignore_ascii_case("go") => Some(Self::Go),
            e if e.eq_ignore_ascii_case("ts")
                || e.eq_ignore_ascii_case("tsx")
                || e.eq_ignore_ascii_case("js")
                || e.eq_ignore_ascii_case("jsx")
                || e.eq_ignore_ascii_case("mjs")
                || e.eq_ignore_ascii_case("cjs") =>
            {
                Some(Self::TypeScript)
            }
            e if e.eq_ignore_ascii_case("c")
                || e.eq_ignore_ascii_case("h")
                || e.eq_ignore_ascii_case("cc")
                || e.eq_ignore_ascii_case("cpp")
                || e.eq_ignore_ascii_case("cxx")
                || e.eq_ignore_ascii_case("hh")
                || e.eq_ignore_ascii_case("hpp")
                || e.eq_ignore_ascii_case("hxx") =>
            {
                Some(Self::C)
            }
            e if e.eq_ignore_ascii_case("swift") => Some(Self::Swift),
            _ => None,
        }
    }

    pub(crate) fn language_id(self, rel_path: &str) -> &'static str {
        let ext = file_extension(rel_path);
        match self {
            Self::Rust => "rust",
            Self::Go => "go",
            Self::TypeScript if ext.eq_ignore_ascii_case("tsx") => "typescriptreact",
            Self::TypeScript if ext.eq_ignore_ascii_case("jsx") => "javascriptreact",
            Self::TypeScript
                if ext.eq_ignore_ascii_case("js")
                    || ext.eq_ignore_ascii_case("mjs")
                    || ext.eq_ignore_ascii_case("cjs") =>
            {
                "javascript"
            }
            Self::TypeScript => "typescript",
            Self::C
                if ext.eq_ignore_ascii_case("cc")
                    || ext.eq_ignore_ascii_case("cpp")
                    || ext.eq_ignore_ascii_case("cxx")
                    || ext.eq_ignore_ascii_case("hh")
                    || ext.eq_ignore_ascii_case("hpp")
                    || ext.eq_ignore_ascii_case("hxx") =>
            {
                "cpp"
            }
            Self::C => "c",
            Self::Swift => "swift",
        }
    }

    pub(crate) fn is_manifest_path(self, rel_path: &str) -> bool {
        let base = rel_path.rsplit('/').next().unwrap_or(rel_path);
        match self {
            Self::Rust => matches!(base, "Cargo.toml" | "Cargo.lock" | "build.rs"),
            Self::Go => matches!(base, "go.mod" | "go.sum" | "go.work" | "go.work.sum"),
            Self::TypeScript => matches!(
                base,
                "package.json" | "pnpm-lock.yaml" | "package-lock.json" | "tsconfig.json"
            ),
            Self::C => matches!(base, "compile_commands.json"),
            Self::Swift => matches!(base, "Package.swift" | "Package.resolved"),
        }
    }

    fn from_hint(raw: &str) -> Option<Self> {
        let canonical = normalize_language(raw).ok()?;
        match canonical.as_str() {
            "rust" => Some(Self::Rust),
            "go" => Some(Self::Go),
            "typescript" | "javascript" => Some(Self::TypeScript),
            "c" | "cpp" => Some(Self::C),
            "swift" => Some(Self::Swift),
            _ => None,
        }
    }
}

/// Unique key identifying one LSP server instance within a workspace.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct LspTargetKey {
    pub language: LspLanguage,
    pub root_rel_path: String,
}

/// Detects `(language, root_rel_path)` targets relevant to the changed files and language hints.
pub(crate) fn detect_lsp_targets(
    repo_dir: &Path,
    changed_files: &[String],
    language_hints: &[String],
    compile_db_dir: Option<&Path>,
) -> Vec<LspTargetKey> {
    let mut targets = BTreeSet::new();
    let mut wanted_langs = HashSet::new();
    for hint in language_hints {
        if let Some(lang) = LspLanguage::from_hint(hint) {
            wanted_langs.insert(lang);
        }
    }
    for rel in changed_files {
        if let Some(lang) = LspLanguage::from_file_path(rel) {
            wanted_langs.insert(lang);
            if let Some(root_rel) = find_project_root_for_file(repo_dir, rel, lang, compile_db_dir)
            {
                targets.insert(LspTargetKey {
                    language: lang,
                    root_rel_path: root_rel,
                });
            }
        }
    }

    for lang in wanted_langs {
        if targets.iter().any(|k| k.language == lang) {
            continue;
        }
        if let Some(root_rel) = find_repo_root_for_language(repo_dir, lang, compile_db_dir) {
            targets.insert(LspTargetKey {
                language: lang,
                root_rel_path: root_rel,
            });
        }
    }
    targets.into_iter().collect()
}

fn find_project_root_for_file(
    repo_dir: &Path,
    rel_path: &str,
    lang: LspLanguage,
    compile_db_dir: Option<&Path>,
) -> Option<String> {
    let (markers, mode): (&[&str], MarkerSearchMode) = match lang {
        LspLanguage::Rust => {
            if repo_dir.join("Cargo.toml").is_file() {
                return Some(String::new());
            }
            (&["Cargo.toml"], MarkerSearchMode::Highest)
        }
        LspLanguage::Go => {
            if repo_dir.join("go.work").is_file() {
                return Some(String::new());
            }
            (&["go.mod"], MarkerSearchMode::Nearest)
        }
        LspLanguage::TypeScript => (
            &["tsconfig.json", "package.json"],
            MarkerSearchMode::Nearest,
        ),
        LspLanguage::C => return compile_db_dir.map(|_| String::new()),
        LspLanguage::Swift => (&["Package.swift"], MarkerSearchMode::Nearest),
    };
    let root = find_ancestor_with_marker(repo_dir, rel_path, markers, mode)?;
    let rel = root.strip_prefix(repo_dir).ok()?;
    Some(path_to_posix(rel))
}

fn find_repo_root_for_language(
    repo_dir: &Path,
    lang: LspLanguage,
    compile_db_dir: Option<&Path>,
) -> Option<String> {
    let markers: &[&str] = match lang {
        LspLanguage::Rust => &["Cargo.toml"],
        LspLanguage::Go => &["go.work", "go.mod"],
        LspLanguage::TypeScript => &["tsconfig.json", "package.json"],
        LspLanguage::C => return compile_db_dir.map(|_| String::new()),
        LspLanguage::Swift => &["Package.swift"],
    };
    if markers.iter().any(|m| repo_dir.join(m).is_file()) {
        return Some(String::new());
    }
    for entry in WalkDir::new(repo_dir)
        .max_depth(3)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            e.depth() == 0 || !is_ignored_repo_dir(e.file_name().to_str().unwrap_or(""))
        })
        .filter_map(Result::ok)
    {
        if !entry.file_type().is_file() {
            continue;
        }
        let file_name = entry.file_name().to_str().unwrap_or("");
        if markers.contains(&file_name)
            && let Some(parent) = entry.path().parent()
            && let Ok(rel) = parent.strip_prefix(repo_dir)
        {
            return Some(path_to_posix(rel));
        }
    }
    None
}

fn file_extension(rel_path: &str) -> &str {
    rel_path.rsplit_once('.').map_or("", |(_, ext)| ext)
}
