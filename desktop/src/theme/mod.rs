use std::borrow::Cow;
use std::rc::Rc;

use anyhow::Context as _;
use gpui::{App, Hsla, Window, rgb, rgba};
use gpui_component::{Theme, ThemeConfig, ThemeMode};
use serde::{Deserialize, Serialize};

const OPENCODE_DARK_JSON: &str = include_str!("../../assets/themes/opencode-dark.json");
const OPENCODE_LIGHT_JSON: &str = include_str!("../../assets/themes/opencode-light.json");

const OPEN_MONO_REGULAR: &[u8] = include_bytes!("../../assets/fonts/OpenMono-Regular.ttf");
const OPEN_MONO_MEDIUM: &[u8] = include_bytes!("../../assets/fonts/OpenMono-Medium.ttf");
const OPEN_MONO_MEDIUM_ITALIC: &[u8] =
    include_bytes!("../../assets/fonts/OpenMono-MediumItalic.ttf");
const OPEN_MONO_SEMI_BOLD: &[u8] = include_bytes!("../../assets/fonts/OpenMono-SemiBold.ttf");
const OPEN_MONO_BOLD: &[u8] = include_bytes!("../../assets/fonts/OpenMono-Bold.ttf");

/// User-selected appearance preference persisted in settings.json.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemePreference {
    Dark,
    Light,
    #[default]
    System,
}

impl ThemePreference {
    /// Returns the next preference in the Dark -> Light -> System cycle.
    pub fn next(self) -> Self {
        match self {
            Self::Dark => Self::Light,
            Self::Light => Self::System,
            Self::System => Self::Dark,
        }
    }

    /// Returns a human-readable label for buttons and status tooltips.
    pub fn label(self) -> &'static str {
        match self {
            Self::Dark => "Dark",
            Self::Light => "Light",
            Self::System => "System",
        }
    }

    /// Resolves this preference into a concrete dark/light mode.
    pub fn resolve_mode(self, system_mode: ThemeMode) -> ThemeMode {
        match self {
            Self::Dark => ThemeMode::Dark,
            Self::Light => ThemeMode::Light,
            Self::System => system_mode,
        }
    }
}

/// Foreground, background, and border color trio for diagram nodes and status badges.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ToneStyle {
    pub bg: Hsla,
    pub border: Hsla,
    pub fg: Hsla,
}

/// OpenCode / Hex semantic color palette for light and dark macOS appearances.
#[derive(Debug, Clone, Copy)]
pub struct ThemePalette {
    /// Deep window backdrop behind the sidebar and raised content panel.
    pub bg_deep: Hsla,
    /// Primary content panel background (`bg_base`).
    pub bg: Hsla,
    /// Subtle card and toolbar surface (`layer_01`).
    pub surface: Hsla,
    /// Secondary control track and recessed surface (`layer_02`).
    pub surface_2: Hsla,
    /// Elevated subtle fill and keycap surface (`layer_03`).
    pub surface_3: Hsla,
    /// Raised card or selected segment surface.
    pub surface_elevated: Hsla,
    /// Translucent pointer hover overlay.
    pub hover: Hsla,
    /// Translucent pressed overlay.
    pub pressed: Hsla,
    /// Modal backdrop scrim overlay.
    pub scrim: Hsla,
    /// Standard control and panel hairline border.
    pub border: Hsla,
    /// Subtle internal row divider hairline.
    pub border_subtle: Hsla,
    /// Stronger emphasized border for hover and active controls.
    pub border_strong: Hsla,
    /// Keyboard focus ring border.
    pub border_focus: Hsla,
    /// Primary body and heading text.
    pub fg: Hsla,
    /// Secondary muted text and icons.
    pub fg_muted: Hsla,
    /// Faint metadata, timestamps, and placeholders.
    pub fg_subtle: Hsla,
    /// Translucent inline code background tint matching OpenCode (`text-base @ 8%`).
    pub inline_code_bg: Hsla,
    /// High-contrast solid primary action fill (at most one per screen).
    pub primary_bg: Hsla,
    /// High-contrast solid primary action foreground and icon color.
    pub primary_fg: Hsla,
    /// Interactive accent text and link color.
    pub accent: Hsla,
    /// Foreground color rendered over solid accent fills.
    pub accent_fg: Hsla,
    /// Brand highlight color.
    pub brand: Hsla,
    pub ok: Hsla,
    pub ok_bg: Hsla,
    pub ok_border: Hsla,
    pub warn: Hsla,
    pub warn_bg: Hsla,
    pub warn_border: Hsla,
    pub danger: Hsla,
    pub danger_bg: Hsla,
    pub danger_border: Hsla,
    pub info: Hsla,
    pub info_bg: Hsla,
    pub info_border: Hsla,
    pub ai: Hsla,
    pub ai_bg: Hsla,
    pub ai_border: Hsla,
    pub orange: Hsla,
    pub aqua: Hsla,
    /// Diff line and word-level emphasis tokens aligned with OpenCode.
    pub diff_add_bg: Hsla,
    pub diff_add_strong_bg: Hsla,
    pub diff_add_fg: Hsla,
    pub diff_del_bg: Hsla,
    pub diff_del_strong_bg: Hsla,
    pub diff_del_fg: Hsla,
    pub diff_hunk_bg: Hsla,
    /// Subtle accent-tinted background for inline code annotation trays (`--diffs-comment-bg`).
    pub diff_comment_bg: Hsla,
    /// OpenCode interactive accent fill for hover-revealed gutter controls (`icon-interactive-base`).
    pub interactive: Hsla,
    pub diagram_cream: ToneStyle,
    pub diagram_yellow: ToneStyle,
    pub diagram_green: ToneStyle,
    pub diagram_aqua: ToneStyle,
    pub diagram_orange: ToneStyle,
    pub diagram_purple: ToneStyle,
    pub diagram_neutral: ToneStyle,
}

impl ThemePalette {
    /// Returns the OpenCode Dark or Light semantic palette.
    pub fn for_mode(mode: ThemeMode) -> Self {
        match mode {
            ThemeMode::Dark => Self {
                bg_deep: rgb(0x080808).into(),
                bg: rgb(0x161616).into(),
                surface: rgb(0x1d1d1d).into(),
                surface_2: rgb(0x242424).into(),
                surface_3: rgb(0x2e2e2e).into(),
                surface_elevated: rgb(0x2a2a2a).into(),
                hover: rgba(0xffffff0f).into(),
                pressed: rgba(0xffffff1a).into(),
                scrim: rgba(0x00000099).into(),
                border: rgba(0xffffff1a).into(),
                border_subtle: rgba(0xffffff14).into(),
                border_strong: rgba(0xffffff33).into(),
                border_focus: rgb(0xa2bcff).into(),
                fg: rgb(0xfafafa).into(),
                fg_muted: rgb(0xaeaeae).into(),
                fg_subtle: rgb(0x8c8c8c).into(),
                inline_code_bg: rgba(0xfafafa14).into(),
                primary_bg: rgb(0xfafafa).into(),
                primary_fg: rgb(0x161616).into(),
                accent: rgb(0xa2bcff).into(),
                accent_fg: rgb(0x161616).into(),
                brand: rgb(0xfc533a).into(),
                ok: rgb(0x6bd586).into(),
                ok_bg: rgb(0x14361d).into(),
                ok_border: rgb(0x1d783c).into(),
                warn: rgb(0xf2cf76).into(),
                warn_bg: rgb(0x332b18).into(),
                warn_border: rgb(0xac8833).into(),
                danger: rgb(0xf17471).into(),
                danger_bg: rgb(0x361213).into(),
                danger_border: rgb(0x97252b).into(),
                info: rgb(0x7698fd).into(),
                info_bg: rgb(0x021945).into(),
                info_border: rgb(0x2c47c8).into(),
                ai: rgb(0xedb2f1).into(),
                ai_bg: rgba(0xedb2f11f).into(),
                ai_border: rgba(0xedb2f14d).into(),
                orange: rgb(0xffc1a4).into(),
                aqua: rgb(0x93e9f6).into(),
                diff_add_bg: rgb(0x122619).into(),
                diff_add_strong_bg: rgba(0x6bd5861e).into(),
                diff_add_fg: rgb(0x6bd586).into(),
                diff_del_bg: rgb(0x2c1517).into(),
                diff_del_strong_bg: rgba(0xf1747121).into(),
                diff_del_fg: rgb(0xf17471).into(),
                diff_hunk_bg: rgb(0x1d2129).into(),
                diff_comment_bg: rgb(0x181a23).into(),
                interactive: rgb(0x1456f7).into(),
                diagram_cream: ToneStyle {
                    bg: rgb(0x242424).into(),
                    border: rgba(0xffffff29).into(),
                    fg: rgb(0xfafafa).into(),
                },
                diagram_yellow: ToneStyle {
                    bg: rgb(0x3a321d).into(),
                    border: rgb(0xac8833).into(),
                    fg: rgb(0xfafafa).into(),
                },
                diagram_green: ToneStyle {
                    bg: rgb(0x14361d).into(),
                    border: rgb(0x1d783c).into(),
                    fg: rgb(0xfafafa).into(),
                },
                diagram_aqua: ToneStyle {
                    bg: rgba(0x93e9f61a).into(),
                    border: rgba(0x93e9f652).into(),
                    fg: rgb(0xfafafa).into(),
                },
                diagram_orange: ToneStyle {
                    bg: rgba(0xffc1a41a).into(),
                    border: rgba(0xffc1a452).into(),
                    fg: rgb(0xfafafa).into(),
                },
                diagram_purple: ToneStyle {
                    bg: rgba(0x9e99f71f).into(),
                    border: rgba(0x9e99f75c).into(),
                    fg: rgb(0xfafafa).into(),
                },
                diagram_neutral: ToneStyle {
                    bg: rgb(0x202020).into(),
                    border: rgba(0xffffff1f).into(),
                    fg: rgb(0xfafafa).into(),
                },
            },
            ThemeMode::Light => Self {
                bg_deep: rgb(0xfafafa).into(),
                bg: rgb(0xffffff).into(),
                surface: rgb(0xfafafa).into(),
                surface_2: rgb(0xf2f2f2).into(),
                surface_3: rgb(0xeeeeee).into(),
                surface_elevated: rgb(0xffffff).into(),
                hover: rgba(0x0000000a).into(),
                pressed: rgba(0x00000014).into(),
                scrim: rgba(0x00000066).into(),
                border: rgba(0x0000001a).into(),
                border_subtle: rgba(0x00000014).into(),
                border_strong: rgba(0x00000033).into(),
                border_focus: rgb(0x7698fd).into(),
                fg: rgb(0x161616).into(),
                fg_muted: rgb(0x5c5c5c).into(),
                fg_subtle: rgb(0x6b6b6b).into(),
                inline_code_bg: rgba(0x16161614).into(),
                primary_bg: rgb(0x242424).into(),
                primary_fg: rgb(0xffffff).into(),
                accent: rgb(0x3b5cf6).into(),
                accent_fg: rgb(0xffffff).into(),
                brand: rgb(0xfc533a).into(),
                ok: rgb(0x1d783c).into(),
                ok_bg: rgb(0xe7f9ea).into(),
                ok_border: rgb(0xb8e9c1).into(),
                warn: rgb(0x805711).into(),
                warn_bg: rgb(0xfefaec).into(),
                warn_border: rgb(0xf7e5b5).into(),
                danger: rgb(0xb82d35).into(),
                danger_bg: rgb(0xfceceb).into(),
                danger_border: rgb(0xf2bbb7).into(),
                info: rgb(0x3250df).into(),
                info_bg: rgb(0xecf1fe).into(),
                info_border: rgb(0xc3d4fd).into(),
                ai: rgb(0x8c1896).into(),
                ai_bg: rgba(0x8c189614).into(),
                ai_border: rgba(0x8c189640).into(),
                orange: rgb(0xb35624).into(),
                aqua: rgb(0x006c85).into(),
                diff_add_bg: rgb(0xedfbf0).into(),
                diff_add_strong_bg: rgba(0x1d783c26).into(),
                diff_add_fg: rgb(0x1d783c).into(),
                diff_del_bg: rgb(0xfdf1f0).into(),
                diff_del_strong_bg: rgba(0xb82d3524).into(),
                diff_del_fg: rgb(0xb82d35).into(),
                diff_hunk_bg: rgb(0xf0f2f5).into(),
                diff_comment_bg: rgb(0xf1f3fc).into(),
                interactive: rgb(0x054dfd).into(),
                diagram_cream: ToneStyle {
                    bg: rgb(0xf8f8f8).into(),
                    border: rgba(0x00000024).into(),
                    fg: rgb(0x161616).into(),
                },
                diagram_yellow: ToneStyle {
                    bg: rgb(0xfefaec).into(),
                    border: rgb(0xf7e5b5).into(),
                    fg: rgb(0x161616).into(),
                },
                diagram_green: ToneStyle {
                    bg: rgb(0xe7f9ea).into(),
                    border: rgb(0xb8e9c1).into(),
                    fg: rgb(0x161616).into(),
                },
                diagram_aqua: ToneStyle {
                    bg: rgba(0x007b8014).into(),
                    border: rgba(0x007b8045).into(),
                    fg: rgb(0x161616).into(),
                },
                diagram_orange: ToneStyle {
                    bg: rgba(0xd1642714).into(),
                    border: rgba(0xd1642745).into(),
                    fg: rgb(0x161616).into(),
                },
                diagram_purple: ToneStyle {
                    bg: rgba(0x5230c214).into(),
                    border: rgba(0x5230c240).into(),
                    fg: rgb(0x161616).into(),
                },
                diagram_neutral: ToneStyle {
                    bg: rgb(0xf2f2f2).into(),
                    border: rgba(0x0000001f).into(),
                    fg: rgb(0x161616).into(),
                },
            },
        }
    }

    /// Returns the success semantic badge tone.
    pub fn ok_tone(self) -> ToneStyle {
        ToneStyle {
            bg: self.ok_bg,
            border: self.ok_border,
            fg: self.ok,
        }
    }

    /// Returns the warning semantic badge tone.
    pub fn warn_tone(self) -> ToneStyle {
        ToneStyle {
            bg: self.warn_bg,
            border: self.warn_border,
            fg: self.warn,
        }
    }

    /// Returns the danger semantic badge tone.
    pub fn danger_tone(self) -> ToneStyle {
        ToneStyle {
            bg: self.danger_bg,
            border: self.danger_border,
            fg: self.danger,
        }
    }

    /// Returns the informational semantic badge tone.
    pub fn info_tone(self) -> ToneStyle {
        ToneStyle {
            bg: self.info_bg,
            border: self.info_border,
            fg: self.info,
        }
    }

    /// Returns the AI/agent semantic badge tone.
    pub fn ai_tone(self) -> ToneStyle {
        ToneStyle {
            bg: self.ai_bg,
            border: self.ai_border,
            fg: self.ai,
        }
    }
}

/// Bundled monospaced typeface family for code, SHAs, and tabular numbers.
pub const MONO_FONT: &str = "OpenMono";

/// Registers the bundled OpenMono TrueType faces with GPUI's text system.
pub fn register_bundled_fonts(cx: &App) -> anyhow::Result<()> {
    cx.text_system()
        .add_fonts(vec![
            Cow::Borrowed(OPEN_MONO_REGULAR),
            Cow::Borrowed(OPEN_MONO_MEDIUM),
            Cow::Borrowed(OPEN_MONO_MEDIUM_ITALIC),
            Cow::Borrowed(OPEN_MONO_SEMI_BOLD),
            Cow::Borrowed(OPEN_MONO_BOLD),
        ])
        .context("register bundled OpenMono fonts")
}

/// Parses the bundled OpenCode Dark theme configuration.
fn dark_theme_config() -> anyhow::Result<Rc<ThemeConfig>> {
    serde_json::from_str::<ThemeConfig>(OPENCODE_DARK_JSON)
        .map(Rc::new)
        .context("parse opencode-dark.json")
}

/// Parses the bundled OpenCode Light theme configuration.
fn light_theme_config() -> anyhow::Result<Rc<ThemeConfig>> {
    serde_json::from_str::<ThemeConfig>(OPENCODE_LIGHT_JSON)
        .map(Rc::new)
        .context("parse opencode-light.json")
}

pub(crate) struct PreparedTheme {
    mode: ThemeMode,
    config: Rc<ThemeConfig>,
}

pub(crate) fn prepare_theme(
    pref: ThemePreference,
    window: Option<&Window>,
    cx: &App,
) -> anyhow::Result<PreparedTheme> {
    let appearance = window
        .map(|w| w.appearance())
        .unwrap_or_else(|| cx.window_appearance());
    let system_mode = ThemeMode::from(appearance);
    let mode = pref.resolve_mode(system_mode);
    let config = match mode {
        ThemeMode::Dark => dark_theme_config()?,
        ThemeMode::Light => light_theme_config()?,
    };
    Ok(PreparedTheme { mode, config })
}

pub(crate) fn apply_prepared_theme(
    prepared: &PreparedTheme,
    mut window: Option<&mut Window>,
    cx: &mut App,
) -> ThemeMode {
    Theme::change(prepared.mode, window.as_deref_mut(), cx);
    Theme::update(cx, |theme| {
        theme.apply_config(&prepared.config);
        theme.focus_ring = false;
    });
    if let Some(window) = window {
        let palette = ThemePalette::for_mode(prepared.mode);
        crate::macos_window::sync_window_background(window, palette.bg_deep.into());
    }
    prepared.mode
}

/// Applies the requested OpenCode theme preference to the active GPUI theme state.
pub fn apply_theme(
    pref: ThemePreference,
    window: Option<&mut Window>,
    cx: &mut App,
) -> anyhow::Result<ThemeMode> {
    let prepared = prepare_theme(pref, window.as_deref(), cx)?;
    Ok(apply_prepared_theme(&prepared, window, cx))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_themes_deserialize_with_open_mono_font() {
        let dark = dark_theme_config().expect("parse opencode dark config");
        assert_eq!(dark.mode, ThemeMode::Dark);
        assert_eq!(dark.font_size, Some(14.0));
        assert_eq!(dark.mono_font_size, Some(13.0));
        assert_eq!(dark.mono_font_family.as_deref(), Some("OpenMono"));
        assert_eq!(dark.colors.background.as_deref(), Some("#161616"));
        assert_eq!(dark.colors.foreground.as_deref(), Some("#fafafa"));
        assert_eq!(dark.colors.selection.as_deref(), Some("#a2bcff40"));
        assert_ne!(dark.colors.selection, dark.colors.accent);
        let dark_hl = dark.highlight.as_ref().expect("dark highlight config");
        assert!(dark_hl.syntax.keyword.is_some());
        assert!(dark_hl.syntax.comment_doc.is_some());

        let light = light_theme_config().expect("parse opencode light config");
        assert_eq!(light.mode, ThemeMode::Light);
        assert_eq!(light.font_size, Some(14.0));
        assert_eq!(light.mono_font_size, Some(13.0));
        assert_eq!(light.mono_font_family.as_deref(), Some("OpenMono"));
        assert_eq!(light.colors.background.as_deref(), Some("#ffffff"));
        assert_eq!(light.colors.foreground.as_deref(), Some("#161616"));
        assert_eq!(light.colors.selection.as_deref(), Some("#3b5cf629"));
        assert_ne!(light.colors.selection, light.colors.accent);
        let light_hl = light.highlight.as_ref().expect("light highlight config");
        assert!(light_hl.syntax.keyword.is_some());
        assert!(light_hl.syntax.comment_doc.is_some());
    }

    #[test]
    fn theme_preference_cycle_and_resolution_table() {
        struct PrefCase {
            pref: ThemePreference,
            next: ThemePreference,
            system_dark: ThemeMode,
            system_light: ThemeMode,
        }

        let cases = [
            PrefCase {
                pref: ThemePreference::Dark,
                next: ThemePreference::Light,
                system_dark: ThemeMode::Dark,
                system_light: ThemeMode::Dark,
            },
            PrefCase {
                pref: ThemePreference::Light,
                next: ThemePreference::System,
                system_dark: ThemeMode::Light,
                system_light: ThemeMode::Light,
            },
            PrefCase {
                pref: ThemePreference::System,
                next: ThemePreference::Dark,
                system_dark: ThemeMode::Dark,
                system_light: ThemeMode::Light,
            },
        ];

        for case in cases {
            assert_eq!(case.pref.next(), case.next);
            assert_eq!(case.pref.resolve_mode(ThemeMode::Dark), case.system_dark);
            assert_eq!(case.pref.resolve_mode(ThemeMode::Light), case.system_light);
        }
    }
}
