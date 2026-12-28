//! Right pane: selected message reader, bulk action panel, remote-content
//! consent bar, HTML/text body rendering, and attachment list.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use gpui_kit::assets::IconName;
use gpui_kit::base::{ScrollbarHandle, SelectableText};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::skeleton::Skeleton;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{
    ActiveTheme as _, Icon, Selectable as _, Sizable as _, StyledExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, Context, ElementId, Entity, FocusHandle, InteractiveElement as _, IntoElement, KeyBinding,
    ParentElement as _, Render, ScrollHandle, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, TestSupportExt as _, Window, div, point, px, relative,
};
use posto_core::actions;
use posto_core::classify::{ACTION_AT, SENDER_MODEL, Tray};
use posto_core::config::Config;
use posto_core::html;
use posto_core::shortcuts::Action;
use posto_core::store::{Address, Attachment, Classified, EmailBody, EmailSummary, MsgRef};

use crate::app::{AppState, tray_label};
use crate::format;
use crate::keymap;
use crate::theme::{mix_hsla, reader_sheet_surface};
use crate::views::{
    CONTROL, RADIUS_MD, READER_MAX_WIDTH, account_color, avatar_colors, categorical_color,
    mail_view, soft_chip_colors, text, tray_color,
};

gpui_kit::actions!(posto_reader, [ReaderPageDown, ReaderPageUp]);

/// Fixed key bindings for paging the focused reader body.
pub fn bindings() -> Vec<KeyBinding> {
    let page_predicate = Some("ReaderBody && !Input && !Modal");
    let space_predicate = Some("ReaderBody && !Input && !Modal && !MailButton");

    vec![
        KeyBinding::new("space", ReaderPageDown, space_predicate),
        KeyBinding::new("pagedown", ReaderPageDown, page_predicate),
        KeyBinding::new("shift-space", ReaderPageUp, space_predicate),
        KeyBinding::new("pageup", ReaderPageUp, page_predicate),
    ]
}

/// Formats a compact classification badge and its tooltip detail from `c`.
pub fn classification_badge(cfg: &Config, c: &Classified) -> (String, String) {
    let tray_display = |k: &str| {
        Tray::parse_in(&cfg.classify, k)
            .ok()
            .map(|t| tray_label(cfg, &t))
            .unwrap_or_else(|| k.to_string())
    };
    let label = tray_display(c.effective_tray());

    if c.corrected_tray.is_some() {
        return (
            format!("{label} · manual"),
            format!("Manually filed as {label}"),
        );
    }

    if c.model == SENDER_MODEL {
        return (
            format!("{label} · sender rule"),
            format!("Filed by remembered sender rule ({label})"),
        );
    }

    let pct = |prob: f64| (prob * 100.0).round() as u32;
    let mut ranked: Vec<(&String, f64)> = c.probs.iter().map(|(k, &p)| (k, p)).collect();
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(b.0)));

    let mut detail_parts = Vec::new();
    if !ranked.is_empty() {
        let probs_text = ranked
            .iter()
            .map(|(k, p)| format!("{} {}%", tray_display(k), pct(*p)))
            .collect::<Vec<_>>()
            .join(", ");
        detail_parts.push(probs_text);
    }
    detail_parts.push(format!("urgency {}/5", c.urgency));
    if c.action >= ACTION_AT {
        detail_parts.push(format!("action {}%", pct(c.action)));
    }
    let detail = detail_parts.join(" · ");

    let short = if c.unsure {
        match ranked.as_slice() {
            [(k1, p1), (k2, p2), ..] => format!(
                "Unsure · {} {}% / {} {}%",
                tray_display(k1),
                pct(*p1),
                tray_display(k2),
                pct(*p2),
            ),
            [(k1, p1)] => format!("Unsure · {} {}%", tray_display(k1), pct(*p1)),
            [] => format!("Unsure · {label}"),
        }
    } else {
        match c.probs.get(c.effective_tray()) {
            Some(&p) => format!("{label} · {}%", pct(p)),
            None => label,
        }
    };

    (short, detail)
}

/// Authoritative image resolver installed on every mail [`TextView`].
///
/// `http` and `https` URIs load through the application's HTTP image client;
/// raster `data:` URLs decode in memory; SVG data URLs and every other scheme
/// (`file:`, `cid:`, empty, etc.) fail immediately without reading local files
/// or making network requests.
pub use ::mail_view::raster_image_source as mail_image_source;

/// Action decided for a link click inside the message reader.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkAction {
    /// Open the URL with the platform handler.
    Open(String),
    /// Show this status toast without opening any URL.
    Toast(String),
}

/// Decides whether `url` may be opened by the platform or must be reported in
/// a toast.
///
/// Only `http`, `https`, and `mailto` schemes are permitted. In UI test mode,
/// allowed URLs report `Would open <url>` without launching a browser.
pub fn link_action(url: &str, ui_test: bool) -> LinkAction {
    let trimmed = url.trim();

    if trimmed.is_empty() {
        return LinkAction::Toast("Blocked link".into());
    }

    let Some(colon) = trimmed.find(':') else {
        return LinkAction::Toast("Blocked link".into());
    };

    if colon == 0 || trimmed[..colon].contains('/') {
        return LinkAction::Toast("Blocked link".into());
    }

    let scheme = trimmed[..colon].to_ascii_lowercase();

    match scheme.as_str() {
        "http" | "https" | "mailto" => {
            if ui_test {
                LinkAction::Toast(format!("Would open {trimmed}"))
            } else {
                LinkAction::Open(trimmed.to_string())
            }
        }
        _ => LinkAction::Toast(format!("Blocked link: {scheme}:")),
    }
}

/// Resolved body presentation rendered by [`ReaderView`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BodyView {
    /// Body fetch error message.
    Error(String),
    /// Presentation-stripped HTML rendered in the serif reader column.
    ReaderHtml(String),
    /// Plain text rendered in monospace preformatted style.
    Text(String),
    /// Placeholder while the body is still being fetched.
    Loading,
    /// Sanitised mail HTML rendered in normal mode.
    MailHtml(String),
}

/// Resolves the body presentation and whether remote content was dropped,
/// running at most a single HTML sanitisation pass.
pub fn resolve_body(
    body: Option<&EmailBody>,
    body_error: Option<&str>,
    reader_mode: bool,
    allow_remote: bool,
) -> (BodyView, bool) {
    if let Some(error) = body_error {
        return (BodyView::Error(error.to_string()), false);
    }

    let html_src = body.and_then(|b| b.html.as_deref());

    if reader_mode && let Some(h) = html_src {
        let rendered = html::render_reader(h, allow_remote);

        return (BodyView::ReaderHtml(rendered.markdown), rendered.had_remote);
    }

    if reader_mode || html_src.is_none() {
        let plain = body.and_then(|b| {
            b.text
                .as_deref()
                .filter(|t| !t.trim().is_empty())
                .map(String::from)
                .or_else(|| b.html.as_deref().map(html::to_text))
        });

        return match plain {
            Some(t) => (BodyView::Text(t), false),
            None => (BodyView::Loading, false),
        };
    }

    match html_src {
        Some(h) => {
            let rendered = html::render_mail(h, allow_remote);

            (BodyView::MailHtml(rendered.markdown), rendered.had_remote)
        }
        None => (BodyView::Loading, false),
    }
}

/// Chooses the body branch and transformed HTML/text for the message reader.
pub fn body_view(
    body: Option<&EmailBody>,
    body_error: Option<&str>,
    reader_mode: bool,
    allow_remote: bool,
) -> BodyView {
    resolve_body(body, body_error, reader_mode, allow_remote).0
}

/// Formats a list of email addresses into a comma-separated recipient line.
fn people(list: &[Address]) -> String {
    list.iter().map(format::who).collect::<Vec<_>>().join(", ")
}

/// Picks `Georgia` when installed, otherwise falls back to the system serif.
fn serif_font_family(cx: &App) -> SharedString {
    if cx
        .text_system()
        .all_font_names()
        .iter()
        .any(|name| name == "Georgia")
    {
        SharedString::from("Georgia")
    } else {
        SharedString::from("serif")
    }
}

/// Maximum number of rendered body entries kept in [`RenderCache`].
pub const RENDER_CACHE_CAPACITY: usize = 64;

/// Cache key for [`RenderCache`], scoped by account+message id, per-message
/// content revision, reader mode, and remote-content policy.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RenderCacheKey {
    /// Account-scoped message identifier.
    pub msg_ref: MsgRef,
    /// Per-message body content revision (incremented only when body content changes).
    pub content_rev: u64,
    /// Whether serif reader mode is active.
    pub reader_mode: bool,
    /// Whether remote resources are allowed.
    pub allow_remote: bool,
}

/// Bounded LRU cache of [`resolve_body`] outputs (`(BodyView, had_remote)`).
pub struct RenderCache {
    /// Maximum number of entries retained.
    capacity: usize,
    /// Recency queue: front is LRU, back is MRU.
    order: VecDeque<RenderCacheKey>,
    /// Cached rendered views keyed by [`RenderCacheKey`].
    entries: HashMap<RenderCacheKey, (BodyView, bool)>,
}

impl Default for RenderCache {
    fn default() -> Self {
        Self::new(RENDER_CACHE_CAPACITY)
    }
}

impl RenderCache {
    /// Creates an empty cache holding at most `capacity` entries.
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            order: VecDeque::with_capacity(capacity),
            entries: HashMap::with_capacity(capacity),
        }
    }

    /// Number of entries currently stored.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// True when no entries are stored.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// True when `key` is currently cached (without altering recency).
    pub fn contains(&self, key: &RenderCacheKey) -> bool {
        self.entries.contains_key(key)
    }

    /// True when any variant for `msg_ref` at `content_rev` is currently cached.
    pub fn has_msg_at_rev(&self, msg_ref: &MsgRef, content_rev: u64) -> bool {
        self.entries
            .keys()
            .any(|k| k.msg_ref == *msg_ref && k.content_rev == content_rev)
    }

    /// Looks up `key`, promoting it to MRU on hit.
    pub fn get(&mut self, key: &RenderCacheKey) -> Option<(BodyView, bool)> {
        let value = self.entries.get(key)?.clone();

        if let Some(pos) = self.order.iter().position(|k| k == key) {
            self.order.remove(pos);
        }
        self.order.push_back(key.clone());

        Some(value)
    }

    /// Inserts or updates `key` with `value`, promoting it to MRU and evicting
    /// the LRU entry when capacity would be exceeded.
    pub fn insert(&mut self, key: RenderCacheKey, value: (BodyView, bool)) {
        if self.capacity == 0 {
            return;
        }

        if self.entries.contains_key(&key) {
            if let Some(pos) = self.order.iter().position(|k| k == &key) {
                self.order.remove(pos);
            }
            self.order.push_back(key.clone());
            self.entries.insert(key, value);

            return;
        }

        while self.entries.len() >= self.capacity {
            let Some(evicted) = self.order.pop_front() else {
                break;
            };
            self.entries.remove(&evicted);
        }

        self.order.push_back(key.clone());
        self.entries.insert(key, value);
    }
}

/// View-local cache key for [`ReaderView`] so unchanged frames skip cache lookups.
#[derive(Clone, PartialEq, Eq)]
struct ReaderCacheKey {
    /// Focused message reference for the loaded body.
    msg_ref: Option<MsgRef>,
    /// Per-message content revision from `AppState::content_rev`.
    content_rev: u64,
    /// Current body fetch error, if any.
    body_error: Option<String>,
    /// Whether reader mode is active.
    reader_mode: bool,
    /// Whether remote resources are allowed.
    allow_remote: bool,
}

/// Reader pane entity caching sanitised HTML and owning the body focus handle.
pub struct ReaderView {
    /// Central application state.
    state: Entity<AppState>,
    /// Focus handle for the scrollable `reader-body` container.
    body_focus: FocusHandle,
    /// Scroll handle for the `reader-body` container and its vertical scrollbar.
    body_scroll: ScrollHandle,
    /// Last message reference rendered, used to reset scroll position on switch.
    last_scrolled_ref: Option<MsgRef>,
    /// Key for `cached_body` and `cached_had_remote`.
    cache_key: Option<ReaderCacheKey>,
    /// Cached output of [`resolve_body`].
    cached_body: BodyView,
    /// Cached `had_remote` flag from [`resolve_body`].
    cached_had_remote: bool,
    /// Lazily resolved serif font family for reader mode.
    serif_font: Option<SharedString>,
    /// Test-only counter of [`resolve_body`] recomputations.
    #[cfg(test)]
    resolve_calls: usize,
    /// Subscription observing `state`.
    _sub: Subscription,
}

impl ReaderView {
    /// Creates a new [`ReaderView`] bound to `state`.
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let sub = cx.observe(&state, |_, _, cx| cx.notify());

        Self {
            state,
            body_focus: cx.focus_handle(),
            body_scroll: ScrollHandle::new(),
            last_scrolled_ref: None,
            cache_key: None,
            cached_body: BodyView::Loading,
            cached_had_remote: false,
            serif_font: None,
            #[cfg(test)]
            resolve_calls: 0,
            _sub: sub,
        }
    }

    /// Returns the focus handle for `reader-body`.
    pub fn body_focus_handle(&self) -> &FocusHandle {
        &self.body_focus
    }

    /// Returns the scroll handle for `reader-body`.
    #[cfg(test)]
    pub fn body_scroll(&self) -> &ScrollHandle {
        &self.body_scroll
    }

    /// Pages `reader-body` vertically (`direction > 0.0` scrolls down,
    /// `< 0.0` scrolls up), clamped to `-max_scroll..=px(0.0)`.
    fn scroll_page(&self, direction: f32, cx: &mut Context<Self>) {
        let viewport = ScrollbarHandle::viewport_bounds(&self.body_scroll)
            .size
            .height;
        let content = ScrollbarHandle::content_size(&self.body_scroll).height;
        let step = if viewport > px(0.0) {
            (viewport * 0.8).max(px(1.0))
        } else {
            px(320.0)
        };
        let max_scroll = (content - viewport).max(px(0.0));
        let min_y = if max_scroll > px(0.0) {
            -max_scroll
        } else {
            px(0.0)
        };
        let offset = self.body_scroll.offset();
        let next_y = (offset.y - step * direction).max(min_y).min(px(0.0));

        self.body_scroll.set_offset(point(offset.x, next_y));
        cx.notify();
    }

    /// Returns the number of times [`resolve_body`] has been invoked by this view.
    #[cfg(test)]
    pub fn resolve_calls(&self) -> usize {
        self.resolve_calls
    }

    /// Returns the lazily cached serif font family for reader mode.
    fn serif_font(&mut self, cx: &App) -> SharedString {
        self.serif_font
            .get_or_insert_with(|| serif_font_family(cx))
            .clone()
    }

    /// Updates cached [`BodyView`] and `had_remote` from the shared LRU
    /// [`RenderCache`], falling back to a single-pass [`resolve_body`] on miss.
    fn sync_cache(
        &mut self,
        render_cache: &Arc<Mutex<RenderCache>>,
        body: Option<&(MsgRef, Arc<EmailBody>)>,
        content_rev: u64,
        body_error: Option<&str>,
        reader_mode: bool,
        allow_remote: bool,
    ) {
        let key = ReaderCacheKey {
            msg_ref: body.map(|(r, _)| r.clone()),
            content_rev,
            body_error: body_error.map(String::from),
            reader_mode,
            allow_remote,
        };

        if self.cache_key.as_ref() == Some(&key) {
            return;
        }

        if let Some(err) = body_error {
            self.cached_body = BodyView::Error(err.to_string());
            self.cached_had_remote = false;
            self.cache_key = Some(key);

            return;
        }

        let Some((msg_ref, body_data)) = body else {
            self.cached_body = BodyView::Loading;
            self.cached_had_remote = false;
            self.cache_key = Some(key);

            return;
        };

        let cache_key = RenderCacheKey {
            msg_ref: msg_ref.clone(),
            content_rev,
            reader_mode,
            allow_remote,
        };

        if let Ok(mut cache) = render_cache.lock()
            && let Some((view, had_remote)) = cache.get(&cache_key)
        {
            self.cached_body = view;
            self.cached_had_remote = had_remote;
            self.cache_key = Some(key);

            return;
        }

        let (view, had_remote) =
            resolve_body(Some(body_data.as_ref()), None, reader_mode, allow_remote);

        if let Ok(mut cache) = render_cache.lock() {
            cache.insert(cache_key, (view.clone(), had_remote));
        }

        self.cached_body = view;
        self.cached_had_remote = had_remote;
        self.cache_key = Some(key);
        #[cfg(test)]
        {
            self.resolve_calls += 1;
        }
    }

    /// Renders the bulk action panel shown when more than one row is selected.
    fn render_bulk(&self, picked: usize, cx: &App) -> impl IntoElement {
        let state = self.state.clone();
        let dispatch_btn = |id: &'static str, label: &'static str, action: Action| {
            let state = state.clone();

            text::labelled(
                Button::new(id)
                    .small()
                    .h(px(CONTROL))
                    .label(label)
                    .on_click(move |_, _, cx| {
                        state.update(cx, |s, cx| s.dispatch(action, false, cx));
                    }),
                label,
            )
            .into_any_element()
        };
        let mark_btn = |id: &'static str, label: &'static str, action: actions::Action| {
            let state = state.clone();

            text::labelled(
                Button::new(id)
                    .small()
                    .h(px(CONTROL))
                    .label(label)
                    .on_click(move |_, _, cx| {
                        state.update(cx, |s, cx| s.mark_selected(action.clone(), cx));
                    }),
                label,
            )
            .into_any_element()
        };
        let label_btn = {
            let state = state.clone();

            text::labelled(
                Button::new("bulk-label")
                    .small()
                    .h(px(CONTROL))
                    .icon(Icon::new(IconName::Tag).size_4())
                    .label("Labels…")
                    .on_click(move |_, _, cx| {
                        state.update(cx, |s, cx| s.dispatch(Action::Label, false, cx));
                    }),
                "Labels…",
            )
            .into_any_element()
        };
        let buttons = vec![
            dispatch_btn("bulk-archive", "Archive", Action::Archive),
            dispatch_btn("bulk-delete", "Delete", Action::Delete),
            dispatch_btn("bulk-junk", "Junk", Action::Junk),
            dispatch_btn("bulk-move", "Move…", Action::Move),
            label_btn,
            dispatch_btn("bulk-classify", "Classify as…", Action::Classify),
            mark_btn("bulk-read", "Mark read", actions::Action::MarkRead),
            mark_btn("bulk-unread", "Mark unread", actions::Action::MarkUnread),
            mark_btn("bulk-flag", "Flag", actions::Action::Flag),
            mark_btn("bulk-unflag", "Unflag", actions::Action::Unflag),
        ];

        v_flex()
            .id("reader")
            .test_support()
            .flex_1()
            .min_h_0()
            .w_full()
            .items_center()
            .justify_center()
            .bg(reader_sheet_surface(cx.theme()))
            .child(
                v_flex()
                    .id("bulk-panel")
                    .test_support()
                    .items_center()
                    .gap(px(12.0))
                    .max_w(px(460.0))
                    .px(px(20.0))
                    .child(
                        div()
                            .text_size(px(16.0))
                            .font_semibold()
                            .text_color(cx.theme().foreground)
                            .child(text::text(format!("{picked} messages selected"))),
                    )
                    .child(
                        h_flex()
                            .flex_wrap()
                            .justify_center()
                            .gap(px(8.0))
                            .children(buttons),
                    )
                    .child(text::labelled(
                        Button::new("bulk-clear")
                            .ghost()
                            .small()
                            .h(px(CONTROL))
                            .label("Clear selection")
                            .on_click(move |_, _, cx| {
                                state.update(cx, |s, cx| s.dispatch(Action::Escape, false, cx));
                            }),
                        "Clear selection",
                    )),
            )
    }

    /// Renders the message header: subject, avatar, sender, recipients, chips,
    /// classifier badge, date, and reader action links.
    #[allow(clippy::too_many_arguments)]
    fn render_head(
        &self,
        email: &EmailSummary,
        account_chip: Option<(String, gpui_kit::Hsla)>,
        chips: Vec<String>,
        badge: Option<(String, String, String)>,
        can_unsubscribe: bool,
        reader_mode: bool,
        cx: &App,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let sheet = reader_sheet_surface(theme);
        let metadata = crate::theme::ensure_contrast(theme.muted_foreground, sheet, 6.0);
        let sender = email.from.first();
        let name = sender.map_or_else(|| "(unknown)".to_string(), |a| format::who(a).to_string());
        let address = sender.map(|a| a.email.clone()).unwrap_or_default();
        let avatar_seed = if address.is_empty() {
            name.as_str()
        } else {
            address.as_str()
        };
        let avatar = avatar_colors(avatar_seed, sheet, theme);
        let initials = format::initials(&name);
        let show_address = !address.is_empty() && address != name;
        let to_line = (!email.to.is_empty()).then(|| format!("To: {}", people(&email.to)));
        let cc_line = (!email.cc.is_empty()).then(|| format!("Cc: {}", people(&email.cc)));
        let long_date = format::long_date(&email.received_at);
        let state_unsub = self.state.clone();
        let state_reader = self.state.clone();
        let state_label = self.state.clone();
        let state_classify = self.state.clone();

        v_flex()
            .id("reader-head")
            .test_support()
            .flex_none()
            .py(px(12.0))
            .px(px(20.0))
            .child(
                div()
                    .id("reader-subject")
                    .test_support()
                    .mb(px(8.0))
                    .text_size(px(16.0))
                    .font_semibold()
                    .text_color(theme.foreground)
                    .child(text::text(email.subject.clone())),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .items_start()
                    .gap_x(px(12.0))
                    .gap_y(px(4.0))
                    .child(
                        div()
                            .flex_none()
                            .id("reader-avatar")
                            .test_support()
                            .mt(px(1.0))
                            .size(px(32.0))
                            .text_size(px(12.0))
                            .rounded_full()
                            .bg(avatar.bg)
                            .border_1()
                            .border_color(mix_hsla(avatar.border, 0.45, sheet))
                            .text_color(avatar.fg)
                            .font_semibold()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(text::text(initials)),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w(px(140.0))
                            .gap(px(1.0))
                            .text_size(px(12.0))
                            .text_color(metadata)
                            .child(
                                div()
                                    .id("reader-sender")
                                    .test_support()
                                    .text_size(px(14.0))
                                    .text_color(theme.foreground)
                                    .font_semibold()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .aria_label(name.clone())
                                    .tooltip({
                                        let sender = name.clone();
                                        move |window, cx| {
                                            Tooltip::new(sender.clone()).build(window, cx)
                                        }
                                    })
                                    .child(text::text(name)),
                            )
                            .when(show_address, |this| {
                                this.child(
                                    div()
                                        .id("reader-sender-address")
                                        .test_support()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .aria_label(address.clone())
                                        .tooltip({
                                            let tip = address.clone();
                                            move |window, cx| {
                                                Tooltip::new(tip.clone()).build(window, cx)
                                            }
                                        })
                                        .child(text::text(address)),
                                )
                            })
                            .when_some(to_line, |this, line| this.child(text::text(line)))
                            .when_some(cc_line, |this, line| this.child(text::text(line)))
                            .when(
                                account_chip.is_some() || !chips.is_empty() || badge.is_some(),
                                |this| {
                                    this.child(
                                        h_flex()
                                            .flex_wrap()
                                            .gap(px(4.0))
                                            .mt(px(4.0))
                                            .when_some(account_chip, |this, (acc_name, accent)| {
                                                let chip_colors = soft_chip_colors(accent, sheet);

                                                this.child(
                                                    h_flex()
                                                        .items_center()
                                                        .gap(px(4.0))
                                                        .text_size(px(12.0))
                                                        .font_medium()
                                                        .px(px(6.0))
                                                        .py(px(1.0))
                                                        .rounded(px(5.0))
                                                        .bg(chip_colors.bg)
                                                        .text_color(chip_colors.fg)
                                                        .child(
                                                            div()
                                                                .flex_none()
                                                                .size(px(5.0))
                                                                .rounded_full()
                                                                .bg(accent),
                                                        )
                                                        .child(text::text(acc_name)),
                                                )
                                            })
                                            .children(chips.into_iter().map(|chip| {
                                                let chip_colors = soft_chip_colors(
                                                    categorical_color(&chip, theme),
                                                    sheet,
                                                );

                                                div()
                                                    .text_size(px(12.0))
                                                    .px(px(6.0))
                                                    .py(px(1.0))
                                                    .rounded(px(5.0))
                                                    .bg(chip_colors.bg)
                                                    .text_color(chip_colors.fg)
                                                    .child(text::text(chip))
                                            }))
                                            .when_some(
                                                badge,
                                                |this, (short_label, detail, tray_key)| {
                                                    let chip_colors = soft_chip_colors(
                                                        tray_color(&tray_key, theme),
                                                        sheet,
                                                    );

                                                    this.child(
                                                        div()
                                                            .id("reader-classification")
                                                            .test_support()
                                                            .text_size(px(12.0))
                                                            .font_medium()
                                                            .px(px(6.0))
                                                            .py(px(1.0))
                                                            .rounded(px(5.0))
                                                            .bg(chip_colors.bg)
                                                            .text_color(chip_colors.fg)
                                                            .tooltip(move |window, cx| {
                                                                Tooltip::new(detail.clone())
                                                                    .build(window, cx)
                                                            })
                                                            .child(text::text(short_label)),
                                                    )
                                                },
                                            ),
                                    )
                                },
                            ),
                    )
                    .child(
                        v_flex()
                            .flex_none()
                            .max_w_full()
                            .ml_auto()
                            .items_end()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_features(text::tabular_nums())
                                    .text_color(metadata)
                                    .child(text::text(long_date)),
                            )
                            .child(
                                h_flex()
                                    .flex_wrap()
                                    .justify_end()
                                    .gap(px(6.0))
                                    .when(can_unsubscribe, |this| {
                                        this.child(text::labelled(
                                            Button::new("reader-unsubscribe")
                                                .ghost()
                                                .small()
                                                .h(px(CONTROL))
                                                .icon(Icon::new(IconName::BellOff).size(px(14.0)))
                                                .label("Unsubscribe")
                                                .tooltip("Unsubscribe from this mailing list")
                                                .text_color(cx.theme().link)
                                                .on_click(move |_, _, cx| {
                                                    state_unsub.update(cx, |s, cx| {
                                                        s.unsubscribe_focused(cx).detach();
                                                    });
                                                }),
                                            "Unsubscribe",
                                        ))
                                    })
                                    .child(text::labelled(
                                        Button::new("reader-mode")
                                            .ghost()
                                            .small()
                                            .h(px(CONTROL))
                                            .selected(reader_mode)
                                            .icon(Icon::new(IconName::BookOpen).size(px(14.0)))
                                            .label("Reader mode")
                                            .tooltip("Reader mode")
                                            .when(reader_mode, |btn| {
                                                btn.text_color(cx.theme().link)
                                            })
                                            .on_click(move |_, _, cx| {
                                                state_reader.update(cx, |s, cx| {
                                                    s.reader_mode = !s.reader_mode;
                                                    cx.notify();
                                                });
                                            }),
                                        "Reader mode",
                                    ))
                                    .child(text::labelled(
                                        Button::new("reader-labels")
                                            .ghost()
                                            .small()
                                            .h(px(CONTROL))
                                            .icon(Icon::new(IconName::Tag).size(px(14.0)))
                                            .label("Labels…")
                                            .tooltip("Add or remove labels")
                                            .on_click(move |_, _, cx| {
                                                state_label.update(cx, |s, cx| {
                                                    s.dispatch(Action::Label, false, cx);
                                                });
                                            }),
                                        "Labels…",
                                    ))
                                    .child(text::labelled(
                                        Button::new("reader-classify")
                                            .ghost()
                                            .small()
                                            .h(px(CONTROL))
                                            .icon(Icon::new(IconName::ListTree).size(px(14.0)))
                                            .label("Classify as…")
                                            .tooltip("File this message under a classifier tray")
                                            .on_click(move |_, _, cx| {
                                                state_classify.update(cx, |s, cx| {
                                                    s.dispatch(Action::Classify, false, cx);
                                                });
                                            }),
                                        "Classify as…",
                                    )),
                            ),
                    ),
            )
    }

    /// Renders the remote-content consent strip above the body.
    fn render_remote_bar(&self, domain: String, cx: &App) -> impl IntoElement {
        let theme = cx.theme();
        let state_load = self.state.clone();
        let state_trust = self.state.clone();
        let trust_label = format!("Always from {domain}");

        h_flex()
            .id("remote-bar")
            .test_support()
            .flex_none()
            .items_center()
            .flex_wrap()
            .gap(px(8.0))
            .mx(px(20.0))
            .mb(px(12.0))
            .px(px(12.0))
            .py(px(6.0))
            .rounded(px(RADIUS_MD))
            .bg(mix_hsla(
                theme.foreground,
                0.05,
                reader_sheet_surface(theme),
            ))
            .child(
                Icon::new(IconName::ShieldOff)
                    .size(px(14.0))
                    .text_color(theme.muted_foreground),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(144.0))
                    .text_size(px(12.0))
                    .text_color(theme.muted_foreground)
                    .child(text::text("Remote images blocked")),
            )
            .child(text::labelled(
                Button::new("load-remote-content")
                    .ghost()
                    .small()
                    .h(px(CONTROL))
                    .label("Load once")
                    .text_color(theme.link)
                    .on_click(move |_, _, cx| {
                        state_load.update(cx, |s, cx| {
                            s.allow_remote = true;
                            cx.notify();
                        });
                    }),
                "Load once",
            ))
            .when(!domain.is_empty(), |this| {
                let domain_for_click = domain.clone();
                let label_for_text = trust_label.clone();

                this.child(text::labelled(
                    Button::new("trust-sender-domain")
                        .ghost()
                        .small()
                        .h(px(CONTROL))
                        .label(trust_label)
                        .text_color(theme.link)
                        .on_click(move |_, _, cx| {
                            state_trust.update(cx, |s, cx| s.trust_domain(&domain_for_click, cx));
                        }),
                    label_for_text,
                ))
            })
    }

    /// Renders the message body from `self.cached_body`.
    fn render_body(&mut self, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let serif =
            matches!(self.cached_body, BodyView::ReaderHtml(_)).then(|| self.serif_font(cx));

        match &self.cached_body {
            BodyView::Error(err) => v_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .items_center()
                .justify_center()
                .p(px(24.0))
                .text_color(cx.theme().muted_foreground)
                .child(text::text(err.clone()))
                .into_any_element(),
            BodyView::ReaderHtml(doc) => {
                let serif = serif.expect("serif font resolved for ReaderHtml");

                div()
                    .w_full()
                    .flex()
                    .justify_center()
                    .child(
                        div()
                            .id("reader-column")
                            .test_support()
                            .w_full()
                            .max_w(px(READER_MAX_WIDTH))
                            .px(px(20.0))
                            .py(px(24.0))
                            .font_family(serif)
                            .text_size(px(17.0))
                            .line_height(relative(1.6))
                            .child(mail_view::build_mail_text_view(
                                "reader-html",
                                doc.clone().into(),
                                self.state.clone(),
                                true,
                                cx,
                            )),
                    )
                    .into_any_element()
            }
            BodyView::Text(plain) => div()
                .id("reader-text")
                .test_support()
                .w_full()
                .p(px(24.0))
                .font_family(cx.theme().mono_font_family.clone())
                .text_size(px(14.0))
                .line_height(relative(1.5))
                .child(text::labelled(
                    SelectableText::new("reader-text-content", plain.clone()),
                    plain.clone(),
                ))
                .into_any_element(),
            BodyView::Loading => div()
                .w_full()
                .flex()
                .justify_center()
                .child(
                    v_flex()
                        .id("reader-loading")
                        .test_support()
                        .w_full()
                        .max_w(px(READER_MAX_WIDTH))
                        .px(px(20.0))
                        .py(px(24.0))
                        .gap(px(12.0))
                        .child(Skeleton::new().w(px(260.0)).h(px(18.0)).rounded(px(4.0)))
                        .child(Skeleton::new().w_full().h(px(14.0)).rounded(px(4.0)))
                        .child(
                            Skeleton::new()
                                .secondary()
                                .w(relative(0.88))
                                .h(px(14.0))
                                .rounded(px(4.0)),
                        )
                        .child(
                            Skeleton::new()
                                .secondary()
                                .w(relative(0.64))
                                .h(px(14.0))
                                .rounded(px(4.0)),
                        ),
                )
                .into_any_element(),
            BodyView::MailHtml(doc) => div()
                .w_full()
                .flex()
                .justify_center()
                .child(
                    div()
                        .id("mail-html")
                        .test_support()
                        .w_full()
                        .max_w(px(READER_MAX_WIDTH))
                        .px(px(20.0))
                        .py(px(24.0))
                        .text_size(px(14.0))
                        .line_height(relative(1.55))
                        .text_color(cx.theme().foreground)
                        .child(mail_view::build_mail_text_view(
                            "mail-html-content",
                            doc.clone().into(),
                            self.state.clone(),
                            false,
                            cx,
                        )),
                )
                .into_any_element(),
        }
    }

    /// Keep paging and wheel scrolling on the same region in both layouts.
    fn scroll_body(&self, content: impl IntoElement, cx: &mut Context<Self>) -> impl IntoElement {
        let scroll_box = v_flex()
            .id("reader-body")
            .test_support()
            .track_focus(&self.body_focus)
            .key_context("ReaderBody")
            .track_scroll(&self.body_scroll)
            .size_full()
            .overflow_y_scroll()
            .on_action(cx.listener(|this, _: &ReaderPageDown, _, cx| {
                this.scroll_page(1.0, cx);
            }))
            .on_action(cx.listener(|this, _: &ReaderPageUp, _, cx| {
                this.scroll_page(-1.0, cx);
            }))
            .child(content);

        div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(scroll_box)
            .vertical_scrollbar(&self.body_scroll)
    }

    /// Renders the attachment footer bar for the current message.
    fn render_attachments(
        &self,
        account_id: String,
        email_id: String,
        attachments: Vec<Attachment>,
        cx: &App,
    ) -> impl IntoElement {
        let count = attachments.len();
        let heading = format!(
            "{count} {}",
            if count == 1 {
                "Attachment"
            } else {
                "Attachments"
            }
        );
        let state = self.state.clone();

        v_flex()
            .id("attachments")
            .test_support()
            .flex_none()
            .pt(px(8.0))
            .px(px(20.0))
            .pb(px(12.0))
            .gap(px(6.0))
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .items_center()
                    .gap(px(4.0))
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(Icon::new(IconName::Paperclip).size(px(14.0)))
                    .child(text::text(heading)),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .gap(px(8.0))
                    .children(attachments.into_iter().map(|att| {
                        let state = state.clone();
                        let account_id = account_id.clone();
                        let email_id = email_id.clone();
                        let att_for_click = att.clone();
                        let name = format::clip(&att.name, 34);
                        let size_label = format::size(att.size);
                        let blob_key = SharedString::from(att.blob_id.clone());

                        Button::new((ElementId::from("attachment"), blob_key))
                            .outline()
                            .h_auto()
                            .py(px(6.0))
                            .px(px(12.0))
                            .rounded(px(RADIUS_MD))
                            .accessibility_label("Download")
                            .tooltip("Download")
                            .on_click(move |_, _, cx| {
                                state.update(cx, |s, cx| {
                                    s.save_attachment(
                                        account_id.clone(),
                                        email_id.clone(),
                                        att_for_click.clone(),
                                        cx,
                                    );
                                });
                            })
                            .child(
                                v_flex()
                                    .items_start()
                                    .gap(px(2.0))
                                    .child(text::text(name))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(text::text(size_label)),
                                    ),
                            )
                    })),
            )
    }
}

impl Render for ReaderView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (
            picked,
            selected_ref,
            email,
            badge,
            render_cache,
            body,
            content_rev,
            body_error,
            allow_remote,
            reader_mode,
            chips,
        ) = {
            let s = self.state.read(cx);
            let picked = s.selection.len();

            if picked > 1 {
                (
                    picked,
                    None,
                    None,
                    None,
                    s.render_cache.clone(),
                    None,
                    0,
                    None,
                    false,
                    false,
                    Vec::new(),
                )
            } else {
                let selected_ref = s.selected_ref();
                let email = selected_ref.as_ref().and_then(|r| {
                    s.focused_email
                        .as_ref()
                        .filter(|e| e.msg_ref() == *r)
                        .or_else(|| s.emails.iter().find(|e| e.msg_ref() == *r))
                        .cloned()
                });
                let badge = selected_ref.as_ref().and_then(|r| {
                    s.focused_classification
                        .as_ref()
                        .filter(|c| c.account_id == r.account_id && c.email_id == r.id)
                        .map(|c| {
                            let (short_label, detail) = classification_badge(&s.backend.cfg, c);
                            let tray_key = if c.unsure && c.corrected_tray.is_none() {
                                "unsure".to_string()
                            } else {
                                c.effective_tray().to_string()
                            };

                            (short_label, detail, tray_key)
                        })
                });
                let chips = email
                    .as_ref()
                    .map(|e| {
                        s.mailboxes
                            .iter()
                            .filter(|m| {
                                m.account_id == e.account_id && e.mailbox_ids.contains(&m.id)
                            })
                            .map(|m| m.name.clone())
                            .collect()
                    })
                    .unwrap_or_default();
                let content_rev = s.body.as_ref().map_or(0, |(r, _)| s.content_rev(r));

                (
                    picked,
                    selected_ref,
                    email,
                    badge,
                    s.render_cache.clone(),
                    s.body.clone(),
                    content_rev,
                    s.body_error.clone(),
                    s.allow_remote,
                    s.reader_mode,
                    chips,
                )
            }
        };

        if selected_ref != self.last_scrolled_ref {
            self.last_scrolled_ref = selected_ref.clone();
            self.body_scroll.set_offset(point(px(0.0), px(0.0)));
        }

        if picked > 1 {
            return self.render_bulk(picked, cx).into_any_element();
        }

        let Some(email) = selected_ref.and(email) else {
            let hints = {
                let s = self.state.read(cx);
                let chord = |action| s.keymap.chord_for(action).map(|c| keymap::chord_text(&c));
                let navigation = [Action::Next, Action::Prev]
                    .into_iter()
                    .filter_map(chord)
                    .collect::<Vec<_>>();
                let mut hints = Vec::new();
                if !navigation.is_empty() {
                    hints.push((navigation, "Navigate"));
                }
                for (action, label) in [
                    (Action::Compose, "Compose"),
                    (Action::Search, "Search"),
                    (Action::Sync, "Sync"),
                ] {
                    if let Some(key) = chord(action) {
                        hints.push((vec![key], label));
                    }
                }
                hints
            };
            let theme = cx.theme();

            return v_flex()
                .id("reader")
                .test_support()
                .flex_1()
                .min_h_0()
                .w_full()
                .items_center()
                .justify_center()
                .gap(px(12.0))
                .p(px(24.0))
                .bg(reader_sheet_surface(theme))
                .child(
                    Icon::new(IconName::Mail)
                        .size(px(28.0))
                        .text_color(theme.muted_foreground.opacity(0.65)),
                )
                .child(
                    div()
                        .text_size(px(16.0))
                        .font_semibold()
                        .text_color(theme.foreground)
                        .child(text::text("Select a message")),
                )
                .when(!hints.is_empty(), |this| {
                    this.child(
                        h_flex()
                            .flex_wrap()
                            .justify_center()
                            .gap(px(12.0))
                            .mt(px(4.0))
                            .children(hints.into_iter().map(|(keys, label)| {
                                h_flex()
                                    .items_center()
                                    .gap(px(4.0))
                                    .text_size(px(12.0))
                                    .text_color(theme.muted_foreground)
                                    .children(keys.into_iter().map(|key| text::keycap(key, cx)))
                                    .child(text::text(label))
                            })),
                    )
                })
                .into_any_element();
        };

        self.sync_cache(
            &render_cache,
            body.as_ref(),
            content_rev,
            body_error.as_deref(),
            reader_mode,
            allow_remote,
        );

        let had_remote = self.cached_had_remote;
        let can_unsubscribe = body.as_ref().is_some_and(|(_, b)| b.unsubscribe.is_some());
        let domain = email
            .from
            .first()
            .and_then(|a| {
                a.email
                    .rsplit_once('@')
                    .map(|(_, d)| d.trim().to_lowercase())
            })
            .unwrap_or_default();
        let attachments = body
            .as_ref()
            .map(|(_, b)| b.attachments.clone())
            .unwrap_or_default();

        let account_chip = {
            let s = self.state.read(cx);
            let enabled: Vec<(&str, &str)> = s
                .backend
                .cfg
                .accounts_enabled()
                .map(|a| (a.id.as_str(), a.display_name()))
                .collect();

            if enabled.len() > 1 {
                let ids: Vec<&str> = enabled.iter().map(|(id, _)| *id).collect();
                enabled
                    .iter()
                    .find(|(id, _)| *id == email.account_id)
                    .map(|(id, name)| ((*name).to_string(), account_color(id, &ids, cx.theme())))
            } else {
                None
            }
        };

        let reader = v_flex()
            .id("reader")
            .test_support()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .bg(reader_sheet_surface(cx.theme()))
            .text_color(cx.theme().foreground);
        let body = self.render_body(cx);
        let header = v_flex()
            .flex_none()
            .w_full()
            .child(self.render_head(
                &email,
                account_chip,
                chips,
                badge,
                can_unsubscribe,
                reader_mode,
                cx,
            ))
            .when(had_remote && !allow_remote && !reader_mode, |this| {
                this.child(self.render_remote_bar(domain, cx))
            })
            .child(div().flex_none().mx(px(20.0)).h(px(1.0)).bg(mix_hsla(
                cx.theme().border,
                0.55,
                reader_sheet_surface(cx.theme()),
            )));
        let footer = (!attachments.is_empty()).then(|| {
            self.render_attachments(email.account_id, email.id, attachments, cx)
                .into_any_element()
        });
        if self.state.read(cx).mail_width(window) < crate::views::MAIL_SPLIT_MIN_WIDTH {
            // A long header or consent bar can consume the whole stacked reader.
            let message = v_flex()
                .w_full()
                .flex_none()
                .child(header)
                .child(body)
                .children(footer);
            reader
                .child(self.scroll_body(message, cx))
                .into_any_element()
        } else {
            reader
                .child(header)
                .child(self.scroll_body(body, cx))
                .children(footer)
                .into_any_element()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a minimal [`EmailBody`] with optional text and HTML parts.
    fn make_body(text: Option<&str>, html: Option<&str>) -> EmailBody {
        EmailBody {
            email_id: String::new(),
            text: text.map(String::from),
            html: html.map(String::from),
            attachments: Vec::new(),
            message_id: Vec::new(),
            in_reply_to: Vec::new(),
            references: Vec::new(),
            reply_to: Vec::new(),
            unsubscribe: None,
        }
    }

    #[test]
    fn link_action_rules() {
        assert_eq!(
            link_action("https://a.example", false),
            LinkAction::Open("https://a.example".into())
        );
        assert_eq!(
            link_action("HTTP://a.example", false),
            LinkAction::Open("HTTP://a.example".into())
        );
        assert_eq!(
            link_action("mailto:x@a.example", false),
            LinkAction::Open("mailto:x@a.example".into())
        );
        assert_eq!(
            link_action("javascript:alert(1)", false),
            LinkAction::Toast("Blocked link: javascript:".into())
        );
        assert_eq!(
            link_action("file:///etc/passwd", false),
            LinkAction::Toast("Blocked link: file:".into())
        );
        assert_eq!(
            link_action("data:text/html,x", false),
            LinkAction::Toast("Blocked link: data:".into())
        );
        assert_eq!(
            link_action("cid:abc", false),
            LinkAction::Toast("Blocked link: cid:".into())
        );
        assert_eq!(
            link_action("", false),
            LinkAction::Toast("Blocked link".into())
        );
        assert_eq!(
            link_action("example.com/x", false),
            LinkAction::Toast("Blocked link".into())
        );
        assert_eq!(
            link_action("https://a.example", true),
            LinkAction::Toast("Would open https://a.example".into())
        );
    }

    #[test]
    fn body_view_picks_the_transformation() {
        let src = r##"<p><a href="https://example.com/offer" style="display:inline-block;background-color:#16745e;padding:12px 20px;border-radius:8px;color:#fff">View Offer</a></p>"##;
        let reader_out = html::render_reader(src, false).markdown;
        let mail_out = html::render_mail(src, false).markdown;

        assert_ne!(
            reader_out, mail_out,
            "fixture must produce distinct render_reader and render_mail outputs"
        );

        let html_body = make_body(Some("   "), Some(src));

        assert_eq!(
            body_view(Some(&html_body), None, true, false),
            BodyView::ReaderHtml(reader_out)
        );
        assert_eq!(
            body_view(Some(&html_body), None, false, false),
            BodyView::MailHtml(mail_out)
        );

        assert_eq!(body_view(None, None, false, false), BodyView::Loading);
        assert_eq!(body_view(None, None, true, false), BodyView::Loading);

        assert_eq!(
            body_view(Some(&html_body), Some("offline"), false, false),
            BodyView::Error("offline".into())
        );

        let text_only = make_body(Some("Plain hello"), None);

        assert_eq!(
            body_view(Some(&text_only), None, false, false),
            BodyView::Text("Plain hello".into())
        );
        assert_eq!(
            body_view(Some(&text_only), None, true, false),
            BodyView::Text("Plain hello".into())
        );
    }

    #[test]
    fn resolve_body_reports_had_remote_in_one_pass() {
        let remote_html = make_body(
            None,
            Some(r#"<p style="color:red">Hello</p><img src="https://example.com/pixel.png">"#),
        );
        let local_html = make_body(None, Some(r#"<p style="color:red">Local only</p>"#));
        let text_only = make_body(Some("Plain text"), None);

        // MailHtml with remote blocked: 1 clean pass, had_remote == true, remote stripped.
        let ((view, had_remote), cleans) =
            html::count_cleans_on_thread(|| resolve_body(Some(&remote_html), None, false, false));
        assert_eq!(cleans, 1);
        assert!(had_remote);
        match view {
            BodyView::MailHtml(out) => {
                assert!(out.contains("Hello"), "{out}");
                assert!(!out.contains("pixel.png"), "{out}");
            }
            other => panic!("expected MailHtml, got {other:?}"),
        }

        // MailHtml with remote allowed: 1 clean pass, had_remote == false, remote kept.
        let ((view, had_remote), cleans) =
            html::count_cleans_on_thread(|| resolve_body(Some(&remote_html), None, false, true));
        assert_eq!(cleans, 1);
        assert!(!had_remote);
        match view {
            BodyView::MailHtml(out) => assert!(out.contains("pixel.png"), "{out}"),
            other => panic!("expected MailHtml, got {other:?}"),
        }

        // MailHtml without remote: 1 clean pass, had_remote == false.
        let ((view, had_remote), cleans) =
            html::count_cleans_on_thread(|| resolve_body(Some(&local_html), None, false, false));
        assert_eq!(cleans, 1);
        assert!(!had_remote);
        assert!(matches!(view, BodyView::MailHtml(_)));

        // ReaderHtml with remote blocked: 1 clean pass, had_remote == true, clean Markdown without raw HTML or remote URLs.
        let ((view, had_remote), cleans) =
            html::count_cleans_on_thread(|| resolve_body(Some(&remote_html), None, true, false));
        assert_eq!(cleans, 1);
        assert!(had_remote);
        match view {
            BodyView::ReaderHtml(out) => {
                assert!(out.contains("Hello"), "{out}");
                assert!(!out.contains("<p"), "{out}");
                assert!(!out.contains("style="), "{out}");
                assert!(!out.contains("pixel.png"), "{out}");
            }
            other => panic!("expected ReaderHtml, got {other:?}"),
        }

        // ReaderHtml with remote allowed and without remote: 1 clean pass, had_remote == false.
        let ((view, had_remote), cleans) =
            html::count_cleans_on_thread(|| resolve_body(Some(&remote_html), None, true, true));
        assert_eq!(cleans, 1);
        assert!(!had_remote);
        assert!(matches!(view, BodyView::ReaderHtml(_)));

        let ((view, had_remote), cleans) =
            html::count_cleans_on_thread(|| resolve_body(Some(&local_html), None, true, false));
        assert_eq!(cleans, 1);
        assert!(!had_remote);
        assert!(matches!(view, BodyView::ReaderHtml(_)));

        // Text, Loading, and Error perform 0 ammonia cleans and report had_remote == false.
        let ((view, had_remote), cleans) =
            html::count_cleans_on_thread(|| resolve_body(Some(&text_only), None, false, false));
        assert_eq!(cleans, 0);
        assert!(!had_remote);
        assert_eq!(view, BodyView::Text("Plain text".into()));

        let ((view, had_remote), cleans) =
            html::count_cleans_on_thread(|| resolve_body(None, None, false, false));
        assert_eq!(cleans, 0);
        assert!(!had_remote);
        assert_eq!(view, BodyView::Loading);

        let ((view, had_remote), cleans) = html::count_cleans_on_thread(|| {
            resolve_body(Some(&remote_html), Some("offline"), false, false)
        });
        assert_eq!(cleans, 0);
        assert!(!had_remote);
        assert_eq!(view, BodyView::Error("offline".into()));
    }

    #[test]
    fn mail_image_source_refuses_svg_and_files() {
        use gpui_kit::{ImageFormat, ImageSource, Resource, SharedUri};

        for url in ["http://example.com/a.png", "https://example.com/b.jpg"] {
            let source = mail_image_source(&SharedUri::from(url));

            assert!(
                matches!(source, ImageSource::Resource(Resource::Uri(ref u)) if u.as_ref() == url),
                "expected URI resource for {url}"
            );
        }

        let png = mail_image_source(&SharedUri::from("data:image/png;base64,iVBORw0KGgo="));

        match png {
            ImageSource::Image(img) => {
                assert_eq!(img.format, ImageFormat::Png);
                assert_eq!(img.bytes, b"\x89PNG\r\n\x1a\n");
            }
            _ => panic!("expected decoded PNG ImageSource"),
        }

        for blocked in [
            "data:image/svg+xml;base64,PHN2Zz48L3N2Zz4=",
            "data:image/svg+xml,%3Csvg%3E%3C/svg%3E",
            "DATA:IMAGE/SVG+XML;charset=utf-8,%3Csvg%3E%3C/svg%3E",
            "data:image/png;base64,H4sIAAAAAAAC/xXKwQ2AIAwAwFVMB6BEfwbYxUctJFAJNNbx1XtfmDcvT6syI2TVviOambPNXYNx9d7jNyCF0g6mJQ86I6C2jpNEi1B1XRgwhf+lF5yA8oJPAAAA",
            "data:image/png;base64,bm90LWFuLWltYWdl",
            "file:///tmp/x.png",
            "cid:a",
            "",
        ] {
            let source = mail_image_source(&SharedUri::from(blocked));

            assert!(
                matches!(source, ImageSource::Custom(_)),
                "expected blocked ImageSource for {blocked:?}"
            );
        }
    }

    #[test]
    fn classification_badge_formats_jev_unsure_manual_and_sender() {
        use std::collections::BTreeMap;

        let cfg = Config::default();
        let make = |tray: &str,
                    probs: &[(&str, f64)],
                    urgency: u8,
                    action: f64,
                    unsure: bool,
                    model: &str,
                    corrected_tray: Option<&str>| Classified {
            account_id: "default".into(),
            email_id: "e1".into(),
            tray: tray.into(),
            probs: probs
                .iter()
                .map(|(k, v)| ((*k).to_string(), *v))
                .collect::<BTreeMap<_, _>>(),
            urgency,
            personal: 0.2,
            action,
            unsure,
            model: model.into(),
            input_tokens: 100,
            classified_at: "2026-10-12T10:00:00Z".into(),
            corrected_tray: corrected_tray.map(String::from),
            applied: true,
            apply_error: None,
        };

        // 1. Confident Jev answer with action below threshold.
        let c1 = make(
            "receipts",
            &[("receipts", 0.88), ("deals", 0.12)],
            2,
            0.1,
            false,
            "jev-latest",
            None,
        );
        let (short1, detail1) = classification_badge(&cfg, &c1);
        assert_eq!(short1, "Receipts · 88%");
        assert!(detail1.contains("Receipts 88%"), "{detail1}");
        assert!(detail1.contains("urgency 2/5"), "{detail1}");
        assert!(!detail1.contains("action "), "{detail1}");

        // 2. Confident Jev where chosen tray probability differs from max probability.
        let c2 = make(
            "receipts",
            &[("receipts", 0.10), ("promotional", 0.90)],
            4,
            0.75,
            false,
            "jev-latest",
            None,
        );
        let (short2, detail2) = classification_badge(&cfg, &c2);
        assert_eq!(short2, "Receipts · 10%");
        assert!(detail2.contains("Deals 90%"), "{detail2}");
        assert!(detail2.contains("Receipts 10%"), "{detail2}");
        assert!(detail2.contains("urgency 4/5"), "{detail2}");
        assert!(detail2.contains("action 75%"), "{detail2}");

        // 3. Unsure with 2 probs.
        let c3 = make(
            "receipts",
            &[("receipts", 0.52), ("promotional", 0.41)],
            3,
            0.55,
            true,
            "jev-latest",
            None,
        );
        let (short3, detail3) = classification_badge(&cfg, &c3);
        assert_eq!(short3, "Unsure · Receipts 52% / Deals 41%");
        assert!(detail3.contains("Receipts 52%"), "{detail3}");
        assert!(detail3.contains("Deals 41%"), "{detail3}");
        assert!(detail3.contains("urgency 3/5"), "{detail3}");
        assert!(detail3.contains("action 55%"), "{detail3}");

        // 4. Unsure with equal probs: lexical tie-break on tray key ("alerts" < "receipts").
        let c4 = make(
            "receipts",
            &[("receipts", 0.45), ("alerts", 0.45)],
            2,
            0.0,
            true,
            "jev-latest",
            None,
        );
        let (short4, _) = classification_badge(&cfg, &c4);
        assert_eq!(short4, "Unsure · Alerts 45% / Receipts 45%");

        // 5. Unsure with 1 prob and with 0 probs.
        let c5_one = make(
            "receipts",
            &[("receipts", 0.40)],
            1,
            0.0,
            true,
            "jev-latest",
            None,
        );
        assert_eq!(
            classification_badge(&cfg, &c5_one).0,
            "Unsure · Receipts 40%"
        );

        let c5_zero = make("receipts", &[], 1, 0.0, true, "jev-latest", None);
        assert_eq!(classification_badge(&cfg, &c5_zero).0, "Unsure · Receipts");

        // 6. Confident with 0 probs or missing effective tray key.
        let c6_empty = make("receipts", &[], 1, 0.0, false, "jev-latest", None);
        assert_eq!(classification_badge(&cfg, &c6_empty).0, "Receipts");

        let c6_missing = make(
            "receipts",
            &[("promotional", 0.90)],
            1,
            0.0,
            false,
            "jev-latest",
            None,
        );
        assert_eq!(classification_badge(&cfg, &c6_missing).0, "Receipts");

        // 7. Manual correction overrides Jev/unsure/sender rule.
        let c7 = make(
            "receipts",
            &[("receipts", 0.88)],
            2,
            0.1,
            true,
            SENDER_MODEL,
            Some("promotional"),
        );
        assert_eq!(
            classification_badge(&cfg, &c7),
            ("Deals · manual".into(), "Manually filed as Deals".into())
        );

        // 8. Remembered sender rule.
        let c8 = make("newsletters", &[], 0, 0.0, false, SENDER_MODEL, None);
        assert_eq!(
            classification_badge(&cfg, &c8),
            (
                "Newsletters · sender rule".into(),
                "Filed by remembered sender rule (Newsletters)".into()
            )
        );
    }
}
