pub mod actions;
pub mod code_diff;
pub mod command_search;
pub mod dashboard;
pub mod github;
pub mod kit;
pub mod knowledge;
pub mod mermaid;
pub mod rail;
pub mod review;
pub mod settings_view;
pub mod shell;
pub mod status_bar;
pub mod tag_filter;
pub mod titlebar;
pub mod tutorial;

pub use actions::{
    CloseOverlay, ConfirmSelection, CycleTheme, MoveSelectionDown, MoveSelectionUp, NavigateBack,
    NavigateForward, NavigateGitHub, NavigateHome, NavigateInstructions, NavigateJobs,
    NavigateLearnings, NavigatePrompts, NavigateResources, NavigateReviews, NavigateTutorials,
    NextTutorialStep, OpenCommandSearch, OpenSettings, PrevTutorialStep, QuitApp,
    REVIEW_DETAIL_CONTEXT, SEARCH_CONTEXT, SHELL_CONTEXT, TUTORIAL_DETAIL_CONTEXT, ToggleBuildMode,
    ToggleRail, TutorialModeDiff, TutorialModeFull, TutorialModeGuided, bind_keys, install_menus,
};
pub use command_search::{CommandSearch, CommandSearchEvent, PaletteAction};
pub use settings_view::{SettingsEvent, SettingsView};
pub use shell::AppShell;

/// Shared callback opening an external URL from child components.
pub type UrlHandler = std::rc::Rc<dyn Fn(String, &mut gpui::Window, &mut gpui::App)>;

pub(crate) fn push_toast(
    window: &mut gpui::Window,
    kind: gpui_component::notification::NotificationType,
    message: impl Into<String>,
    cx: &mut gpui::App,
) {
    use gpui_component::WindowExt as _;
    use gpui_component::notification::Notification;

    window.push_notification(
        Notification::new().with_type(kind).message(message.into()),
        cx,
    );
}
