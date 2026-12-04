//! Right pane: selected message reader, bulk action panel, remote-content
//! consent bar, HTML/text body rendering, and attachment list.

use std::sync::Arc;

use base64::Engine as _;
use base64::alphabet::STANDARD as BASE64_STANDARD;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use gpui_kit::assets::IconName;
use gpui_kit::base::SelectableText;
use gpui_kit::base::text::TextView;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{
    ActiveTheme as _, Icon, Selectable as _, Sizable as _, StyledExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, Context, ElementId, Entity, FocusHandle, Image, ImageCacheError, ImageFormat, ImageSource,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, Resource, SharedString,
    SharedUri, StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _,
    Window, div, px, relative,
};
use posto_core::actions;
use posto_core::html;
use posto_core::shortcuts::Action;
use posto_core::store::{Address, Attachment, EmailBody, EmailSummary, MsgRef};

use crate::app::AppState;
use crate::format;
use crate::views::{RADIUS_MD, READER_MAX_WIDTH, hue_color, on_hue_color, text};

/// Builds an [`ImageSource`] that fails immediately without reading files,
/// issuing network requests, or invoking the SVG decoder.
fn blocked_image_source() -> ImageSource {
    ImageSource::Custom(Arc::new(|_, _| {
        Some(Err(ImageCacheError::Asset("blocked image source".into())))
    }))
}

/// Decodes a raster `data:` URL payload (base64 or percent-encoded) into raw
/// bytes, returning `None` when the URL is malformed or names SVG/non-raster
/// data.
fn decode_raster_data_url(rest: &str) -> Option<(ImageFormat, Vec<u8>)> {
    let (meta, raw_data) = rest.split_once(',')?;
    let mut parts = meta.split(';');
    let mime = parts.next().unwrap_or("").trim().to_ascii_lowercase();
    let format = ImageFormat::from_mime_type(&mime)?;

    if format == ImageFormat::Svg {
        return None;
    }

    let is_base64 = parts.any(|part| part.trim().eq_ignore_ascii_case("base64"));
    let payload = raw_data.split('#').next().unwrap_or(raw_data);
    let bytes = if is_base64 {
        let unescaped = percent_encoding::percent_decode_str(payload)
            .decode_utf8()
            .ok()?;
        let compact: String = unescaped
            .chars()
            .filter(|c| !c.is_ascii_whitespace())
            .collect();
        let engine = GeneralPurpose::new(
            &BASE64_STANDARD,
            GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
        );

        engine.decode(compact.as_bytes()).ok()?
    } else {
        percent_encoding::percent_decode_str(payload).collect()
    };
    if !crate::bridge::is_allowed_raster_image(&bytes) {
        return None;
    }

    Some((format, bytes))
}

/// Authoritative image resolver installed on every mail [`TextView`].
///
/// `http` and `https` URIs load through the application's HTTP image client;
/// raster `data:` URLs decode in memory; SVG data URLs and every other scheme
/// (`file:`, `cid:`, empty, etc.) fail immediately without reading local files
/// or making network requests.
pub fn mail_image_source(uri: &SharedUri) -> ImageSource {
    let trimmed = uri.as_ref().trim();

    if trimmed.is_empty() {
        return blocked_image_source();
    }

    let Some(colon) = trimmed.find(':') else {
        return blocked_image_source();
    };

    if colon == 0 || trimmed[..colon].contains('/') {
        return blocked_image_source();
    }

    let scheme = trimmed[..colon].to_ascii_lowercase();

    match scheme.as_str() {
        "http" | "https" => {
            ImageSource::Resource(Resource::Uri(SharedUri::from(trimmed.to_string())))
        }
        "data" => match decode_raster_data_url(&trimmed[colon + 1..]) {
            Some((format, bytes)) => ImageSource::Image(Arc::new(Image::from_bytes(format, bytes))),
            None => blocked_image_source(),
        },
        _ => blocked_image_source(),
    }
}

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
        let sanitised = html::reader(h, allow_remote);

        return (BodyView::ReaderHtml(sanitised.html), sanitised.had_remote);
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
            let sanitised = html::sanitize(h, allow_remote);

            (BodyView::MailHtml(sanitised.html), sanitised.had_remote)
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

/// Cache key for [`resolve_body`] so transformations only run when inputs change.
#[derive(Clone, PartialEq, Eq)]
struct ReaderCacheKey {
    /// Focused message reference for the loaded body.
    msg_ref: Option<MsgRef>,
    /// Monotonic generation of `AppState::body` so replacing a body for the
    /// same `MsgRef` invalidates the cache without cloning raw HTML/text.
    body_gen: u64,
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

    /// Updates cached [`BodyView`] and `had_remote` in a single pass when the
    /// [`ReaderCacheKey`] changes.
    fn sync_cache(
        &mut self,
        body: Option<&(MsgRef, Arc<EmailBody>)>,
        body_gen: u64,
        body_error: Option<&str>,
        reader_mode: bool,
        allow_remote: bool,
    ) {
        let key = ReaderCacheKey {
            msg_ref: body.map(|(r, _)| r.clone()),
            body_gen,
            body_error: body_error.map(String::from),
            reader_mode,
            allow_remote,
        };

        if self.cache_key.as_ref() != Some(&key) {
            let (view, had_remote) = resolve_body(
                body.map(|(_, b)| b.as_ref()),
                body_error,
                reader_mode,
                allow_remote,
            );

            self.cached_body = view;
            self.cached_had_remote = had_remote;
            self.cache_key = Some(key);
            #[cfg(test)]
            {
                self.resolve_calls += 1;
            }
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
            .bg(cx.theme().background)
            .child(
                v_flex()
                    .id("bulk-panel")
                    .test_support()
                    .items_center()
                    .gap(px(14.0))
                    .max_w(px(460.0))
                    .px(px(20.0))
                    .child(
                        div()
                            .text_size(px(18.0))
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
                            .label("Clear selection")
                            .on_click(move |_, _, cx| {
                                state.update(cx, |s, cx| s.dispatch(Action::Escape, false, cx));
                            }),
                        "Clear selection",
                    )),
            )
    }

    /// Renders the message header: subject, avatar, sender, recipients, chips,
    /// date, and reader action links.
    fn render_head(
        &self,
        email: &EmailSummary,
        chips: Vec<String>,
        can_unsubscribe: bool,
        reader_mode: bool,
        cx: &App,
    ) -> impl IntoElement {
        let sender = email.from.first();
        let name = sender.map_or_else(|| "(unknown)".to_string(), |a| format::who(a).to_string());
        let address = sender.map(|a| a.email.clone()).unwrap_or_default();
        let hue = format::avatar_hue(&address);
        let initials = format::initials(&name);
        let to_line = format!("To: {}", people(&email.to));
        let cc_line = (!email.cc.is_empty()).then(|| format!("Cc: {}", people(&email.cc)));
        let long_date = format::long_date(&email.received_at);
        let state_unsub = self.state.clone();
        let state_reader = self.state.clone();
        let state_label = self.state.clone();
        let state_classify = self.state.clone();

        v_flex()
            .flex_none()
            .pt(px(14.0))
            .px(px(20.0))
            .pb(px(10.0))
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .mb(px(10.0))
                    .text_size(px(18.0))
                    .font_semibold()
                    .text_color(cx.theme().foreground)
                    .child(text::text(email.subject.clone())),
            )
            .child(
                h_flex()
                    .items_start()
                    .gap(px(12.0))
                    .child(
                        div()
                            .flex_none()
                            .size(px(40.0))
                            .rounded_full()
                            .bg(hue_color(hue))
                            .text_color(on_hue_color(hue))
                            .font_semibold()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(text::text(initials)),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.0))
                            .child(
                                h_flex()
                                    .flex_wrap()
                                    .gap(px(6.0))
                                    .items_baseline()
                                    .child(div().font_semibold().child(text::text(name)))
                                    .when(!address.is_empty(), |this| {
                                        this.child(
                                            div()
                                                .text_color(cx.theme().muted_foreground)
                                                .child(text::text(address)),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(text::text(to_line)),
                            )
                            .when_some(cc_line, |this, line| {
                                this.child(
                                    div()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(text::text(line)),
                                )
                            })
                            .when(!chips.is_empty(), |this| {
                                this.child(h_flex().flex_wrap().gap(px(4.0)).mt(px(4.0)).children(
                                    chips.into_iter().map(|chip| {
                                        let chip_hue = format::avatar_hue(&chip);

                                        div()
                                            .text_size(px(11.0))
                                            .px(px(7.0))
                                            .rounded(px(10.0))
                                            .bg(hue_color(chip_hue).opacity(0.2))
                                            .text_color(cx.theme().foreground)
                                            .child(text::text(chip))
                                    }),
                                ))
                            }),
                    )
                    .child(
                        v_flex()
                            .flex_none()
                            .items_end()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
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
                                                .xsmall()
                                                .icon(Icon::new(IconName::BellOff).size(px(14.0)))
                                                .label("Unsubscribe")
                                                .tooltip("Unsubscribe from this mailing list")
                                                .text_color(cx.theme().primary)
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
                                            .xsmall()
                                            .selected(reader_mode)
                                            .icon(Icon::new(IconName::BookOpen).size(px(14.0)))
                                            .label("Reader Mode")
                                            .tooltip("Reader Mode")
                                            .when(reader_mode, |btn| {
                                                btn.text_color(cx.theme().primary).font_semibold()
                                            })
                                            .on_click(move |_, _, cx| {
                                                state_reader.update(cx, |s, cx| {
                                                    s.reader_mode = !s.reader_mode;
                                                    cx.notify();
                                                });
                                            }),
                                        "Reader Mode",
                                    ))
                                    .child(text::labelled(
                                        Button::new("reader-labels")
                                            .ghost()
                                            .xsmall()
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
                                            .xsmall()
                                            .icon(Icon::new(IconName::Flag).size(px(14.0)))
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
        let state_load = self.state.clone();
        let state_trust = self.state.clone();
        let trust_label = format!("Always from {domain}");

        h_flex()
            .id("remote-bar")
            .test_support()
            .flex_none()
            .items_center()
            .gap(px(8.0))
            .py(px(6.0))
            .px(px(20.0))
            .bg(cx.theme().secondary)
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_color(cx.theme().muted_foreground)
                    .child(text::text("This message contains remote content.")),
            )
            .child(text::labelled(
                Button::new("load-remote-content")
                    .small()
                    .label("Load Remote Content")
                    .on_click(move |_, _, cx| {
                        state_load.update(cx, |s, cx| {
                            s.allow_remote = true;
                            cx.notify();
                        });
                    }),
                "Load Remote Content",
            ))
            .when(!domain.is_empty(), |this| {
                let domain_for_click = domain.clone();
                let label_for_text = trust_label.clone();

                this.child(text::labelled(
                    Button::new("trust-sender-domain")
                        .small()
                        .label(trust_label)
                        .on_click(move |_, _, cx| {
                            state_trust.update(cx, |s, cx| s.trust_domain(&domain_for_click, cx));
                        }),
                    label_for_text,
                ))
            })
    }

    /// Renders the message body from `self.cached_body` inside the scrollable
    /// `reader-body` region.
    fn render_body(&mut self, cx: &App) -> impl IntoElement {
        let link_handler = {
            let state = self.state.clone();

            move |url: &SharedString, _: &gpui_kit::ClickEvent, _: &mut Window, cx: &mut App| {
                let ui_test = state.read(cx).backend.ui_test;

                match link_action(url.as_ref(), ui_test) {
                    LinkAction::Open(target) => cx.open_url(&target),
                    LinkAction::Toast(msg) => {
                        state.update(cx, |s, cx| s.set_status(msg, cx));
                    }
                }
            }
        };

        let serif =
            matches!(self.cached_body, BodyView::ReaderHtml(_)).then(|| self.serif_font(cx));

        let content = match &self.cached_body {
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
            BodyView::ReaderHtml(html_doc) => {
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
                            .px(px(24.0))
                            .py(px(28.0))
                            .font_family(serif)
                            .text_size(px(17.0))
                            .line_height(relative(1.6))
                            .child(
                                TextView::html("reader-html", html_doc.clone())
                                    .selectable(true)
                                    .image_source(mail_image_source)
                                    .on_link_click(link_handler),
                            ),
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
            BodyView::Loading => v_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .items_center()
                .justify_center()
                .p(px(24.0))
                .text_color(cx.theme().muted_foreground)
                .child(text::text("Loading…"))
                .into_any_element(),
            BodyView::MailHtml(html_doc) => div()
                .id("mail-html")
                .test_support()
                .w_full()
                .p(px(16.0))
                .child(
                    TextView::html("mail-html-content", html_doc.clone())
                        .selectable(true)
                        .image_source(mail_image_source)
                        .on_link_click(link_handler),
                )
                .into_any_element(),
        };

        v_flex()
            .id("reader-body")
            .test_support()
            .track_focus(&self.body_focus)
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .child(content)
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
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (
            picked,
            selected_ref,
            email,
            body,
            body_gen,
            body_error,
            allow_remote,
            reader_mode,
            chips,
        ) = {
            let s = self.state.read(cx);
            let picked = s.selection.len();

            if picked > 1 {
                (picked, None, None, None, 0, None, false, false, Vec::new())
            } else {
                let selected_ref = s.selected_ref();
                let email = selected_ref.as_ref().and_then(|r| {
                    s.focused_email
                        .as_ref()
                        .filter(|e| e.msg_ref() == *r)
                        .or_else(|| s.emails.iter().find(|e| e.msg_ref() == *r))
                        .cloned()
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

                (
                    picked,
                    selected_ref,
                    email,
                    s.body.clone(),
                    s.body_gen,
                    s.body_error.clone(),
                    s.allow_remote,
                    s.reader_mode,
                    chips,
                )
            }
        };

        if picked > 1 {
            return self.render_bulk(picked, cx).into_any_element();
        }

        let Some(email) = selected_ref.and(email) else {
            return v_flex()
                .id("reader")
                .test_support()
                .flex_1()
                .min_h_0()
                .w_full()
                .items_center()
                .justify_center()
                .bg(cx.theme().background)
                .text_color(cx.theme().muted_foreground)
                .child(text::text("Select a message"))
                .into_any_element();
        };

        self.sync_cache(
            body.as_ref(),
            body_gen,
            body_error.as_deref(),
            reader_mode,
            allow_remote,
        );

        let had_remote = self.cached_had_remote;
        let can_unsubscribe = body.as_ref().is_some_and(|(_, b)| b.unsubscribe.is_some());
        let domain = email
            .from
            .first()
            .map(|a| {
                a.email
                    .rsplit('@')
                    .next()
                    .unwrap_or_default()
                    .to_lowercase()
            })
            .unwrap_or_default();
        let attachments = body
            .as_ref()
            .map(|(_, b)| b.attachments.clone())
            .unwrap_or_default();

        v_flex()
            .id("reader")
            .test_support()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(self.render_head(&email, chips, can_unsubscribe, reader_mode, cx))
            .when(had_remote && !allow_remote && !reader_mode, |this| {
                this.child(self.render_remote_bar(domain, cx))
            })
            .child(self.render_body(cx))
            .when(!attachments.is_empty(), |this| {
                this.child(self.render_attachments(email.account_id, email.id, attachments, cx))
            })
            .into_any_element()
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
        let src = r##"<table style="width:600px" bgcolor="#fff" cellpadding="4"><tr><td align="left" style="color:red"><font color="blue">Electricity</font></td><td colspan="2">$18</td></tr></table>"##;
        let reader_out = html::reader(src, false).html;
        let sanitize_out = html::sanitize(src, false).html;

        assert_ne!(
            reader_out, sanitize_out,
            "fixture must produce distinct reader and sanitize outputs"
        );

        let html_body = make_body(Some("   "), Some(src));

        assert_eq!(
            body_view(Some(&html_body), None, true, false),
            BodyView::ReaderHtml(reader_out)
        );
        assert_eq!(
            body_view(Some(&html_body), None, false, false),
            BodyView::MailHtml(sanitize_out)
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

        // ReaderHtml with remote blocked: 1 clean pass, had_remote == true, presentation & remote stripped.
        let ((view, had_remote), cleans) =
            html::count_cleans_on_thread(|| resolve_body(Some(&remote_html), None, true, false));
        assert_eq!(cleans, 1);
        assert!(had_remote);
        match view {
            BodyView::ReaderHtml(out) => {
                assert!(out.contains("Hello"), "{out}");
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
}
