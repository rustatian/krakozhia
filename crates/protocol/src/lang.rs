//! Canonical programming language normalization and inference helpers.

use std::collections::BTreeSet;

use crate::error::ApiError;

const MAX_LANGUAGE_LEN: usize = 32;

/// Normalizes a language alias into its canonical lowercase identifier.
pub fn normalize_language(raw: &str) -> Result<String, ApiError> {
    let lowered = raw.trim().to_ascii_lowercase();
    if lowered.is_empty() {
        return Err(ApiError::invalid_argument("language cannot be empty"));
    }
    let canonical = match lowered.as_str() {
        "golang" => "go",
        "rs" => "rust",
        "c++" | "cxx" | "cc" => "cpp",
        "c#" | "cs" => "csharp",
        "ts" | "tsx" => "typescript",
        "js" | "jsx" | "mjs" | "cjs" => "javascript",
        "py" => "python",
        "tf" | "hcl" => "terraform",
        "sh" | "bash" | "zsh" | "fish" => "shell",
        "dockerfile" => "docker",
        "k8s" => "kubernetes",
        "yml" => "yaml",
        "rb" => "ruby",
        "kt" => "kotlin",
        "md" => "markdown",
        other => other,
    };
    if canonical == "none" || canonical == "all" {
        return Err(ApiError::invalid_argument(format!(
            "reserved language keyword \"{raw}\""
        )));
    }
    if canonical.len() > MAX_LANGUAGE_LEN {
        return Err(ApiError::invalid_argument(format!(
            "language \"{raw}\" exceeds {MAX_LANGUAGE_LEN} characters"
        )));
    }
    let bytes = canonical.as_bytes();
    let valid_start = bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit();
    let valid_rest = bytes[1..]
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'));
    if !valid_start || !valid_rest {
        return Err(ApiError::invalid_argument(format!(
            "invalid language \"{raw}\""
        )));
    }
    Ok(canonical.to_string())
}

/// Normalizes, filters blank entries, deduplicates, and sorts a list of language identifiers.
pub fn normalize_languages(raw: &[String]) -> Result<Vec<String>, ApiError> {
    let mut seen = BTreeSet::new();
    for item in raw {
        if item.trim().is_empty() {
            continue;
        }
        seen.insert(normalize_language(item)?);
    }
    Ok(seen.into_iter().collect())
}

/// Infers a canonical language identifier from a repository file path.
pub fn infer_review_language(repo_path: &str) -> &'static str {
    let trimmed = repo_path.trim();
    let base = trimmed
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(trimmed)
        .to_ascii_lowercase();
    match base.as_str() {
        b if b == "dockerfile" || b.starts_with("dockerfile.") => return "docker",
        "go.mod" | "go.work" => return "go",
        "cargo.toml" => return "rust",
        _ => {}
    }
    let ext = base.rsplit_once('.').map_or("", |(_, extension)| extension);
    match ext {
        "go" => "go",
        "rs" => "rust",
        "c" | "h" => "c",
        "cc" | "cpp" | "cxx" | "hh" | "hpp" | "hxx" => "cpp",
        "php" => "php",
        "ts" | "tsx" => "typescript",
        "js" | "jsx" | "mjs" | "cjs" => "javascript",
        "sql" => "sql",
        "yaml" | "yml" => "yaml",
        "json" => "json",
        "md" | "mdx" => "markdown",
        "sh" | "bash" | "zsh" | "fish" => "shell",
        "toml" => "toml",
        "html" | "htm" => "html",
        "css" => "css",
        "swift" | "xcconfig" | "pbxproj" => "swift",
        "py" | "pyi" => "python",
        "tf" | "tfvars" | "hcl" => "terraform",
        "rb" => "ruby",
        "kt" => "kotlin",
        "cs" => "csharp",
        "proto" => "protobuf",
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_and_infer_languages_cover_aliases_and_rejections() {
        let norm_cases = [
            ("golang", Ok("go")),
            ("RS", Ok("rust")),
            ("tsx", Ok("typescript")),
            ("k8s", Ok("kubernetes")),
            ("none", Err(())),
            ("all", Err(())),
            ("-bad", Err(())),
            ("", Err(())),
        ];
        for (input, want) in norm_cases {
            let got = normalize_language(input);
            match want {
                Ok(expected) => assert_eq!(got.as_deref(), Ok(expected), "input {input}"),
                Err(()) => assert!(got.is_err(), "input {input} expected err"),
            }
        }

        assert_eq!(infer_review_language("deploy/Dockerfile.worker"), "docker");
        assert_eq!(infer_review_language("crates/api/src/lib.rs"), "rust");
        assert_eq!(infer_review_language("Cargo.toml"), "rust");
        assert_eq!(infer_review_language("go.mod"), "go");
        assert_eq!(infer_review_language("go.work"), "go");
        assert_eq!(infer_review_language("Config/Debug.xcconfig"), "swift");
        assert_eq!(
            infer_review_language("App.xcodeproj/project.pbxproj"),
            "swift"
        );
        assert_eq!(infer_review_language("web/App.tsx"), "typescript");
        assert_eq!(infer_review_language("types/api.pyi"), "python");
        assert_eq!(infer_review_language("infra/prod.tfvars"), "terraform");
        assert_eq!(infer_review_language("Makefile"), "");
    }
}
