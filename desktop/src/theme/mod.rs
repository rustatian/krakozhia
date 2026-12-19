use std::borrow::Cow;
use std::rc::Rc;

use anyhow::Context as _;
use gpui::{App, Hsla, Window, rgb, rgba};
use gpui_component::{Theme, ThemeConfig, ThemeMode};
use serde::{Deserialize, Serialize};

const GRUVBOX_DARK_JSON: &str = include_str!("../../assets/themes/gruvbox-dark-medium.json");
const GRUVBOX_LIGHT_JSON: &str = include_str!("../../assets/themes/gruvbox-light-medium.json");

const OPEN_MONO_REGULAR: &[u8] = include_bytes!("../../assets/fonts/OpenMono-Regular.ttf");
const OPEN_MONO_MEDIUM: &[u8] = include_bytes!("../../assets/fonts/OpenMono-Medium.ttf");
const OPEN_MONO_MEDIUM_ITALIC: &[u8] =
    include_bytes!("../../assets/fonts/OpenMono-MediumItalic.ttf");
const OPEN_MONO_SEMI_BOLD: &[u8] = include_bytes!("../../assets/fonts/OpenMono-SemiBold.ttf");
const OPEN_MONO_BOLD: &[u8] = include_bytes!("../../assets/fonts/OpenMono-Bold.ttf");

/// User-selected theme mode persisted in settings.json.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemePreference {
    #[default]
    Dark,
    Light,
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

/// Foreground, background, and border color trio for diagram nodes and status pills.
#[derive(Debug, Clone, Copy)]
pub struct ToneStyle {
    pub bg: Hsla,
    pub border: Hsla,
    pub fg: Hsla,
}

/// Extended Gruvbox semantic palette matching the web CSS design tokens.
#[derive(Debug, Clone, Copy)]
pub struct GruvboxPalette {
    /// Background, surface, and hairline contrast tokens for the workspace chrome.
    pub bg: Hsla,
    pub surface: Hsla,
    pub surface_2: Hsla,
    pub surface_3: Hsla,
    pub surface_elevated: Hsla,
    pub hover: Hsla,
    pub border: Hsla,
    pub border_subtle: Hsla,
    pub border_strong: Hsla,
    pub fg: Hsla,
    pub fg_muted: Hsla,
    pub fg_subtle: Hsla,
    pub accent: Hsla,
    pub accent_fg: Hsla,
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
    pub diagram_cream: ToneStyle,
    pub diagram_yellow: ToneStyle,
    pub diagram_green: ToneStyle,
    pub diagram_aqua: ToneStyle,
    pub diagram_orange: ToneStyle,
    pub diagram_purple: ToneStyle,
    pub diagram_neutral: ToneStyle,
}

impl GruvboxPalette {
    /// Returns the Gruvbox Dark Medium or Light Medium semantic palette.
    pub fn for_mode(mode: ThemeMode) -> Self {
        match mode {
            ThemeMode::Dark => Self {
                bg: rgb(0x282828).into(),
                surface: rgb(0x1d2021).into(),
                surface_2: rgb(0x2c2a29).into(),
                surface_3: rgb(0x3c3836).into(),
                surface_elevated: rgb(0x32302f).into(),
                hover: rgb(0x504945).into(),
                border: rgb(0x3c3836).into(),
                border_subtle: rgba(0x3c383688).into(),
                border_strong: rgb(0x504945).into(),
                fg: rgb(0xebdbb2).into(),
                fg_muted: rgb(0xa89984).into(),
                fg_subtle: rgb(0x9d8f7c).into(),
                accent: rgb(0x83a598).into(),
                accent_fg: rgb(0x282828).into(),
                ok: rgb(0xb8bb26).into(),
                ok_bg: rgba(0x98971a24).into(),
                ok_border: rgba(0xb8bb2657).into(),
                warn: rgb(0xd79921).into(),
                warn_bg: rgba(0xd7992124).into(),
                warn_border: rgba(0xd799215c).into(),
                danger: rgb(0xfb4934).into(),
                danger_bg: rgba(0xcc241d2e).into(),
                danger_border: rgba(0xfb493461).into(),
                info: rgb(0x83a598).into(),
                info_bg: rgba(0x4585882e).into(),
                info_border: rgba(0x83a5985c).into(),
                ai: rgb(0xd3869b).into(),
                ai_bg: rgba(0xb1628629).into(),
                ai_border: rgba(0xd3869b57).into(),
                orange: rgb(0xfe8019).into(),
                aqua: rgb(0x8ec07c).into(),
                diagram_cream: ToneStyle {
                    bg: rgba(0xd799211a).into(),
                    border: rgba(0xebdbb266).into(),
                    fg: rgb(0xebdbb2).into(),
                },
                diagram_yellow: ToneStyle {
                    bg: rgba(0xd7992124).into(),
                    border: rgba(0xd7992166).into(),
                    fg: rgb(0xebdbb2).into(),
                },
                diagram_green: ToneStyle {
                    bg: rgba(0x98971a24).into(),
                    border: rgba(0xb8bb265c).into(),
                    fg: rgb(0xebdbb2).into(),
                },
                diagram_aqua: ToneStyle {
                    bg: rgba(0x689d6a24).into(),
                    border: rgba(0x8ec07c5c).into(),
                    fg: rgb(0xebdbb2).into(),
                },
                diagram_orange: ToneStyle {
                    bg: rgba(0xfe801924).into(),
                    border: rgba(0xfe801966).into(),
                    fg: rgb(0xebdbb2).into(),
                },
                diagram_purple: ToneStyle {
                    bg: rgba(0xb1628629).into(),
                    border: rgba(0xd3869b5c).into(),
                    fg: rgb(0xebdbb2).into(),
                },
                diagram_neutral: ToneStyle {
                    bg: rgb(0x2c2a29).into(),
                    border: rgb(0x504945).into(),
                    fg: rgb(0xebdbb2).into(),
                },
            },
            ThemeMode::Light => Self {
                bg: rgb(0xfbf1c7).into(),
                surface: rgb(0xf2e5bc).into(),
                surface_2: rgb(0xebdbb2).into(),
                surface_3: rgb(0xd5c4a1).into(),
                surface_elevated: rgb(0xf9eecf).into(),
                hover: rgb(0xd5c4a1).into(),
                border: rgb(0xd5c4a1).into(),
                border_subtle: rgba(0xd5c4a18c).into(),
                border_strong: rgb(0xbdae93).into(),
                fg: rgb(0x282828).into(),
                fg_muted: rgb(0x504945).into(),
                fg_subtle: rgb(0x665c54).into(),
                accent: rgb(0x076678).into(),
                accent_fg: rgb(0xfbf1c7).into(),
                ok: rgb(0x79740e).into(),
                ok_bg: rgba(0x79740e1f).into(),
                ok_border: rgba(0x79740e61).into(),
                warn: rgb(0x7c4b00).into(),
                warn_bg: rgba(0xb5761424).into(),
                warn_border: rgba(0xb5761466).into(),
                danger: rgb(0x9d0006).into(),
                danger_bg: rgba(0x9d00061c).into(),
                danger_border: rgba(0x9d00065c).into(),
                info: rgb(0x076678).into(),
                info_bg: rgba(0x0766781f).into(),
                info_border: rgba(0x0766785c).into(),
                ai: rgb(0x8f3f71).into(),
                ai_bg: rgba(0x8f3f711f).into(),
                ai_border: rgba(0x8f3f715c).into(),
                orange: rgb(0xaf3a03).into(),
                aqua: rgb(0x427b58).into(),
                diagram_cream: ToneStyle {
                    bg: rgb(0xf2e5bc).into(),
                    border: rgb(0xbdae93).into(),
                    fg: rgb(0x282828).into(),
                },
                diagram_yellow: ToneStyle {
                    bg: rgba(0xb5761424).into(),
                    border: rgba(0xb5761466).into(),
                    fg: rgb(0x282828).into(),
                },
                diagram_green: ToneStyle {
                    bg: rgba(0x79740e1f).into(),
                    border: rgba(0x79740e61).into(),
                    fg: rgb(0x282828).into(),
                },
                diagram_aqua: ToneStyle {
                    bg: rgba(0x427b581f).into(),
                    border: rgba(0x427b5861).into(),
                    fg: rgb(0x282828).into(),
                },
                diagram_orange: ToneStyle {
                    bg: rgba(0xaf3a031c).into(),
                    border: rgba(0xaf3a035c).into(),
                    fg: rgb(0x282828).into(),
                },
                diagram_purple: ToneStyle {
                    bg: rgba(0x8f3f711f).into(),
                    border: rgba(0x8f3f715c).into(),
                    fg: rgb(0x282828).into(),
                },
                diagram_neutral: ToneStyle {
                    bg: rgb(0xebdbb2).into(),
                    border: rgb(0xbdae93).into(),
                    fg: rgb(0x282828).into(),
                },
            },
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

/// Parses the bundled Gruvbox Dark Medium theme configuration.
fn dark_theme_config() -> anyhow::Result<Rc<ThemeConfig>> {
    serde_json::from_str::<ThemeConfig>(GRUVBOX_DARK_JSON)
        .map(Rc::new)
        .context("parse gruvbox-dark-medium.json")
}

/// Parses the bundled Gruvbox Light Medium theme configuration.
fn light_theme_config() -> anyhow::Result<Rc<ThemeConfig>> {
    serde_json::from_str::<ThemeConfig>(GRUVBOX_LIGHT_JSON)
        .map(Rc::new)
        .context("parse gruvbox-light-medium.json")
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
    window: Option<&mut Window>,
    cx: &mut App,
) -> ThemeMode {
    Theme::change(prepared.mode, window, cx);
    Theme::update(cx, |theme| {
        theme.apply_config(&prepared.config);
    });
    prepared.mode
}

/// Applies the requested Gruvbox theme preference to the active GPUI theme state.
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
        let dark = dark_theme_config().expect("parse gruvbox dark config");
        assert_eq!(dark.mode, ThemeMode::Dark);
        assert_eq!(dark.font_size, Some(13.5));
        assert_eq!(dark.mono_font_family.as_deref(), Some("OpenMono"));
        assert_eq!(dark.colors.background.as_deref(), Some("#282828"));
        assert_eq!(dark.colors.foreground.as_deref(), Some("#ebdbb2"));
        let dark_hl = dark.highlight.as_ref().expect("dark highlight config");
        assert!(dark_hl.syntax.keyword.is_some());
        assert!(dark_hl.syntax.comment_doc.is_some());

        let light = light_theme_config().expect("parse gruvbox light config");
        assert_eq!(light.mode, ThemeMode::Light);
        assert_eq!(light.font_size, Some(13.5));
        assert_eq!(light.mono_font_family.as_deref(), Some("OpenMono"));
        assert_eq!(light.colors.background.as_deref(), Some("#fbf1c7"));
        assert_eq!(light.colors.foreground.as_deref(), Some("#282828"));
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
