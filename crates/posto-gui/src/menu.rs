//! Native application menu bar (installed on macOS and Windows) whose items
//! dispatch the application's GPUI actions.

use gpui_kit::component::input;
use gpui_kit::{Menu, MenuItem, OsAction, SystemMenuType};

use crate::app;

/// Builds the top-level menu bar tree.
///
/// GPUI attaches displayed keystrokes to menu items from the active keymap by
/// matching each item's action, so no separate keymap parameter is needed.
pub fn build() -> Vec<Menu> {
    build_for_os(cfg!(target_os = "macos"))
}

/// Builds the top-level menu bar tree for macOS (`is_mac == true`) or other
/// desktop platforms (`is_mac == false`).
fn build_for_os(is_mac: bool) -> Vec<Menu> {
    let mut menus = Vec::new();

    if is_mac {
        menus.push(Menu::new("Posto").items([
            MenuItem::action("Settings…", app::OpenSettings),
            MenuItem::separator(),
            MenuItem::os_submenu("Services", SystemMenuType::Services),
            MenuItem::separator(),
            MenuItem::action("Quit Posto", app::Quit),
        ]));
    }

    menus.push(Menu::new("File").items([
        MenuItem::action("New Message", app::Compose),
        MenuItem::action("Reply", app::Reply),
        MenuItem::action("Reply All", app::ReplyAll),
        MenuItem::separator(),
        MenuItem::action("Archive", app::Archive),
        MenuItem::action("Move to Junk", app::Junk),
        MenuItem::action("Delete", app::Delete),
        MenuItem::separator(),
        MenuItem::action("Mark Read/Unread", app::ToggleRead),
        MenuItem::action("Flag/Unflag", app::ToggleFlag),
        MenuItem::action("Move…", app::Move),
        MenuItem::action("Labels…", app::Label),
        MenuItem::action("Classify as…", app::Classify),
        MenuItem::separator(),
        MenuItem::action("Sync Now", app::Sync),
    ]));

    menus.push(Menu::new("Edit").items([
        MenuItem::os_action("Undo", input::Undo, OsAction::Undo),
        MenuItem::os_action("Redo", input::Redo, OsAction::Redo),
        MenuItem::separator(),
        MenuItem::os_action("Cut", input::Cut, OsAction::Cut),
        MenuItem::os_action("Copy", input::Copy, OsAction::Copy),
        MenuItem::os_action("Paste", input::Paste, OsAction::Paste),
        MenuItem::os_action("Select All", input::SelectAll, OsAction::SelectAll),
    ]));

    menus.push(Menu::new("View").items([
        MenuItem::action("Search", app::Search),
        MenuItem::action("Next Message", app::Next),
        MenuItem::action("Previous Message", app::Prev),
        MenuItem::action("Open", app::Open),
        MenuItem::action("Back", app::Back),
    ]));

    menus
}

#[cfg(test)]
mod tests {
    use std::any::TypeId;

    use super::*;

    fn collect_action_types(items: &[MenuItem], out: &mut Vec<TypeId>) {
        for item in items {
            match item {
                MenuItem::Action { action, .. } => out.push(action.as_any().type_id()),
                MenuItem::Submenu(sub) => collect_action_types(&sub.items, out),
                MenuItem::Separator | MenuItem::SystemMenu(_) => {}
            }
        }
    }

    #[test]
    fn build_covers_actions() {
        let menus = build();
        let mut types = Vec::new();

        for menu in &menus {
            collect_action_types(&menu.items, &mut types);
        }

        for (label, id) in [
            ("Compose", TypeId::of::<app::Compose>()),
            ("Archive", TypeId::of::<app::Archive>()),
            ("Sync", TypeId::of::<app::Sync>()),
            ("Search", TypeId::of::<app::Search>()),
        ] {
            assert!(types.contains(&id), "missing menu item for {label}");
        }

        assert_eq!(
            types.contains(&TypeId::of::<app::OpenSettings>()),
            cfg!(target_os = "macos")
        );
        assert_eq!(
            types.contains(&TypeId::of::<app::Quit>()),
            cfg!(target_os = "macos")
        );
        assert!(menus.len() >= 3);
    }

    #[test]
    fn macos_menu_includes_settings_and_quit() {
        let menus = build_for_os(true);
        let mut types = Vec::new();

        for menu in &menus {
            collect_action_types(&menu.items, &mut types);
        }

        assert!(types.contains(&TypeId::of::<app::OpenSettings>()));
        assert!(types.contains(&TypeId::of::<app::Quit>()));

        let non_mac = build_for_os(false);
        let mut non_mac_types = Vec::new();

        for menu in &non_mac {
            collect_action_types(&menu.items, &mut non_mac_types);
        }

        assert!(!non_mac_types.contains(&TypeId::of::<app::OpenSettings>()));
        assert!(!non_mac_types.contains(&TypeId::of::<app::Quit>()));
    }
}
