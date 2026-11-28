//! Application state entity, GPUI actions, and the root [`Shell`] view.

use std::path::PathBuf;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::{
    Action as GpuiAction, Context, Entity, FocusHandle, Global, InteractiveElement as _,
    IntoElement, KeyBinding, Render, Styled as _, TestSupportExt as _, Window, div,
};
use posto_core::shortcuts::{Action, Keymap};

use crate::bridge::Tokio;
use crate::state::Backend;

gpui_kit::actions!(
    posto,
    [
        Next,
        Prev,
        Open,
        Back,
        Archive,
        Delete,
        Reply,
        ReplyAll,
        Compose,
        ToggleRead,
        ToggleFlag,
        Move,
        Search,
        Sync,
        Junk,
        Send,
        Escape,
        ExtendNext,
        ExtendPrev,
        SelectAll,
        Classify,
        Label,
        DeleteConfirmed,
        ToggleSidebar,
        OpenSettings,
    ]
);

/// Converts a core shortcut [`Action`] into its boxed GPUI action value.
pub fn gpui_action(action: Action) -> Box<dyn GpuiAction> {
    match action {
        Action::Next => Box::new(Next),
        Action::Prev => Box::new(Prev),
        Action::Open => Box::new(Open),
        Action::Back => Box::new(Back),
        Action::Archive => Box::new(Archive),
        Action::Delete => Box::new(Delete),
        Action::Reply => Box::new(Reply),
        Action::ReplyAll => Box::new(ReplyAll),
        Action::Compose => Box::new(Compose),
        Action::ToggleRead => Box::new(ToggleRead),
        Action::ToggleFlag => Box::new(ToggleFlag),
        Action::Move => Box::new(Move),
        Action::Search => Box::new(Search),
        Action::Sync => Box::new(Sync),
        Action::Junk => Box::new(Junk),
        Action::Send => Box::new(Send),
        Action::Escape => Box::new(Escape),
        Action::ExtendNext => Box::new(ExtendNext),
        Action::ExtendPrev => Box::new(ExtendPrev),
        Action::SelectAll => Box::new(SelectAll),
        Action::Classify => Box::new(Classify),
        Action::Label => Box::new(Label),
        Action::DeleteConfirmed => Box::new(DeleteConfirmed),
        Action::ToggleSidebar => Box::new(ToggleSidebar),
    }
}

/// Snapshot of GPUI Kit's default key bindings captured immediately after
/// `gpui_kit::init`, used to re-register the base bindings when user shortcuts
/// are updated.
pub struct KitBindings(pub Vec<KeyBinding>);

impl Global for KitBindings {}

/// Central window state entity shared by the root shell and its views.
pub struct AppState {
    /// Store, cached provider connections, and configuration.
    pub backend: Backend,
    /// Handle to the Tokio runtime used for network and async core calls.
    pub tokio: Tokio,
    /// Active keyboard shortcut map.
    pub keymap: Keymap,
    /// Path to the Omarchy theme file to read and watch; `None` in tests.
    pub theme_path: Option<PathBuf>,
}

impl AppState {
    /// Creates a new [`AppState`] with the keymap loaded from `backend.cfg`.
    pub fn new(backend: Backend, tokio: Tokio, theme_path: Option<PathBuf>) -> Self {
        let keymap =
            Keymap::from_config(&backend.cfg.shortcuts).unwrap_or_else(|_| Keymap::defaults());

        Self {
            backend,
            tokio,
            keymap,
            theme_path,
        }
    }
}

/// Root window view holding the [`AppState`] entity and top-level focus handle.
pub struct Shell {
    /// Central application state.
    state: Entity<AppState>,
    /// Root keyboard focus handle for the `Shell` context.
    focus: FocusHandle,
    /// Whether the first-frame log callback has been scheduled.
    first_frame_logged: bool,
}

impl Shell {
    /// Builds the root shell view and gives it initial keyboard focus.
    pub fn new(state: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();

        window.focus(&focus, cx);

        Self {
            state,
            focus,
            first_frame_logged: false,
        }
    }

    /// Returns the central [`AppState`] entity owned by this shell.
    pub fn state(&self) -> &Entity<AppState> {
        &self.state
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.first_frame_logged {
            self.first_frame_logged = true;
            window.on_next_frame(|_, _| {
                tracing::info!("first frame");
            });
        }

        div()
            .id("app")
            .test_support()
            .track_focus(&self.focus)
            .key_context("Shell")
            .size_full()
            .bg(cx.theme().background)
    }
}
