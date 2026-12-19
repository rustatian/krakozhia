use std::borrow::Cow;

use gpui::{
    AnyElement, AssetSource, Hsla, IntoElement as _, Pixels, SharedString, Styled as _, svg,
};
use gpui_component::{Icon, Sizable as _, Size};

use crate::theme::ThemePalette;

/// Embedded asset path for the Krakozhia application mark SVG.
pub const KRAKOZHIA_MARK_PATH: &str = "icons/krakozhia-mark.svg";

/// Standardized icon sizes aligned with the Linear and OpenCode desktop visual rhythm.
pub const ICON_NAV: f32 = 15.5;
pub const ICON_TOOLBAR: f32 = 15.0;
pub const ICON_ROW: f32 = 14.0;
pub const ICON_MICRO: f32 = 12.5;

const CUSTOM_ICONS: &[(&str, &[u8])] = &[
    (
        KRAKOZHIA_MARK_PATH,
        include_bytes!("../assets/icons/krakozhia-mark.svg"),
    ),
    (
        "icons/file-rs.svg",
        include_bytes!("../assets/icons/file-rs.svg"),
    ),
    (
        "icons/file-swift.svg",
        include_bytes!("../assets/icons/file-swift.svg"),
    ),
    (
        "icons/file-py.svg",
        include_bytes!("../assets/icons/file-py.svg"),
    ),
    (
        "icons/file-php.svg",
        include_bytes!("../assets/icons/file-php.svg"),
    ),
    (
        "icons/file-c.svg",
        include_bytes!("../assets/icons/file-c.svg"),
    ),
    (
        "icons/file-web.svg",
        include_bytes!("../assets/icons/file-web.svg"),
    ),
    (
        "icons/file-css.svg",
        include_bytes!("../assets/icons/file-css.svg"),
    ),
    (
        "icons/file-hcl.svg",
        include_bytes!("../assets/icons/file-hcl.svg"),
    ),
    (
        "icons/file-make.svg",
        include_bytes!("../assets/icons/file-make.svg"),
    ),
    (
        "icons/file-kt.svg",
        include_bytes!("../assets/icons/file-kt.svg"),
    ),
    (
        "icons/file-java.svg",
        include_bytes!("../assets/icons/file-java.svg"),
    ),
    (
        "icons/file-rb.svg",
        include_bytes!("../assets/icons/file-rb.svg"),
    ),
    (
        "icons/file-go.svg",
        include_bytes!("../assets/icons/file-go.svg"),
    ),
    (
        "icons/file-ts.svg",
        include_bytes!("../assets/icons/file-ts.svg"),
    ),
    (
        "icons/file-js.svg",
        include_bytes!("../assets/icons/file-js.svg"),
    ),
    (
        "icons/file-cargo.svg",
        include_bytes!("../assets/icons/file-cargo.svg"),
    ),
    (
        "icons/file-proto.svg",
        include_bytes!("../assets/icons/file-proto.svg"),
    ),
    (
        "icons/file-sql.svg",
        include_bytes!("../assets/icons/file-sql.svg"),
    ),
    (
        "icons/file-toml.svg",
        include_bytes!("../assets/icons/file-toml.svg"),
    ),
    (
        "icons/file-yaml.svg",
        include_bytes!("../assets/icons/file-yaml.svg"),
    ),
    (
        "icons/file-json.svg",
        include_bytes!("../assets/icons/file-json.svg"),
    ),
    (
        "icons/file-md.svg",
        include_bytes!("../assets/icons/file-md.svg"),
    ),
    (
        "icons/file-docker.svg",
        include_bytes!("../assets/icons/file-docker.svg"),
    ),
    (
        "icons/file-shell.svg",
        include_bytes!("../assets/icons/file-shell.svg"),
    ),
    (
        "icons/file-svg.svg",
        include_bytes!("../assets/icons/file-svg.svg"),
    ),
    (
        "icons/file-generic.svg",
        include_bytes!("../assets/icons/file-generic.svg"),
    ),
];

fn custom_asset_bytes(path: &str) -> Option<&'static [u8]> {
    CUSTOM_ICONS
        .iter()
        .find_map(|(asset_path, bytes)| (*asset_path == path).then_some(*bytes))
}

/// Composite GPUI `AssetSource` serving custom vector marks first and falling back to all 1,830 Lucide icons.
pub struct DesktopAssets;

impl AssetSource for DesktopAssets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        if path.is_empty() {
            return Ok(None);
        }
        // Check custom embedded marks before `AllAssets::load`, which returns Err on unknown paths.
        if let Some(bytes) = custom_asset_bytes(path) {
            return Ok(Some(Cow::Borrowed(bytes)));
        }
        gpui_kit_assets::AllAssets.load(path)
    }

    fn list(&self, path: &str) -> gpui::Result<Vec<SharedString>> {
        let mut items: Vec<SharedString> = CUSTOM_ICONS
            .iter()
            .filter(|&&(asset_path, _)| asset_path.starts_with(path))
            .map(|&(asset_path, _)| asset_path.into())
            .collect();
        items.extend(gpui_kit_assets::AllAssets.list(path)?);
        Ok(items)
    }
}

/// Builds a sized and tinted Lucide icon from the full `gpui_kit_assets::IconName` catalog.
pub fn lucide_icon(name: gpui_kit_assets::IconName, size: Pixels, color: Hsla) -> Icon {
    Icon::new(name)
        .with_size(Size::Size(size))
        .text_color(color)
}

/// Colored Winc-style file-type icon mapped from repository file names and extensions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FileTypeIcon {
    Rust,
    Go,
    Swift,
    Python,
    Php,
    C,
    Web,
    Css,
    Hcl,
    Build,
    Kotlin,
    Java,
    Ruby,
    TypeScript,
    JavaScript,
    Cargo,
    Proto,
    Sql,
    Toml,
    Yaml,
    Json,
    Markdown,
    Docker,
    Shell,
    Svg,
    Generic,
}

impl FileTypeIcon {
    /// Resolves the icon variant for a repository-relative path or basename.
    pub fn for_path(path: &str) -> Self {
        let file_name = path.rsplit(['/', '\\']).next().unwrap_or(path).trim();
        let lower_name = file_name.to_ascii_lowercase();

        if lower_name == "cargo.toml" || lower_name == "cargo.lock" {
            return Self::Cargo;
        }
        if lower_name == "go.mod" || lower_name == "go.sum" || lower_name == "go.work" {
            return Self::Go;
        }
        if lower_name == "package.resolved" {
            return Self::Json;
        }
        if matches!(
            lower_name.as_str(),
            "makefile" | "gnumakefile" | "cmakelists.txt"
        ) {
            return Self::Build;
        }
        if matches!(lower_name.as_str(), "gemfile" | "rakefile" | "podfile") {
            return Self::Ruby;
        }
        if lower_name == "dockerfile"
            || lower_name == "containerfile"
            || lower_name.starts_with("dockerfile.")
            || lower_name.ends_with(".dockerfile")
        {
            return Self::Docker;
        }

        let ext = lower_name
            .rsplit_once('.')
            .filter(|(stem, _)| !stem.is_empty())
            .map_or("", |(_, ext)| ext);
        match ext {
            "rs" => Self::Rust,
            "go" => Self::Go,
            "swift" => Self::Swift,
            "py" | "pyi" => Self::Python,
            "php" | "phtml" => Self::Php,
            "c" | "h" | "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx" | "m" | "mm" => Self::C,
            "html" | "htm" | "xml" | "plist" | "entitlements" | "storyboard" | "xib" => Self::Web,
            "css" | "scss" | "sass" => Self::Css,
            "tf" | "tfvars" | "hcl" => Self::Hcl,
            "mk" | "pbxproj" | "xcconfig" | "modulemap" => Self::Build,
            "kt" | "kts" => Self::Kotlin,
            "java" => Self::Java,
            "rb" | "erb" => Self::Ruby,
            "ts" | "tsx" | "mts" | "cts" => Self::TypeScript,
            "js" | "jsx" | "mjs" | "cjs" => Self::JavaScript,
            "proto" => Self::Proto,
            "sql" => Self::Sql,
            "toml" => Self::Toml,
            "yaml" | "yml" => Self::Yaml,
            "json" | "jsonc" | "xcstrings" => Self::Json,
            "md" | "mdx" | "markdown" => Self::Markdown,
            "sh" | "bash" | "zsh" | "fish" => Self::Shell,
            "svg" => Self::Svg,
            _ => Self::Generic,
        }
    }

    /// Returns the embedded SVG asset path for this file type.
    pub const fn asset_path(self) -> &'static str {
        match self {
            Self::Rust => "icons/file-rs.svg",
            Self::Go => "icons/file-go.svg",
            Self::Swift => "icons/file-swift.svg",
            Self::Python => "icons/file-py.svg",
            Self::Php => "icons/file-php.svg",
            Self::C => "icons/file-c.svg",
            Self::Web => "icons/file-web.svg",
            Self::Css => "icons/file-css.svg",
            Self::Hcl => "icons/file-hcl.svg",
            Self::Build => "icons/file-make.svg",
            Self::Kotlin => "icons/file-kt.svg",
            Self::Java => "icons/file-java.svg",
            Self::Ruby => "icons/file-rb.svg",
            Self::TypeScript => "icons/file-ts.svg",
            Self::JavaScript => "icons/file-js.svg",
            Self::Cargo => "icons/file-cargo.svg",
            Self::Proto => "icons/file-proto.svg",
            Self::Sql => "icons/file-sql.svg",
            Self::Toml => "icons/file-toml.svg",
            Self::Yaml => "icons/file-yaml.svg",
            Self::Json => "icons/file-json.svg",
            Self::Markdown => "icons/file-md.svg",
            Self::Docker => "icons/file-docker.svg",
            Self::Shell => "icons/file-shell.svg",
            Self::Svg => "icons/file-svg.svg",
            Self::Generic => "icons/file-generic.svg",
        }
    }

    /// Returns the OpenCode accent color paired with this file type.
    pub fn color(self, palette: ThemePalette) -> Hsla {
        match self {
            Self::Rust | Self::Cargo | Self::Swift | Self::Java | Self::Web => palette.orange,
            Self::Go | Self::Proto | Self::Shell | Self::Css => palette.aqua,
            Self::TypeScript | Self::Sql | Self::Docker | Self::Python | Self::C => palette.info,
            Self::JavaScript | Self::Toml => palette.warn,
            Self::Yaml | Self::Svg | Self::Php | Self::Hcl | Self::Kotlin => palette.ai,
            Self::Markdown => palette.ok,
            Self::Ruby => palette.danger,
            Self::Json | Self::Build | Self::Generic => palette.fg_muted,
        }
    }

    /// Renders this file-type SVG at the requested size and OpenCode tint.
    pub fn render(self, size: Pixels, palette: ThemePalette) -> AnyElement {
        svg()
            .path(self.asset_path())
            .size(size)
            .text_color(self.color(palette))
            .flex_shrink_0()
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit_assets::IconName;

    use super::*;

    #[test]
    fn desktop_assets_load_custom_marks_without_text_elements() {
        let mark = DesktopAssets
            .load(KRAKOZHIA_MARK_PATH)
            .expect("load mark asset")
            .expect("mark asset present");
        let mark_str = std::str::from_utf8(&mark).expect("utf8 mark svg");
        assert!(mark_str.contains("<svg"));
        assert!(!mark_str.to_ascii_lowercase().contains("<text"));

        let variants = [
            FileTypeIcon::Rust,
            FileTypeIcon::Go,
            FileTypeIcon::Swift,
            FileTypeIcon::Python,
            FileTypeIcon::Php,
            FileTypeIcon::C,
            FileTypeIcon::Web,
            FileTypeIcon::Css,
            FileTypeIcon::Hcl,
            FileTypeIcon::Build,
            FileTypeIcon::Kotlin,
            FileTypeIcon::Java,
            FileTypeIcon::Ruby,
            FileTypeIcon::TypeScript,
            FileTypeIcon::JavaScript,
            FileTypeIcon::Cargo,
            FileTypeIcon::Proto,
            FileTypeIcon::Sql,
            FileTypeIcon::Toml,
            FileTypeIcon::Yaml,
            FileTypeIcon::Json,
            FileTypeIcon::Markdown,
            FileTypeIcon::Docker,
            FileTypeIcon::Shell,
            FileTypeIcon::Svg,
            FileTypeIcon::Generic,
        ];
        for variant in variants {
            let bytes = DesktopAssets
                .load(variant.asset_path())
                .expect("load custom file svg")
                .expect("custom file svg present");
            let text = std::str::from_utf8(&bytes).expect("utf8 file svg");
            assert!(
                text.contains("<svg"),
                "{} missing <svg",
                variant.asset_path()
            );
            assert!(
                !text.to_ascii_lowercase().contains("<text"),
                "{} contains <text element",
                variant.asset_path()
            );
        }
    }

    #[test]
    fn desktop_assets_load_extended_lucide_icons() {
        let extended = [
            IconName::GitPullRequest,
            IconName::Sparkles,
            IconName::Activity,
            IconName::House,
            IconName::TriangleAlert,
        ];
        for icon in extended {
            let path = icon.path();
            let loaded = DesktopAssets
                .load(&path)
                .unwrap_or_else(|err| panic!("failed to load {path}: {err}"))
                .unwrap_or_else(|| panic!("missing icon asset {path}"));
            let text = std::str::from_utf8(&loaded).expect("utf8 lucide svg");
            assert!(text.contains("<svg"), "{path} missing <svg");
        }
    }

    #[test]
    fn file_type_icon_for_path_table() {
        let cases = [
            ("desktop/src/main.rs", FileTypeIcon::Rust),
            ("internal/eventbus/bus.go", FileTypeIcon::Go),
            ("go.mod", FileTypeIcon::Go),
            ("go.sum", FileTypeIcon::Go),
            ("go.work", FileTypeIcon::Go),
            ("Slowo/Cards.swift", FileTypeIcon::Swift),
            ("Package.swift", FileTypeIcon::Swift),
            ("Package.resolved", FileTypeIcon::Json),
            ("Localizable.xcstrings", FileTypeIcon::Json),
            ("Slowo.entitlements", FileTypeIcon::Web),
            ("Info.plist", FileTypeIcon::Web),
            ("Main.storyboard", FileTypeIcon::Web),
            ("Launch.xib", FileTypeIcon::Web),
            ("index.html", FileTypeIcon::Web),
            ("schema.xml", FileTypeIcon::Web),
            ("styles.scss", FileTypeIcon::Css),
            ("main.tf", FileTypeIcon::Hcl),
            ("vars.tfvars", FileTypeIcon::Hcl),
            ("terragrunt.hcl", FileTypeIcon::Hcl),
            ("Makefile", FileTypeIcon::Build),
            ("CMakeLists.txt", FileTypeIcon::Build),
            ("Slowo.xcodeproj/project.pbxproj", FileTypeIcon::Build),
            ("Config.xcconfig", FileTypeIcon::Build),
            ("module.modulemap", FileTypeIcon::Build),
            ("script.py", FileTypeIcon::Python),
            ("index.php", FileTypeIcon::Php),
            ("bridge.mm", FileTypeIcon::C),
            ("main.hpp", FileTypeIcon::C),
            ("App.kt", FileTypeIcon::Kotlin),
            ("Main.java", FileTypeIcon::Java),
            ("Gemfile", FileTypeIcon::Ruby),
            ("app.rb", FileTypeIcon::Ruby),
            ("web/src/app.tsx", FileTypeIcon::TypeScript),
            ("scripts/index.mjs", FileTypeIcon::JavaScript),
            ("desktop/Cargo.toml", FileTypeIcon::Cargo),
            ("desktop/Cargo.lock", FileTypeIcon::Cargo),
            ("proto/krakozhia/v1/workspace.proto", FileTypeIcon::Proto),
            ("migrations/035_init.sql", FileTypeIcon::Sql),
            ("buf.yaml", FileTypeIcon::Yaml),
            ("config/settings.toml", FileTypeIcon::Toml),
            ("desktop/assets/themes/opencode.json", FileTypeIcon::Json),
            ("README.md", FileTypeIcon::Markdown),
            ("Dockerfile", FileTypeIcon::Docker),
            ("deploy/service.dockerfile", FileTypeIcon::Docker),
            ("scripts/setup.zsh", FileTypeIcon::Shell),
            ("docs/diagrams/architecture.svg", FileTypeIcon::Svg),
            ("CARGO.TOML", FileTypeIcon::Cargo),
            ("go", FileTypeIcon::Generic),
            ("sh", FileTypeIcon::Generic),
            (".rs", FileTypeIcon::Generic),
            ("LICENSE", FileTypeIcon::Generic),
        ];

        for (path, expected) in cases {
            assert_eq!(FileTypeIcon::for_path(path), expected, "path={path}");
        }
    }
}
