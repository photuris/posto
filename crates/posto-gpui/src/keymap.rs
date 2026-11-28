//! Keyboard shortcut translation from `posto_core::shortcuts::Keymap` to
//! GPUI [`KeyBinding`]s, plus shortcut display helpers.

use std::rc::Rc;

use gpui_kit::{App, KeyBinding, KeyBindingContextPredicate};
use posto_core::shortcuts::{Action, Chord, Keymap};

use crate::app;

/// Context predicate for bindings that stay active inside text inputs (escape
/// and ctrl+enter), while staying blocked by confirmations and context menus.
pub const SPECIAL: &str = "(Shell || Shell > Input) && !Confirm && !ContextMenu";

/// Context predicate for regular shell shortcuts outside text inputs and modal
/// layers.
pub const NORMAL: &str = "Shell && !Input && !Modal";

/// Every action, in the order Settings lists them.
pub const ALL_ACTIONS: [Action; 24] = [
    Action::Next,
    Action::Prev,
    Action::Open,
    Action::Back,
    Action::Escape,
    Action::Archive,
    Action::Delete,
    Action::Junk,
    Action::Reply,
    Action::ReplyAll,
    Action::Compose,
    Action::ToggleRead,
    Action::ToggleFlag,
    Action::Move,
    Action::Search,
    Action::Sync,
    Action::Send,
    Action::ExtendNext,
    Action::ExtendPrev,
    Action::SelectAll,
    Action::Classify,
    Action::Label,
    Action::DeleteConfirmed,
    Action::ToggleSidebar,
];

/// Host operating system family for platform modifier spelling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Os {
    /// macOS (`meta` renders as `cmd-`).
    Mac,
    /// Linux, Windows, and other non-macOS systems (`meta` renders as `super-`).
    Other,
}

/// One planned GPUI key binding before parsing with [`KeyBinding::load`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Planned {
    /// GPUI keystroke syntax such as `secondary-enter` or `shift-#`.
    pub keystroke: String,
    /// Core action triggered by this binding.
    pub action: Action,
    /// GPUI key context predicate string.
    pub predicate: &'static str,
}

/// True when `key` is a single non-letter character such as `#`, `/` or `!`.
fn is_single_non_letter(key: &str) -> bool {
    let mut chars = key.chars();
    matches!((chars.next(), chars.next()), (Some(c), None) if !c.is_alphabetic())
}

/// Maps a core key name onto GPUI's key name.
fn gpui_key_name(key: &str) -> &str {
    match key {
        "arrowdown" => "down",
        "arrowup" => "up",
        "arrowleft" => "left",
        "arrowright" => "right",
        other => other,
    }
}

/// Formats `chord` in GPUI's keystroke syntax for `os`.
fn format_keystroke(chord: &Chord, os: Os) -> String {
    let mut out = String::new();

    if chord.ctrl {
        out.push_str("secondary-");
    }

    if chord.alt {
        out.push_str("alt-");
    }

    if chord.shift {
        out.push_str("shift-");
    }

    if chord.meta {
        match os {
            Os::Mac => out.push_str("cmd-"),
            Os::Other => out.push_str("super-"),
        }
    }

    out.push_str(gpui_key_name(&chord.key));
    out
}

/// Context predicate for `chord`: escape and ctrl+enter reach through text
/// inputs; all other chords are scoped outside inputs and modal layers.
fn predicate_for(chord: &Chord) -> &'static str {
    if chord.key == "escape" || (chord.ctrl && chord.key == "enter") {
        SPECIAL
    } else {
        NORMAL
    }
}

/// Translates every chord in `keymap` into ordered [`Planned`] entries for `os`.
///
/// Synthesized shifted forms for single non-letter chords come first, then
/// chords without `meta`, then chords with `meta`. Because GPUI picks the later
/// binding at the same depth, explicit bindings beat synthesized ones and
/// explicit `meta` chords beat `ctrl` chords on macOS.
pub fn plan(keymap: &Keymap, os: Os) -> Vec<Planned> {
    let mut synthesized = Vec::new();
    let mut without_meta = Vec::new();
    let mut with_meta = Vec::new();

    for action in ALL_ACTIONS {
        for chord in keymap.chords_for(action) {
            let predicate = predicate_for(&chord);

            if !chord.shift && is_single_non_letter(&chord.key) {
                let shifted = Chord {
                    shift: true,
                    ..chord.clone()
                };

                if keymap.lookup(&shifted).is_none() {
                    synthesized.push(Planned {
                        keystroke: format_keystroke(&shifted, os),
                        action,
                        predicate,
                    });
                }
            }

            let entry = Planned {
                keystroke: format_keystroke(&chord, os),
                action,
                predicate,
            };

            if chord.meta {
                with_meta.push(entry);
            } else {
                without_meta.push(entry);
            }
        }
    }

    synthesized.extend(without_meta);
    synthesized.extend(with_meta);
    synthesized
}

/// Loads `keymap` into GPUI [`KeyBinding`]s for the host OS of `cx`.
///
/// Keystrokes or predicates rejected by GPUI are logged and skipped.
pub fn bindings(keymap: &Keymap, cx: &App) -> Vec<KeyBinding> {
    let os = if cx.platform_info().is_mac() {
        Os::Mac
    } else {
        Os::Other
    };
    let mut out = Vec::new();

    for planned in plan(keymap, os) {
        let predicate = match KeyBindingContextPredicate::parse(planned.predicate) {
            Ok(predicate) => Rc::new(predicate),
            Err(e) => {
                tracing::error!(
                    predicate = planned.predicate,
                    error = %e,
                    "invalid key binding context predicate"
                );
                continue;
            }
        };

        match KeyBinding::load(
            &planned.keystroke,
            app::gpui_action(planned.action),
            Some(predicate),
            false,
            None,
            cx,
        ) {
            Ok(binding) => out.push(binding),
            Err(e) => {
                tracing::warn!(
                    chord = %planned.keystroke,
                    error = %e,
                    "ignoring unsupported key binding"
                );
            }
        }
    }

    out
}

/// The snake_case name of `action`, as used in `config.toml`.
pub fn action_name(action: Action) -> String {
    serde_json::to_value(action)
        .ok()
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_default()
}

/// A readable label such as `Reply all`.
pub fn action_label(action: Action) -> String {
    let name = action_name(action).replace('_', " ");
    let mut chars = name.chars();

    chars
        .next()
        .map(|c| c.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// Chord text that `Keymap::parse_chord` reads back, e.g. `ctrl+enter`.
pub fn chord_text(c: &Chord) -> String {
    let mut parts: Vec<&str> = Vec::new();

    for (on, name) in [
        (c.ctrl, "ctrl"),
        (c.alt, "alt"),
        (c.shift, "shift"),
        (c.meta, "meta"),
    ] {
        if on {
            parts.push(name);
        }
    }

    parts.push(&c.key);
    parts.join("+")
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use gpui_kit::{Modifiers, TestAppContext};

    use super::*;

    fn overrides(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect()
    }

    #[test]
    fn bindings_follow_the_keymap() {
        let defaults = Keymap::defaults();
        let default_archive = defaults.chord_for(Action::Archive).unwrap();
        let default_archive_keystroke = format_keystroke(&default_archive, Os::Other);

        assert_eq!(
            defaults.chord_for(Action::Send),
            Some(Keymap::parse_chord("ctrl+enter").unwrap())
        );

        let keymap = Keymap::from_config(&overrides(&[("archive", "a")])).unwrap();
        let planned = plan(&keymap, Os::Other);

        assert!(planned.contains(&Planned {
            keystroke: "a".to_string(),
            action: Action::Archive,
            predicate: NORMAL,
        }));
        assert!(
            !planned
                .iter()
                .any(|p| p.action == Action::Archive && p.keystroke == default_archive_keystroke),
            "default archive chord {default_archive_keystroke:?} remained bound to Archive"
        );
        assert!(planned.contains(&Planned {
            keystroke: "secondary-enter".to_string(),
            action: Action::Send,
            predicate: SPECIAL,
        }));
    }

    #[test]
    fn text_fields_pass_only_escape_and_ctrl_enter() {
        let keymap = Keymap::from_config(&overrides(&[("send", "ctrl+shift+enter")])).unwrap();
        let planned = plan(&keymap, Os::Other);
        let mut special_count = 0;
        let mut normal_count = 0;

        for entry in &planned {
            let is_escape = entry.keystroke == "escape" || entry.keystroke.ends_with("-escape");
            let is_ctrl_enter =
                entry.keystroke.contains("secondary-") && entry.keystroke.ends_with("-enter");
            let expected = if is_escape || is_ctrl_enter {
                special_count += 1;
                SPECIAL
            } else {
                normal_count += 1;
                NORMAL
            };

            assert_eq!(
                entry.predicate, expected,
                "unexpected predicate for {entry:?}"
            );
        }

        assert!(planned.contains(&Planned {
            keystroke: "secondary-shift-enter".to_string(),
            action: Action::Send,
            predicate: SPECIAL,
        }));
        assert!(special_count > 0);
        assert!(normal_count > 0);
    }

    #[test]
    fn a_symbol_chord_also_binds_its_shifted_form() {
        let defaults = Keymap::defaults();
        let hash = Keymap::parse_chord("#").unwrap();

        assert!(
            defaults.chords_for(Action::Delete).contains(&hash),
            "defaults must bind # to Delete"
        );

        let default_plan = plan(&defaults, Os::Other);

        assert!(default_plan.contains(&Planned {
            keystroke: "#".to_string(),
            action: Action::Delete,
            predicate: NORMAL,
        }));
        assert!(default_plan.contains(&Planned {
            keystroke: "shift-#".to_string(),
            action: Action::Delete,
            predicate: NORMAL,
        }));

        let overridden = Keymap::from_config(&overrides(&[("archive", "shift+#")])).unwrap();
        let shifted: Vec<_> = plan(&overridden, Os::Other)
            .into_iter()
            .filter(|p| p.keystroke == "shift-#")
            .collect();

        assert_eq!(shifted.len(), 1, "expected one shift-# entry: {shifted:?}");
        assert_eq!(shifted[0].action, Action::Archive);
    }

    #[test]
    fn collisions_keep_the_old_winner() {
        let first = Keymap::from_config(&overrides(&[("archive", "meta+x"), ("delete", "ctrl+x")]))
            .unwrap();
        let mac_first = plan(&first, Os::Mac);
        let mac_first_winner = mac_first
            .iter()
            .rfind(|p| p.keystroke == "cmd-x" || p.keystroke == "secondary-x")
            .unwrap();

        assert_eq!(mac_first_winner.action, Action::Archive);

        let swapped =
            Keymap::from_config(&overrides(&[("delete", "meta+x"), ("archive", "ctrl+x")]))
                .unwrap();
        let mac_swapped = plan(&swapped, Os::Mac);
        let mac_swapped_winner = mac_swapped
            .iter()
            .rfind(|p| p.keystroke == "cmd-x" || p.keystroke == "secondary-x")
            .unwrap();

        assert_eq!(mac_swapped_winner.action, Action::Delete);

        let other = plan(&first, Os::Other);

        assert!(other.contains(&Planned {
            keystroke: "super-x".to_string(),
            action: Action::Archive,
            predicate: NORMAL,
        }));
        assert!(other.contains(&Planned {
            keystroke: "secondary-x".to_string(),
            action: Action::Delete,
            predicate: NORMAL,
        }));
    }

    #[gpui_kit::test]
    fn function_keys_pass_through(cx: &mut TestAppContext) {
        let keymap =
            Keymap::from_config(&overrides(&[("sync", "f5"), ("search", "ctrl+f13")])).unwrap();

        cx.update(|cx| {
            let loaded = bindings(&keymap, cx);
            let sync = loaded
                .iter()
                .find(|b| b.action().as_any().is::<app::Sync>())
                .expect("Sync binding loaded");

            assert_eq!(sync.keystrokes().len(), 1);
            assert_eq!(sync.keystrokes()[0].key(), "f5");
            assert_eq!(sync.keystrokes()[0].modifiers(), &Modifiers::none());

            let search = loaded
                .iter()
                .find(|b| b.action().as_any().is::<app::Search>())
                .expect("Search binding loaded");

            assert_eq!(search.keystrokes().len(), 1);
            assert_eq!(search.keystrokes()[0].key(), "f13");
            assert_eq!(
                search.keystrokes()[0].modifiers(),
                &Modifiers::secondary_key(cx)
            );
        });

        let bad = Keymap::from_config(&overrides(&[("sync", "ctrl+foo-bar")])).unwrap();

        cx.update(|cx| {
            let loaded = bindings(&bad, cx);

            assert!(
                !loaded.iter().any(|b| b.action().as_any().is::<app::Sync>()),
                "invalid keystroke should be skipped"
            );
            assert!(
                loaded
                    .iter()
                    .any(|b| b.action().as_any().is::<app::Archive>()),
                "valid bindings should still load"
            );
        });
    }
}
