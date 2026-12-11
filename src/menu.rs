//! The app's menus as data, and the two places they are drawn: a row inside the window
//! (Windows, Linux) or the macOS menu bar. The Patina suite reads the same data.
use eframe::egui;

/// One menu of the app, as data: the same description feeds the macOS menu bar, the menu row
/// inside the window on other systems, and the Patina suite.
#[derive(Clone, Debug, PartialEq)]
pub struct Menu {
    pub title: String,
    pub items: Vec<MenuItem>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum MenuItem {
    Action {
        /// Stable id, handed back to `App::menu_action`. Lowercase, dot separated, e.g. "file.open".
        id: String,
        label: String,
        enabled: bool,
        /// Some for an item that shows a tick.
        checked: Option<bool>,
        shortcut: Option<egui::KeyboardShortcut>,
    },
    Submenu(Menu),
    Separator,
}

impl MenuItem {
    /// An enabled item without a tick or a shortcut.
    pub fn action(id: &str, label: &str) -> MenuItem {
        MenuItem::Action {
            id: id.to_string(),
            label: label.to_string(),
            enabled: true,
            checked: None,
            shortcut: None,
        }
    }

    pub fn enabled(mut self, on: bool) -> MenuItem {
        if let MenuItem::Action { enabled, .. } = &mut self {
            *enabled = on;
        }
        self
    }

    pub fn checked(mut self, on: bool) -> MenuItem {
        if let MenuItem::Action { checked, .. } = &mut self {
            *checked = Some(on);
        }
        self
    }

    pub fn shortcut(mut self, keys: egui::KeyboardShortcut) -> MenuItem {
        if let MenuItem::Action { shortcut, .. } = &mut self {
            *shortcut = Some(keys);
        }
        self
    }
}

/// ⌘Q. In the macOS menu bar, the item carrying it takes the place of the predefined Quit.
pub(crate) const QUIT_KEY: egui::KeyboardShortcut =
    egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::Q);

/// Draws the menus as a row inside the window; returns the id of the item clicked this frame.
pub fn show(ui: &mut egui::Ui, menus: &[Menu]) -> Option<String> {
    let mut clicked = None;
    egui::MenuBar::new().ui(ui, |ui| {
        for m in menus {
            ui.menu_button(&m.title, |ui| show_items(ui, &m.items, &mut clicked));
        }
    });
    clicked
}

/// Draws these items into an open menu, such as a row's right-click menu; returns the id of the
/// item clicked this frame.
pub fn items(ui: &mut egui::Ui, items: &[MenuItem]) -> Option<String> {
    let mut clicked = None;
    show_items(ui, items, &mut clicked);
    clicked
}

fn show_items(ui: &mut egui::Ui, items: &[MenuItem], clicked: &mut Option<String>) {
    for item in items {
        match item {
            MenuItem::Action {
                id,
                label,
                enabled,
                checked,
                shortcut,
            } => {
                let hit = match checked {
                    Some(on) => {
                        let mut on = *on;
                        ui.add_enabled(*enabled, egui::Checkbox::new(&mut on, label))
                            .clicked()
                    }
                    None => {
                        let mut button = egui::Button::new(label);
                        if let Some(s) = shortcut {
                            button = button.shortcut_text(ui.ctx().format_shortcut(s));
                        }
                        ui.add_enabled(*enabled, button).clicked()
                    }
                };
                if hit {
                    *clicked = Some(id.clone());
                }
            }
            MenuItem::Submenu(m) => {
                ui.menu_button(&m.title, |ui| show_items(ui, &m.items, clicked));
            }
            MenuItem::Separator => {
                ui.separator();
            }
        }
    }
}

/// The shortcut in muda's accelerator spelling, e.g. "Cmd+Comma".
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn accelerator_text(s: &egui::KeyboardShortcut) -> String {
    let m = s.modifiers;
    let mut parts = Vec::new();
    if m.command || m.mac_cmd {
        parts.push("Cmd");
    }
    // On a Mac `command` already implies ⌘; `ctrl` is the Control key.
    if m.ctrl {
        parts.push("Ctrl");
    }
    if m.alt {
        parts.push("Alt");
    }
    if m.shift {
        parts.push("Shift");
    }
    parts.push(s.logical_key.name());
    parts.join("+")
}

#[test]
fn accelerators_are_spelled_for_muda() {
    use egui::{Key, KeyboardShortcut, Modifiers};
    assert_eq!(accelerator_text(&QUIT_KEY), "Cmd+Q");
    assert_eq!(
        accelerator_text(&KeyboardShortcut::new(Modifiers::COMMAND, Key::Comma)),
        "Cmd+Comma"
    );
    assert_eq!(
        accelerator_text(&KeyboardShortcut::new(
            Modifiers::COMMAND | Modifiers::SHIFT,
            Key::R
        )),
        "Cmd+Shift+R"
    );
}

#[cfg(target_os = "macos")]
pub use native::Native;
#[cfg(target_os = "macos")]
pub(crate) use native::route;

#[cfg(target_os = "macos")]
mod native {
    use super::{Menu, MenuItem, QUIT_KEY, accelerator_text};
    use std::sync::Mutex;
    use tray_icon::menu::accelerator::Accelerator;
    use tray_icon::menu::{
        self as muda, AboutMetadata, CheckMenuItem, PredefinedMenuItem, Submenu,
    };

    /// Ids of menu-bar items start with this, so the one muda handler can tell them from the tray's.
    const PREFIX: &str = "menu:";

    /// Menu-bar clicks, queued by the muda handler (which runs outside the frame) until `clicked`.
    static CLICKED: Mutex<Vec<String>> = Mutex::new(Vec::new());

    /// For the app's one muda event handler: queues the click when `id` is a menu-bar item and
    /// says so; the caller wakes the window.
    pub(crate) fn route(id: &str) -> bool {
        let Some(id) = id.strip_prefix(PREFIX) else {
            return false;
        };
        if let Ok(mut q) = CLICKED.lock() {
            q.push(id.to_string());
        }
        true
    }

    /// The macOS menu bar (NSApp main menu). Main thread only, once the event loop runs.
    #[derive(Default)]
    pub struct Native {
        shown: Option<Vec<Menu>>,
        bar: Option<muda::Menu>,
    }

    impl Native {
        pub fn new() -> Self {
            Self::default()
        }

        /// Builds or rebuilds the menu bar, only when `menus` differs from what was last set.
        pub fn set(&mut self, app_name: &str, menus: &[Menu]) {
            if self.shown.as_deref() == Some(menus) {
                return;
            }
            // A build that failed isn't retried every frame; the previous bar stays.
            self.shown = Some(menus.to_vec());
            if let Ok(bar) = build(app_name, menus) {
                bar.init_for_nsapp();
                self.bar = Some(bar);
            }
        }

        /// Ids clicked since the last call.
        pub fn clicked(&mut self) -> Vec<String> {
            let ids = CLICKED
                .lock()
                .map(|mut q| std::mem::take(&mut *q))
                .unwrap_or_default();
            // AppKit flips the tick of a clicked item by itself; rebuild so the bar shows the
            // app's state again, also when the click changed nothing.
            if !ids.is_empty() {
                self.shown = None;
            }
            ids
        }
    }

    impl Drop for Native {
        fn drop(&mut self) {
            // NSApp keeps the menu until the process ends; muda must not tear down its items.
            std::mem::forget(self.bar.take());
        }
    }

    fn build(app_name: &str, menus: &[Menu]) -> muda::Result<muda::Menu> {
        let (mut own, rest) = match menus.split_first() {
            Some((first, rest)) if first.title == app_name => (first.items.clone(), rest),
            _ => (Vec::new(), menus),
        };
        // The app's own Quit (it may have to do more than terminate) goes where Quit belongs.
        let quit = own
            .iter()
            .position(
                |i| matches!(i, MenuItem::Action { shortcut, .. } if *shortcut == Some(QUIT_KEY)),
            )
            .map(|i| own.remove(i));
        while own.last() == Some(&MenuItem::Separator) {
            own.pop();
        }
        let sep = PredefinedMenuItem::separator;
        let about = AboutMetadata {
            version: Some(env!("CARGO_PKG_VERSION").into()),
            ..Default::default()
        };
        let app = Submenu::new(app_name, true);
        app.append_items(&[
            &PredefinedMenuItem::about(Some(&format!("About {app_name}")), Some(about)),
            &sep(),
        ])?;
        if !own.is_empty() {
            append(&app, &own, false)?;
            app.append(&sep())?;
        }
        app.append_items(&[
            &PredefinedMenuItem::services(None),
            &sep(),
            &PredefinedMenuItem::hide(None),
            &PredefinedMenuItem::hide_others(None),
            &PredefinedMenuItem::show_all(None),
            &sep(),
        ])?;
        match quit {
            Some(q) => append(&app, &[q], false)?,
            None => app.append(&PredefinedMenuItem::quit(None))?,
        }
        let bar = muda::Menu::new();
        bar.append(&app)?;
        for m in rest {
            let sub = Submenu::new(&m.title, true);
            append(&sub, &m.items, m.title == "Edit")?;
            bar.append(&sub)?;
        }
        if !rest.iter().any(|m| m.title == "Window") {
            let window = Submenu::new("Window", true);
            window.append_items(&[
                &PredefinedMenuItem::minimize(None),
                &PredefinedMenuItem::fullscreen(None),
            ])?;
            bar.append(&window)?;
        }
        Ok(bar)
    }

    /// `edit`: the standard items of an Edit menu become AppKit's own, so text fields keep working.
    fn append(to: &Submenu, items: &[MenuItem], edit: bool) -> muda::Result<()> {
        for item in items {
            match item {
                MenuItem::Action {
                    id,
                    label,
                    enabled,
                    checked,
                    shortcut,
                } => {
                    let standard = match label.as_str() {
                        _ if !edit => None,
                        "Undo" => Some(PredefinedMenuItem::undo(None)),
                        "Redo" => Some(PredefinedMenuItem::redo(None)),
                        "Cut" => Some(PredefinedMenuItem::cut(None)),
                        "Copy" => Some(PredefinedMenuItem::copy(None)),
                        "Paste" => Some(PredefinedMenuItem::paste(None)),
                        "Select All" => Some(PredefinedMenuItem::select_all(None)),
                        _ => None,
                    };
                    let id = format!("{PREFIX}{id}");
                    let key = shortcut.as_ref().and_then(accelerator);
                    match (standard, checked) {
                        (Some(item), _) => to.append(&item)?,
                        (None, Some(on)) => {
                            to.append(&CheckMenuItem::with_id(id, label, *enabled, *on, key))?;
                        }
                        (None, None) => {
                            to.append(&muda::MenuItem::with_id(id, label, *enabled, key))?;
                        }
                    }
                }
                MenuItem::Submenu(m) => {
                    let sub = Submenu::new(&m.title, true);
                    append(&sub, &m.items, false)?;
                    to.append(&sub)?;
                }
                MenuItem::Separator => to.append(&PredefinedMenuItem::separator())?,
            }
        }
        Ok(())
    }

    /// None for a key muda has no name for: the item is shown without a shortcut.
    fn accelerator(s: &eframe::egui::KeyboardShortcut) -> Option<Accelerator> {
        accelerator_text(s).parse().ok()
    }

    #[test]
    fn muda_reads_the_shortcuts_in_use() {
        use eframe::egui::{Key, KeyboardShortcut, Modifiers};
        assert!(accelerator(&QUIT_KEY).is_some());
        assert!(accelerator(&KeyboardShortcut::new(Modifiers::COMMAND, Key::Comma)).is_some());
        assert!(accelerator(&KeyboardShortcut::new(Modifiers::COMMAND, Key::R)).is_some());
    }

    #[test]
    fn only_menu_bar_ids_are_routed() {
        assert!(!route("quit"));
        assert!(!route("open"));
        assert!(route("menu:test.item"));
        assert!(
            Native::new().clicked().contains(&"test.item".to_string()),
            "a routed click is handed out once, without the prefix"
        );
    }
}
