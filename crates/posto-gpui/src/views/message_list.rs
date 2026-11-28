//! Middle pane: one row per email with avatar, sender, date, subject, preview,
//! status marks, and mailbox/classification chips.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ElementId, Entity, InteractiveElement as _, IntoElement, MouseButton, ParentElement as _,
    ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
    div, px,
};
use posto_core::classify::Tray;
use posto_core::shortcuts::Action;
use posto_core::store::mailbox_groups;

use crate::app::{AppState, enabled_ids, tray_label};
use crate::format;
use crate::selection::Click;
use crate::state::{Folder, rows_for_display};
use crate::views::{HEAD, RADIUS_MD, hue_color, on_hue_color, sidebar, text};

/// Renders the message list pane for the current folder or search results.
pub fn render(
    state: Entity<AppState>,
    scroll_handle: &ScrollHandle,
    cx: &mut App,
) -> impl IntoElement + use<> {
    let scroll_request = state.update(cx, |s, _| s.scroll_request.take());
    let (
        emails,
        mailboxes,
        current,
        selection,
        classified,
        cfg,
        searching,
        sidebar_open,
        triage,
        has_more,
    ) = {
        let s = state.read(cx);

        (
            s.emails.clone(),
            s.mailboxes.clone(),
            s.selected_mailbox.clone(),
            s.selection.clone(),
            s.classified.clone(),
            s.backend.cfg.clone(),
            !s.search_query.trim().is_empty(),
            s.sidebar_open,
            s.triage,
            s.has_more,
        )
    };
    let display_rows = rows_for_display(&emails);

    if let Some(target_key) = scroll_request
        && let Some(ix) = display_rows.iter().position(|(key, _)| *key == target_key)
    {
        scroll_handle.scroll_to_item(ix);
    }

    let picked = selection.len();
    let now = chrono::Utc::now();
    let mailbox = match &current {
        Some(Folder::Mailbox { account_id, id }) => mailboxes
            .iter()
            .find(|m| m.account_id == *account_id && m.id == *id)
            .cloned(),
        _ => None,
    };
    let group = match &current {
        Some(Folder::Merged { key }) => mailbox_groups(&mailboxes, &enabled_ids(&cfg))
            .into_iter()
            .find(|g| g.key == *key),
        _ => None,
    };
    let accounts: Vec<(String, String)> = cfg
        .accounts_enabled()
        .map(|a| (a.id.clone(), a.display_name().to_string()))
        .collect();
    // Rows of several accounts say which account they belong to.
    let tag_accounts =
        accounts.len() > 1 && (group.is_some() || searching || current == Some(Folder::Triage));
    // Sent and drafts are about who the mail went to.
    let folder_role = mailbox
        .as_ref()
        .and_then(|m| m.role.as_deref())
        .or(group.as_ref().and_then(|g| g.role.as_deref()));
    let show_recipient = matches!(folder_role, Some("sent" | "drafts"));
    let (title, counts) = match (&mailbox, searching) {
        (_, true) => ("Search".to_string(), format!("{} results", emails.len())),
        (None, _) => match &current {
            Some(Folder::Triage) => ("Triage".to_string(), format!("{triage} to deal with")),
            Some(Folder::Unsure) => (
                "Unsure".to_string(),
                format!("{} messages to review", emails.len()),
            ),
            _ => match &group {
                Some(g) => (
                    g.name.clone(),
                    format!("{} messages, {} unread", g.total, g.unread),
                ),
                None => ("Posto".to_string(), String::new()),
            },
        },
        (Some(m), _) => (
            m.name.clone(),
            format!("{} messages, {} unread", m.total, m.unread),
        ),
    };

    let head = h_flex()
        .flex_none()
        .h(px(HEAD))
        .pr(px(12.0))
        .pl(px(if sidebar_open { 12.0 } else { 8.0 }))
        .gap(px(10.0))
        .items_center()
        .border_b_1()
        .border_color(cx.theme().border)
        .when(!sidebar_open, |this| {
            this.child(sidebar::sidebar_open_button(state.clone()))
        })
        .child(
            v_flex()
                .min_w_0()
                .flex_1()
                .child(div().font_semibold().child(text::text(title)))
                .child(
                    h_flex()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(text::text(counts))
                        .when(picked > 1, |this| {
                            this.child(
                                div()
                                    .font_semibold()
                                    .text_color(cx.theme().primary)
                                    .child(text::text(format!(" · {picked} selected"))),
                            )
                        }),
                ),
        );

    let mut row_elements: Vec<gpui_kit::AnyElement> = Vec::with_capacity(display_rows.len() + 2);

    if emails.is_empty() {
        let empty = if current == Some(Folder::Triage) && !searching {
            "Nothing owed"
        } else {
            "No messages"
        };

        row_elements.push(
            div()
                .p(px(24.0))
                .text_center()
                .text_color(cx.theme().muted_foreground)
                .child(text::text(empty))
                .into_any_element(),
        );
    }

    for (key, e) in display_rows {
        let people = if show_recipient { &e.to } else { &e.from };
        let person = people.first();
        let name = person.map(format::who).unwrap_or("(unknown)").to_string();
        let seed = person.map_or_else(|| name.clone(), |a| a.email.clone());
        let hue = format::avatar_hue(&seed);
        let account_chip = tag_accounts
            .then(|| accounts.iter().find(|(id, _)| *id == e.account_id))
            .flatten()
            .map(|(_, acc_name)| (acc_name.clone(), format::avatar_hue(acc_name)));
        let chips: Vec<(String, u16)> = account_chip
            .into_iter()
            .chain(
                e.mailbox_ids
                    .iter()
                    .filter_map(|id| {
                        mailboxes
                            .iter()
                            .find(|m| m.account_id == e.account_id && &m.id == id)
                    })
                    .filter(|m| match &current {
                        Some(Folder::Mailbox { account_id, id }) => {
                            !(m.account_id == *account_id && m.id == *id)
                        }
                        Some(Folder::Merged { .. }) => !group.as_ref().is_some_and(|g| {
                            g.members
                                .iter()
                                .any(|(a, id)| *a == m.account_id && *id == m.id)
                        }),
                        Some(Folder::Unsure | Folder::Triage) | None => true,
                    })
                    .map(|m| (m.name.clone(), format::avatar_hue(&m.name))),
            )
            .collect();
        // The tray's mailbox name, unless a mailbox chip or the open folder says it.
        let (tray_chip, unsure_chip) = match classified.get(&key) {
            Some((tray, unsure)) => {
                let tray_name = Tray::parse_in(&cfg.classify, tray)
                    .ok()
                    .map(|t| tray_label(&cfg, &t));
                let shown = tray_name.filter(|n| {
                    !chips.iter().any(|(c, _)| c.eq_ignore_ascii_case(n))
                        && mailbox
                            .as_ref()
                            .is_none_or(|m| !m.name.eq_ignore_ascii_case(n))
                        && group.as_ref().is_none_or(|g| {
                            // Grouping trims and lower-cases names; so does this.
                            g.key != format!("name:{}", n.trim().to_lowercase())
                                && !g.name.eq_ignore_ascii_case(n)
                        })
                });

                (shown, *unsure)
            }
            None => (None, false),
        };
        let is_selected = selection.is_selected(&key);
        let is_focused = selection.focus.as_deref() == Some(key.as_str());
        let is_unread = e.is_unread();
        let is_flagged = e.is_flagged();
        let row_id = key.clone();
        let menu_id = key.clone();
        let archive_id = key.clone();
        let delete_id = key.clone();
        let key_shared = SharedString::from(key);
        let group_name = SharedString::from(format!("row-hover-{key_shared}"));
        let date_text = format::short_date(&e.received_at, now);
        let initials = format::initials(&name);

        let top_line = h_flex()
            .relative()
            .items_center()
            .gap(px(6.0))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .when(is_unread, |this| this.font_bold())
                    .child(text::text(name)),
            )
            .when(is_unread, |this| {
                this.child(
                    div()
                        .id((ElementId::from("row-unread"), key_shared.clone()))
                        .aria_label("Unread")
                        .tooltip(|window, cx| Tooltip::new("Unread").build(window, cx))
                        .flex_none()
                        .size(px(8.0))
                        .rounded_full()
                        .bg(cx.theme().primary),
                )
            })
            .when(is_flagged, |this| {
                this.child(
                    div()
                        .id((ElementId::from("row-flag"), key_shared.clone()))
                        .aria_label("Flagged")
                        .tooltip(|window, cx| Tooltip::new("Flagged").build(window, cx))
                        .flex_none()
                        .flex()
                        .items_center()
                        .child(
                            Icon::new(IconName::Flag)
                                .size(px(12.0))
                                .text_color(cx.theme().primary),
                        ),
                )
            })
            .when(e.has_attachment, |this| {
                this.child(
                    div()
                        .id((ElementId::from("row-attachment"), key_shared.clone()))
                        .aria_label("Has attachment")
                        .tooltip(|window, cx| Tooltip::new("Has attachment").build(window, cx))
                        .flex_none()
                        .flex()
                        .items_center()
                        .child(
                            Icon::new(IconName::Paperclip)
                                .size(px(12.0))
                                .text_color(cx.theme().muted_foreground),
                        ),
                )
            })
            .child(
                div()
                    .flex_none()
                    .min_w(px(42.0))
                    .text_right()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .group_hover(group_name.clone(), |style| style.invisible())
                    .child(text::text(date_text)),
            )
            .child(
                h_flex()
                    .absolute()
                    .right_0()
                    .top_0()
                    .bottom_0()
                    .items_center()
                    .gap(px(2.0))
                    .invisible()
                    .group_hover(group_name.clone(), |style| style.visible())
                    .child(
                        Button::new((ElementId::from("row-archive"), key_shared.clone()))
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(IconName::Archive).size(px(14.0)))
                            .accessibility_label("Archive")
                            .tooltip("Archive")
                            .on_click({
                                let state = state.clone();
                                move |_, _, cx| {
                                    cx.stop_propagation();
                                    state.update(cx, |s, cx| {
                                        s.click_email(&archive_id, Click::Plain, cx);
                                        s.dispatch(Action::Archive, false, cx);
                                    });
                                }
                            }),
                    )
                    .child(
                        Button::new((ElementId::from("row-delete"), key_shared.clone()))
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(IconName::Trash).size(px(14.0)))
                            .accessibility_label("Delete")
                            .tooltip("Delete")
                            .on_click({
                                let state = state.clone();
                                move |_, _, cx| {
                                    cx.stop_propagation();
                                    state.update(cx, |s, cx| {
                                        s.click_email(&delete_id, Click::Plain, cx);
                                        s.dispatch(Action::Delete, false, cx);
                                    });
                                }
                            }),
                    ),
            );

        let has_chips = !chips.is_empty() || tray_chip.is_some() || unsure_chip;

        let row = h_flex()
            .id((ElementId::from("row"), key_shared.clone()))
            .test_support()
            .group(group_name)
            .w_full()
            .items_start()
            .gap(px(10.0))
            .py(px(9.0))
            .px(px(10.0))
            .rounded(px(RADIUS_MD))
            .border_2()
            .border_color(if is_focused {
                cx.theme().primary
            } else {
                cx.theme().transparent
            })
            .cursor_pointer()
            .when(is_selected, |this| this.bg(cx.theme().list_active))
            .when(!is_selected, |this| {
                this.hover(|style| style.bg(cx.theme().list_hover))
            })
            .on_click({
                let state = state.clone();
                move |ev, _, cx| {
                    let m = ev.modifiers();
                    let kind = if m.platform || m.control {
                        Click::Toggle
                    } else if m.shift {
                        Click::Range
                    } else {
                        Click::Plain
                    };

                    state.update(cx, |s, cx| s.click_email(&row_id, kind, cx));
                }
            })
            .on_mouse_down(MouseButton::Right, {
                let state = state.clone();
                move |ev, _, cx| {
                    cx.stop_propagation();
                    state.update(cx, |s, cx| {
                        s.open_message_menu(
                            &menu_id,
                            f64::from(ev.position.x.as_f32()),
                            f64::from(ev.position.y.as_f32()),
                            cx,
                        );
                    });
                }
            })
            .child(
                div()
                    .flex_none()
                    .size(px(36.0))
                    .rounded_full()
                    .bg(hue_color(hue))
                    .text_color(on_hue_color(hue))
                    .text_xs()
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
                    .child(top_line)
                    .child(
                        div()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .when(is_unread, |this| this.font_bold())
                            .child(text::text(e.subject.clone())),
                    )
                    .when(!e.preview.is_empty(), |this| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .overflow_hidden()
                                .max_h(px(32.0))
                                .child(text::text(e.preview.clone())),
                        )
                    })
                    .when(has_chips, |this| {
                        this.child(
                            h_flex()
                                .flex_wrap()
                                .gap(px(4.0))
                                .mt(px(4.0))
                                .children(chips.into_iter().map(|(chip, chip_hue)| {
                                    div()
                                        .text_size(px(11.0))
                                        .px(px(7.0))
                                        .rounded(px(10.0))
                                        .bg(hue_color(chip_hue).opacity(0.2))
                                        .text_color(cx.theme().foreground)
                                        .child(text::text(chip))
                                }))
                                .when_some(tray_chip, |this, tray_name| {
                                    this.child(
                                        div()
                                            .id((ElementId::from("row-tray"), key_shared.clone()))
                                            .aria_description("Classified as")
                                            .tooltip(|window, cx| {
                                                Tooltip::new("Classified as").build(window, cx)
                                            })
                                            .text_size(px(11.0))
                                            .px(px(7.0))
                                            .rounded(px(10.0))
                                            .bg(cx.theme().secondary)
                                            .text_color(cx.theme().muted_foreground)
                                            .child(text::text(tray_name)),
                                    )
                                })
                                .when(unsure_chip, |this| {
                                    this.child(
                                        div()
                                            .id((ElementId::from("row-unsure"), key_shared.clone()))
                                            .aria_description("Jev was not sure; review it")
                                            .tooltip(|window, cx| {
                                                Tooltip::new("Jev was not sure; review it")
                                                    .build(window, cx)
                                            })
                                            .text_size(px(11.0))
                                            .px(px(7.0))
                                            .rounded(px(10.0))
                                            .bg(cx.theme().primary)
                                            .text_color(cx.theme().primary_foreground)
                                            .child(text::text("Unsure")),
                                    )
                                }),
                        )
                    }),
            );

        row_elements.push(row.into_any_element());
    }

    if has_more {
        let state = state.clone();

        row_elements.push(
            h_flex()
                .justify_center()
                .py(px(8.0))
                .child(text::labelled(
                    Button::new("load-more")
                        .small()
                        .label("Load more")
                        .on_click(move |_, _, cx| {
                            state.update(cx, |s, cx| s.load_more(cx));
                        }),
                    "Load more",
                ))
                .into_any_element(),
        );
    }

    v_flex()
        .id("message-list")
        .test_support()
        .size_full()
        .overflow_hidden()
        .bg(cx.theme().background)
        .text_color(cx.theme().foreground)
        .child(head)
        .child(
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .child(
                    v_flex()
                        .id("rows")
                        .size_full()
                        .overflow_y_scroll()
                        .track_scroll(scroll_handle)
                        .p(px(6.0))
                        .gap(px(2.0))
                        .children(row_elements),
                )
                .vertical_scrollbar(scroll_handle),
        )
}
