use gpui::{App, KeyBinding, Menu, MenuItem, OsAction, SystemMenuType, actions};
use gpui_component::input::{Copy, Cut, Paste, Redo, SelectAll, Undo};

actions!(
    krakozhia,
    [
        ToggleRail,
        OpenCommandSearch,
        OpenSettings,
        CycleTheme,
        NavigateBack,
        NavigateForward,
        NavigateHome,
        NavigateReviews,
        NavigateTutorials,
        NavigateGitHub,
        NavigateLearnings,
        NavigateResources,
        NavigateInstructions,
        NavigatePrompts,
        NavigateJobs,
        QuitApp,
        CloseOverlay,
        MoveSelectionUp,
        MoveSelectionDown,
        ConfirmSelection,
        FocusFileFilter,
        PrevTutorialStep,
        NextTutorialStep,
        ToggleBuildMode,
        TutorialModeGuided,
        TutorialModeDiff,
        TutorialModeFull,
    ]
);

/// Root shell key context attached to the desktop window container.
pub const SHELL_CONTEXT: &str = "Shell";
/// Modal overlay key context attached to the Command Search palette.
pub const SEARCH_CONTEXT: &str = "CommandSearch";
/// Key context attached to the Review Detail workbench container.
pub const REVIEW_DETAIL_CONTEXT: &str = "ReviewDetail";
/// Key context attached to the Tutorial Detail workbench container.
pub const TUTORIAL_DETAIL_CONTEXT: &str = "TutorialDetail";

/// Registers desktop keyboard shortcuts, isolating `[` and `/` and tutorial hotkeys from text inputs.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("cmd-b", ToggleRail, Some(SHELL_CONTEXT)),
        KeyBinding::new("cmd-c", Copy, Some("CodeDiff && !Input")),
        KeyBinding::new("[", ToggleRail, Some("Shell && !Input")),
        KeyBinding::new("cmd-[", NavigateBack, Some(SHELL_CONTEXT)),
        KeyBinding::new("cmd-]", NavigateForward, Some(SHELL_CONTEXT)),
        KeyBinding::new("/", FocusFileFilter, Some("ReviewDetail && !Input")),
        KeyBinding::new("p", PrevTutorialStep, Some("TutorialDetail && !Input")),
        KeyBinding::new("n", NextTutorialStep, Some("TutorialDetail && !Input")),
        KeyBinding::new("b", ToggleBuildMode, Some("TutorialDetail && !Input")),
        KeyBinding::new("1", TutorialModeGuided, Some("TutorialDetail && !Input")),
        KeyBinding::new("2", TutorialModeDiff, Some("TutorialDetail && !Input")),
        KeyBinding::new("3", TutorialModeFull, Some("TutorialDetail && !Input")),
        KeyBinding::new("cmd-k", OpenCommandSearch, Some(SHELL_CONTEXT)),
        KeyBinding::new("cmd-,", OpenSettings, Some(SHELL_CONTEXT)),
        KeyBinding::new("cmd-q", QuitApp, Some(SHELL_CONTEXT)),
        KeyBinding::new("escape", CloseOverlay, Some(SEARCH_CONTEXT)),
        KeyBinding::new("escape", CloseOverlay, Some("CommandSearch > Input")),
        KeyBinding::new("up", MoveSelectionUp, Some(SEARCH_CONTEXT)),
        KeyBinding::new("up", MoveSelectionUp, Some("CommandSearch > Input")),
        KeyBinding::new("down", MoveSelectionDown, Some(SEARCH_CONTEXT)),
        KeyBinding::new("down", MoveSelectionDown, Some("CommandSearch > Input")),
        KeyBinding::new("enter", ConfirmSelection, Some(SEARCH_CONTEXT)),
        KeyBinding::new("enter", ConfirmSelection, Some("CommandSearch > Input")),
    ]);
}

/// Installs native macOS application menus (`Krakozhia`, `Edit`, `View`, `Navigate`).
pub fn install_menus(cx: &mut App) {
    cx.set_menus([
        Menu::new("Krakozhia").items([
            MenuItem::action("Settings...", OpenSettings),
            MenuItem::separator(),
            MenuItem::os_submenu("Services", SystemMenuType::Services),
            MenuItem::separator(),
            MenuItem::action("Quit Krakozhia", QuitApp),
        ]),
        Menu::new("Edit").items([
            MenuItem::os_action("Undo", Undo, OsAction::Undo),
            MenuItem::os_action("Redo", Redo, OsAction::Redo),
            MenuItem::separator(),
            MenuItem::os_action("Cut", Cut, OsAction::Cut),
            MenuItem::os_action("Copy", Copy, OsAction::Copy),
            MenuItem::os_action("Paste", Paste, OsAction::Paste),
            MenuItem::separator(),
            MenuItem::os_action("Select All", SelectAll, OsAction::SelectAll),
        ]),
        Menu::new("View").items([
            MenuItem::action("Toggle Sidebar", ToggleRail),
            MenuItem::action("Cycle Theme", CycleTheme),
            MenuItem::separator(),
            MenuItem::action("Command Search...", OpenCommandSearch),
        ]),
        Menu::new("Navigate").items([
            MenuItem::action("Back", NavigateBack),
            MenuItem::action("Forward", NavigateForward),
            MenuItem::separator(),
            MenuItem::action("Dashboard", NavigateHome),
            MenuItem::action("Reviews", NavigateReviews),
            MenuItem::action("Tutorials", NavigateTutorials),
            MenuItem::action("GitHub", NavigateGitHub),
            MenuItem::action("Learnings", NavigateLearnings),
            MenuItem::action("Curated Resources", NavigateResources),
            MenuItem::action("Instructions", NavigateInstructions),
            MenuItem::action("Prompts", NavigatePrompts),
            MenuItem::action("Jobs", NavigateJobs),
        ]),
    ]);
}
