use crate::Config;
use crate::menu::{self, Menu, MenuItem};
use crate::scan::{self, Row, Scratchpad};
use eframe::egui;
use rusqlite::Connection;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
#[cfg(any(windows, target_os = "macos"))]
use std::sync::mpsc::{Receiver, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const THEMES: [(&str, &str); 4] = [
    ("", "System"),
    ("dark", "Dark"),
    ("light", "Light"),
    ("hangar", "Hangar"),
];

const UNKNOWN_GIT: &str = "Git couldn't read this repo, often 'dubious ownership' (the folder belongs to another user). Run `git status` in it to see why.";

/// Table columns and what each means, shown when hovering the header (docs/reference/project-fields.md).
const COLUMNS: [(&str, &str); 14] = [
    (
        "Project",
        "Folder name; (missing) when the folder no longer exists.",
    ),
    ("Location", "The folder the project lives in."),
    (
        "Status",
        "active: a session ran in the last 14 days. idle: none since.\n\
         active / paused / archived set by you in the detail panel always win.",
    ),
    (
        "Git",
        "clean: has a remote, nothing changed, unpushed or stashed.\n\
         N changed: changed or untracked files.\n\
         N unpushed: commits on any local branch that no remote has.\n\
         N stashed: entries in git stash.\n\
         local only: a repo without an origin remote.\n\
         no git: not a git repo.\n\
         ?: git couldn't read the repo.\n\
         empty: the folder is gone.\n\
         Everything but clean, ? and empty is at risk.",
    ),
    (
        "Stack",
        "Languages and tools, from marker files in the project folder.",
    ),
    (
        "Clones",
        "Other projects that are checkouts of the same repo.",
    ),
    (
        "Size",
        "Disk used by the files in the project folder, node_modules and target included. Symlinks aren't followed.",
    ),
    ("Tags", "Your own labels, set in the detail panel."),
    (
        "Tools",
        "AI tools with sessions here: claude, codex, gemini, hermes.",
    ),
    ("Sessions", "Number of AI sessions."),
    (
        "Active",
        "Total active time; gaps over 15 minutes don't count.",
    ),
    ("7 days", "Active time today and the 6 days before (UTC)."),
    (
        "Last active (UTC)",
        "Time of the most recent session activity.",
    ),
    (
        "Description",
        "First paragraph of README.md, else CLAUDE.md, else AGENTS.md.",
    ),
];

/// Manual statuses; "" means derived from activity.
const STATUSES: [&str; 4] = ["", "active", "paused", "archived"];

/// Something Hangar asks a sibling app of the Patina suite to show.
pub enum Link {
    /// Disk usage of this folder (RustDU).
    DiskUsage(PathBuf),
    /// The processes running in or using this folder (Redline).
    Processes(PathBuf),
}

/// The Hangar window: its own in `run`, or a section of a host's window (`embedded`).
pub struct App {
    db: Connection,
    home: PathBuf,
    cfg: Config,
    cfg_path: PathBuf,
    rows: Vec<Row>,
    /// Claude Code scratchpads per project path, shown as sub-rows of expanded projects.
    scratch: HashMap<String, Vec<Scratchpad>>,
    expanded: HashSet<String>,
    filter: String,
    at_risk_only: bool,
    selected: Option<Row>,
    /// The selected project's sessions that can be reopened; read when it's selected.
    resumable: Vec<scan::Resumable>,
    full_text: String,
    message: String,
    show_clean: bool,
    log_days: u64,
    old_logs: Option<(Vec<PathBuf>, u64)>,
    confirm_name: String,
    /// Hide or Forget waiting for the user's yes, with the project it was asked for.
    confirm: Option<(Action, Row)>,
    /// Open the Clean section of the detail panel on the next frame, its name field focused.
    open_clean: bool,
    /// Folder typed under Clean → Move into; kept between projects so several can go to one place.
    move_to: String,
    /// Copy of the config being edited in Settings; None when the window is closed.
    settings: Option<Config>,
    data_dir: PathBuf,
    /// The running scan; one at a time, shared by launch, Rescan, Settings and the background timer.
    scan: Option<JoinHandle<Result<scan::Stats, String>>>,
    last_scan: Instant,
    /// "Check for updates" in Settings: the running check, then the latest version or why it failed.
    update_check: Option<JoinHandle<Result<String, String>>>,
    update: Option<Result<String, String>>,
    /// Started with --tray: background mode for this session even if the setting is off.
    tray_start: bool,
    hidden: bool,
    quitting: bool,
    #[cfg(any(windows, target_os = "macos"))]
    tray: Option<tray_icon::TrayIcon>,
    /// Clicks in the tray menu, on the tray icon and (macOS) in the app menu.
    #[cfg(any(windows, target_os = "macos"))]
    menu: (Sender<tray::Cmd>, Receiver<tray::Cmd>),
    /// Creating the tray icon failed once; don't retry every frame.
    #[cfg(any(windows, target_os = "macos"))]
    tray_failed: bool,
    /// Drawn inside a host's window: the host owns the window, its theme and the tray.
    embedded: bool,
    /// Requests for sibling apps, until the host takes them.
    links: Vec<Link>,
    /// Embedded only: why the data folder, config or database couldn't be opened. Nothing else is
    /// shown or run then, so a config.toml that didn't parse is never overwritten with defaults.
    failed: Option<String>,
}

enum Action {
    Save,
    Hide,
    Forget,
    TrashFolder,
    DeleteFolder,
    MoveFolder,
    /// Merge the selected (missing) project into this path.
    Merge(String),
}

/// Opens the Hangar window and returns when it closes. `tray_start` starts hidden in the tray.
pub fn run(
    data_dir: PathBuf,
    home: PathBuf,
    cfg: Config,
    cfg_path: PathBuf,
    tray_start: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let db = scan::open(&data_dir.join("hangar.db"))?;
    let mut app = App::new(db, data_dir, home, cfg, cfg_path);
    app.tray_start = tray_start;
    app.hidden = tray_start;
    // Show the last scan's rows at once; the launch scan runs in the background.
    app.reload();
    app.start_scan();
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1400.0, 800.0])
            .with_icon(
                eframe::icon_data::from_png_bytes(include_bytes!("../assets/hangar.png"))
                    .expect("bundled icon is a valid png"),
            ),
        ..Default::default()
    };
    eframe::run_native(
        "Hangar",
        opts,
        Box::new(|cc| {
            apply_theme(&cc.egui_ctx, &app.cfg.theme);
            #[cfg(any(windows, target_os = "macos"))]
            tray::listen(&cc.egui_ctx, app.menu.0.clone());
            Ok(Box::new(Standalone {
                app,
                #[cfg(target_os = "macos")]
                menu_bar: menu::Native::new(),
            }))
        }),
    )?;
    Ok(())
}

/// Hangar in its own window.
struct Standalone {
    app: App,
    /// On a Mac the menus live in the menu bar, not in the window.
    #[cfg(target_os = "macos")]
    menu_bar: menu::Native,
}

impl eframe::App for Standalone {
    // Runs before every frame and, while the window is hidden, on each requested repaint.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.app.logic(ctx, true);
        #[cfg(target_os = "macos")]
        {
            self.menu_bar.set("Hangar", &self.app.menus());
            for id in self.menu_bar.clicked() {
                // The menu bar stays reachable while the window is hidden in the tray; what an
                // item opens must be seen.
                if self.app.hidden && id != "hangar.quit" {
                    self.app.show(ctx);
                }
                self.app.menu_action(ctx, &id);
            }
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.app.ui(ui);
    }
}

impl App {
    fn new(
        db: Connection,
        data_dir: PathBuf,
        home: PathBuf,
        cfg: Config,
        cfg_path: PathBuf,
    ) -> Self {
        App {
            db,
            home,
            cfg,
            cfg_path,
            rows: Vec::new(),
            scratch: HashMap::new(),
            expanded: HashSet::new(),
            filter: String::new(),
            at_risk_only: false,
            selected: None,
            resumable: Vec::new(),
            full_text: String::new(),
            message: String::new(),
            show_clean: false,
            log_days: 90,
            old_logs: None,
            confirm_name: String::new(),
            confirm: None,
            open_clean: false,
            move_to: String::new(),
            settings: None,
            data_dir,
            scan: None,
            last_scan: Instant::now(),
            update_check: None,
            update: None,
            tray_start: false,
            hidden: false,
            quitting: false,
            #[cfg(any(windows, target_os = "macos"))]
            tray: None,
            #[cfg(any(windows, target_os = "macos"))]
            menu: std::sync::mpsc::channel(),
            #[cfg(any(windows, target_os = "macos"))]
            tray_failed: false,
            embedded: false,
            links: Vec::new(),
            failed: None,
        }
    }

    /// For use inside another window: no tray icon, no theme change on the shared context,
    /// no handling of the window's close button, and the link actions are shown.
    pub fn embedded(_ctx: &egui::Context) -> Self {
        // The same steps as the standalone start (src/main.rs), minus the single-window lock.
        let opened = (|| -> Result<_, Box<dyn std::error::Error>> {
            let home = std::env::home_dir().ok_or("no home directory")?;
            let dir = crate::data_dir(&home);
            std::fs::create_dir_all(&dir)?;
            crate::lock_down(&dir)?;
            let cfg_path = dir.join("config.toml");
            let cfg = crate::load_config(&cfg_path)?;
            let db = scan::open(&dir.join("hangar.db"))?;
            Ok(App::new(db, dir, home, cfg, cfg_path))
        })();
        let mut app = match opened {
            Ok(mut app) => {
                app.reload();
                app.start_scan();
                app
            }
            Err(e) => {
                let db = Connection::open_in_memory().expect("SQLite opens an empty database");
                let cfg = toml::from_str("").expect("every config key has a default");
                let mut app = App::new(db, PathBuf::new(), PathBuf::new(), cfg, PathBuf::new());
                app.failed = Some(e.to_string());
                app
            }
        };
        app.embedded = true;
        app
    }

    /// Select the project this folder belongs to (the project whose path equals it or is
    /// its nearest ancestor). If none is known, put the folder's name in the search box.
    pub fn open_project(&mut self, folder: &Path) {
        // Project paths are stored normalized; a host may hand over another spelling.
        let folder = PathBuf::from(scan::normalize(&folder.to_string_lossy()));
        let path = owner(self.rows.iter().map(|r| r.path.as_str()), &folder).map(String::from);
        match self.rows.iter().find(|r| Some(&r.path) == path.as_ref()) {
            Some(row) => {
                // A search left by an earlier call would hide the row.
                self.filter.clear();
                self.select(row.clone());
            }
            None => {
                self.filter = folder
                    .file_name()
                    .map_or(String::new(), |n| n.to_string_lossy().into_owned());
            }
        }
    }

    /// The menus for the state the app is in now. Cheap: called every frame.
    pub fn menus(&self) -> Vec<Menu> {
        if self.failed.is_some() {
            return Vec::new();
        }
        let action = |id: &str, label: &str| MenuItem::Action {
            id: id.into(),
            label: label.into(),
            enabled: true,
            checked: None,
            shortcut: None,
        };
        let mut hangar = vec![MenuItem::Action {
            id: "hangar.settings".into(),
            label: "Settings…".into(),
            enabled: true,
            checked: None,
            shortcut: Some(SETTINGS_KEY),
        }];
        // Embedded, the host owns updates (this one looks at Hangar's own releases), the theme
        // and the window.
        if !self.embedded {
            hangar.push(action("hangar.check_updates", "Check for updates"));
        }
        hangar.push(action("hangar.clean_up", "Clean up…"));
        let project = Menu {
            title: "Project".into(),
            items: self.project_entries(self.selected.as_ref()),
        };
        if self.embedded {
            return vec![
                Menu {
                    title: "Hangar".into(),
                    items: hangar,
                },
                project,
            ];
        }
        hangar.push(MenuItem::Separator);
        hangar.push(MenuItem::Action {
            id: "hangar.quit".into(),
            label: "Quit Hangar".into(),
            enabled: true,
            checked: None,
            // ⌘Q is the Mac's; elsewhere Hangar has no quit key.
            shortcut: cfg!(target_os = "macos").then_some(menu::QUIT_KEY),
        });
        let themes = THEMES
            .iter()
            .map(|(key, label)| MenuItem::Action {
                id: format!("view.theme.{}", theme_slug(key)),
                label: (*label).into(),
                enabled: true,
                checked: Some(self.cfg.theme == *key),
                shortcut: None,
            })
            .collect();
        vec![
            Menu {
                title: "Hangar".into(),
                items: hangar,
            },
            Menu {
                title: "View".into(),
                items: vec![MenuItem::Submenu(Menu {
                    title: "Theme".into(),
                    items: themes,
                })],
            },
            project,
        ]
    }

    /// The actions for one project, greyed out without one. The Project menu shows them for the
    /// selected project and the right-click menu for the row clicked: one list, so they can't
    /// differ. The detail panel draws its Open and Inspect buttons from it too.
    fn project_entries(&self, row: Option<&Row>) -> Vec<MenuItem> {
        let action = MenuItem::action;
        let has = |f: &dyn Fn(&Row) -> bool| row.is_some_and(f);
        // While a scan writes, edits wait (SQLite has one writer), as in the detail panel.
        let writable = !self.scanning();
        let mut groups = vec![vec![
            action("project.open_folder", "Open folder").enabled(has(&|r| !r.missing)),
            action("project.open_origin", "Open origin")
                .enabled(has(&|r| browser_url(&r.origin).is_some())),
            action("project.copy_path", "Copy path").enabled(row.is_some()),
        ]];
        if self.embedded {
            groups.push(vec![
                action("project.rustdu", "Inspect in RustDU").enabled(has(&|r| !r.missing)),
                action("project.redline", "Inspect in Redline").enabled(has(&|r| !r.missing)),
            ]);
        }
        // Sessions and move targets only exist for some projects, as in the detail panel.
        let mut more = Vec::new();
        let selected =
            row.is_some_and(|r| self.selected.as_ref().is_some_and(|s| s.path == r.path));
        if selected && !self.resumable.is_empty() {
            more.push(MenuItem::Submenu(Menu {
                title: "Resume a session".into(),
                items: self
                    .resumable
                    .iter()
                    .enumerate()
                    .map(|(i, s)| action(&format!("project.resume.{i}"), &resume_label(s)))
                    .collect(),
            }));
        }
        if let Some(r) = row {
            for (i, t) in self.move_targets(r).iter().enumerate() {
                more.push(
                    action(
                        &format!("project.merge.{i}"),
                        &format!("Merge into {}", t.path),
                    )
                    .enabled(writable),
                );
            }
        }
        groups.push(more);
        groups.push(vec![
            action("project.hide", "Hide from Hangar…").enabled(row.is_some() && writable),
            action("project.forget", "Forget…").enabled(has(&|r| r.missing) && writable),
        ]);
        // These open the Clean section, where the project's name has to be typed first.
        let deletable = writable
            && has(&|r| {
                scan::delete_guard(&r.path, &self.home, &self.cfg.roots, &self.data_dir).is_none()
            });
        groups.push(vec![
            action("project.trash", "Move folder to Recycle Bin / Trash…").enabled(deletable),
            action("project.delete", "Delete permanently…").enabled(deletable),
            action("project.move", "Move folder…").enabled(deletable),
        ]);
        let mut entries = Vec::new();
        for group in groups.into_iter().filter(|g| !g.is_empty()) {
            if !entries.is_empty() {
                entries.push(MenuItem::Separator);
            }
            entries.extend(group);
        }
        entries
    }

    /// Where a missing project may have moved: a project with the same repo or, without git,
    /// the same folder name. Empty for a project whose folder is there.
    fn move_targets(&self, sel: &Row) -> Vec<&Row> {
        if !sel.missing {
            return vec![];
        }
        let key = scan::origin_key(&sel.origin);
        self.rows
            .iter()
            .filter(|r| !r.missing && r.path != sel.path)
            .filter(|r| match &key {
                Some(k) => scan::origin_key(&r.origin).as_ref() == Some(k),
                None => r.name == sel.name,
            })
            .collect()
    }

    /// Does what a Project entry does, for the selected project.
    fn project_action(&mut self, ctx: &egui::Context, cmd: ProjectCmd) {
        let Some(sel) = self.selected.clone() else {
            return;
        };
        match cmd {
            ProjectCmd::OpenFolder => open(&sel.path),
            ProjectCmd::OpenOrigin => {
                if let Some(url) = browser_url(&sel.origin) {
                    ctx.open_url(egui::OpenUrl::new_tab(url));
                }
            }
            ProjectCmd::CopyPath => ctx.copy_text(sel.path.clone()),
            // `missing` dates from the last scan; the folder can be gone since.
            ProjectCmd::RustDu if self.embedded && is_folder(&sel.path) => {
                self.links.push(Link::DiskUsage(PathBuf::from(&sel.path)));
            }
            ProjectCmd::Redline if self.embedded && is_folder(&sel.path) => {
                self.links.push(Link::Processes(PathBuf::from(&sel.path)));
            }
            ProjectCmd::RustDu | ProjectCmd::Redline => {}
            ProjectCmd::Resume(i) => {
                if let Some(s) = self.resumable.get(i) {
                    self.message = match resume(s, &self.cfg.terminal) {
                        Ok(()) => format!("resuming {} session {}", tool_name(s), s.session),
                        Err(e) => format!("resume failed: {e}"),
                    };
                }
            }
            _ if self.scanning() => {}
            ProjectCmd::Merge(i) => {
                let to = self.move_targets(&sel).get(i).map(|t| t.path.clone());
                if let Some(to) = to {
                    self.apply(Action::Merge(to));
                }
            }
            ProjectCmd::Hide => self.confirm = Some((Action::Hide, sel.clone())),
            ProjectCmd::Forget if sel.missing => self.confirm = Some((Action::Forget, sel.clone())),
            ProjectCmd::Forget => {}
            ProjectCmd::Folder => self.open_clean = true,
        }
    }

    /// Does what the item with this id does. Unknown ids are ignored.
    pub fn menu_action(&mut self, ctx: &egui::Context, id: &str) {
        if self.failed.is_some() {
            return;
        }
        match menu_cmd(id) {
            Some(MenuCmd::Settings) => self.open_settings(),
            Some(MenuCmd::CheckUpdates) => {
                self.open_settings();
                self.check_updates();
            }
            Some(MenuCmd::CleanUp) => self.show_clean = true,
            Some(MenuCmd::Project(cmd)) => self.project_action(ctx, cmd),
            // Not on a host's window or its shared context, whatever id it sends.
            Some(MenuCmd::Quit | MenuCmd::Theme(_)) if self.embedded => {}
            Some(MenuCmd::Quit) => self.quit(ctx),
            Some(MenuCmd::Theme(key)) => {
                self.cfg.theme = key.to_string();
                apply_theme(ctx, key);
                if let Err(e) = crate::save_config(&self.cfg_path, &self.cfg) {
                    self.message = format!("theme not saved: {e}");
                }
            }
            None => {}
        }
    }

    /// The requests for sibling apps raised since the last call.
    pub fn take_links(&mut self) -> Vec<Link> {
        std::mem::take(&mut self.links)
    }

    // Rows are loaded on launch/rescan/save only; egui repaints often and the list query isn't free.
    fn reload(&mut self) {
        match scan::list(&self.db, &self.cfg.excludes) {
            Ok(rows) => self.rows = rows,
            Err(e) => self.message = format!("load failed: {e}"),
        }
        self.scratch = scan::scratchpads(&self.db, &std::env::temp_dir());
        // A rescan adds sessions, Clean trashes their logs.
        if let Some(sel) = &self.selected {
            self.resumable = scan::resumable(&self.db, &sel.path, 5);
        }
    }

    /// Asks before Hide and Forget, wherever they were chosen: neither touches the folder, but
    /// both take the project out of Hangar, Forget with its history.
    fn confirm_dialog(&mut self, ctx: &egui::Context) {
        let Some((action, row)) = &self.confirm else {
            return;
        };
        let forget = matches!(action, Action::Forget);
        let (mut go, mut cancel) = (false, false);
        let modal = egui::Modal::new(egui::Id::unique("hangar confirm")).show(ctx, |ui| {
            ui.set_width(440.0);
            let verb = if forget { "Forget" } else { "Hide" };
            ui.heading(if forget {
                format!("Forget {}?", row.name)
            } else {
                format!("Hide {} from Hangar?", row.name)
            });
            ui.weak(&row.path);
            ui.label(if forget {
                "Removes this project and its session history from Hangar; its folder is already gone. If the folder comes back or a new session runs there, the project reappears on the next scan, without the history it had."
            } else {
                "Adds its path to the excludes in config.toml, so Hangar no longer lists or scans it. The folder is not touched; remove the path from the excludes in Settings to bring it back."
            });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Cancel").clicked() {
                    cancel = true;
                }
                if ui.button(verb).clicked() {
                    go = true;
                }
            });
        });
        if modal.should_close() {
            cancel = true;
        }
        if go {
            if let Some((action, row)) = self.confirm.take() {
                // It acts on the project it was asked for, whatever is selected by now.
                self.select(row);
                self.apply(action);
            }
        } else if cancel {
            self.confirm = None;
        }
    }

    fn select(&mut self, row: Row) {
        self.full_text = scan::description_file(Path::new(&row.path))
            .and_then(|f| std::fs::read_to_string(f).ok())
            .unwrap_or_else(|| "(no README.md, CLAUDE.md or AGENTS.md)".into());
        self.confirm_name.clear();
        self.resumable = scan::resumable(&self.db, &row.path, 5);
        self.selected = Some(row);
    }

    fn apply(&mut self, action: Action) {
        let Some(sel) = self.selected.clone() else {
            return;
        };
        let permanent = matches!(action, Action::DeleteFolder);
        self.message = match action {
            Action::Save => match scan::save_manual(&self.db, &sel) {
                Ok(()) => "saved".into(),
                Err(e) => format!("save failed: {e}"),
            },
            Action::Hide => {
                self.cfg.excludes.push(sel.path.clone());
                // An open Settings window saves its copy later; it must not bring the project back.
                if let Some(draft) = self.settings.as_mut() {
                    draft.excludes.push(sel.path.clone());
                }
                self.selected = None;
                match crate::save_config(&self.cfg_path, &self.cfg) {
                    Ok(()) => format!("hidden {} (added to excludes)", sel.path),
                    Err(e) => format!("hidden for now, config save failed: {e}"),
                }
            }
            Action::Forget => {
                self.selected = None;
                match scan::forget(&mut self.db, std::slice::from_ref(&sel.path)) {
                    Ok(_) => format!("forgot {}", sel.path),
                    Err(e) => format!("forget failed: {e}"),
                }
            }
            Action::TrashFolder | Action::DeleteFolder => {
                let (home, roots, data) = (&self.home, &self.cfg.roots, &self.data_dir);
                let done = if permanent {
                    scan::delete_folder(&sel.path, home, roots, data)
                } else {
                    scan::trash_folder(&sel.path, home, roots, data)
                };
                match done {
                    Ok(()) => {
                        self.selected = None;
                        let _ = self.db.execute(
                            "UPDATE projects SET missing = 1 WHERE path = ?1",
                            [&sel.path],
                        );
                        if permanent {
                            format!("deleted {}", sel.path)
                        } else {
                            format!("moved {} to the Recycle Bin / Trash", sel.path)
                        }
                    }
                    Err(e) => format!("delete failed: {e}"),
                }
            }
            Action::MoveFolder => {
                let (home, roots, data) = (&self.home, &self.cfg.roots, &self.data_dir);
                match scan::move_folder(&mut self.db, &sel.path, &self.move_to, home, roots, data) {
                    Ok(to) => {
                        self.selected = None;
                        // Size, git facts and stack of the new path come from a scan.
                        self.start_scan();
                        format!("moved {} to {to}", sel.path)
                    }
                    Err(e) => format!("move failed: {e}"),
                }
            }
            Action::Merge(to) => match scan::merge(&mut self.db, &sel.path, &to) {
                Ok(()) => {
                    self.selected = None;
                    format!("merged {} into {to}", sel.path)
                }
                Err(e) => format!("merge failed: {e}"),
            },
        };
        self.reload();
    }

    /// Scan on a background thread with its own connection; the window keeps responding.
    fn start_scan(&mut self) {
        if self.scanning() {
            return;
        }
        let db_path = self.data_dir.join("hangar.db");
        let (home, roots, excludes) = (
            self.home.clone(),
            self.cfg.roots.clone(),
            self.cfg.excludes.clone(),
        );
        self.scan = Some(std::thread::spawn(move || {
            let mut db = scan::open(&db_path).map_err(|e| e.to_string())?;
            scan::run(&mut db, &home, &scan::hermes_home(&home), &roots, &excludes)
                .map_err(|e| e.to_string())
        }));
        self.last_scan = Instant::now();
        self.message = "scanning...".into();
    }

    fn scanning(&self) -> bool {
        self.scan.is_some()
    }

    fn poll_scan(&mut self) {
        if !self.scan.as_ref().is_some_and(|h| h.is_finished()) {
            return;
        }
        let result = self
            .scan
            .take()
            .expect("checked above")
            .join()
            .unwrap_or_else(|_| Err("scan crashed".into()));
        self.message = match result {
            Ok(s) => format!("imported {} log files, {} projects", s.files, s.projects),
            Err(e) => format!("scan failed: {e}"),
        };
        self.reload();
    }

    /// Keep running when the window closes, and rescan on a timer.
    fn background(&self) -> bool {
        self.cfg.background || self.cfg.autostart || self.tray_start
    }

    /// Hiding the window is only safe with a tray icon to bring it back (none on Linux, or if it failed).
    fn has_tray(&self) -> bool {
        #[cfg(any(windows, target_os = "macos"))]
        return self.tray.is_some();
        #[cfg(not(any(windows, target_os = "macos")))]
        false
    }

    fn show(&mut self, ctx: &egui::Context) {
        self.hidden = false;
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }

    /// Hide to the tray instead of closing, and stay hidden after a --tray start.
    fn window_visibility(&mut self, ctx: &egui::Context) {
        if self.hidden && !self.has_tray() {
            self.hidden = false;
        }
        if self.hidden {
            // --tray start, or still hidden after closing: keep the window out of sight.
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        }
        if ctx.input(|i| i.viewport().close_requested()) && self.has_tray() && !self.quitting {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            self.hidden = true;
            self.message = "Hangar keeps running in the tray".into();
        }
    }

    fn open_settings(&mut self) {
        if self.settings.is_none() {
            self.settings = Some(self.cfg.clone());
        }
    }

    fn check_updates(&mut self) {
        if self.update_check.is_none() {
            self.update = None;
            self.update_check = Some(std::thread::spawn(latest_release));
        }
    }

    /// Really quit, also in background mode (closing the window would only hide it).
    fn quit(&mut self, ctx: &egui::Context) {
        self.quitting = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    fn settings_window(&mut self, ctx: &egui::Context) {
        let scanning = self.scanning();
        let (embedded, background) = (self.embedded, self.background());
        let Some(draft) = self.settings.as_mut() else {
            return;
        };
        let (mut save, mut cancel, mut check) = (false, false, false);
        let (checking, update) = (self.update_check.is_some(), &self.update);
        let mut open = true;
        egui::Window::new("Settings")
            .id(egui::Id::unique("hangar settings"))
            .open(&mut open)
            .resizable(false)
            .min_width(600.0)
            .enabled(!scanning)
            .show(ctx, |ui| {
                ui.strong("Project folders");
                ui.weak("Scanned 4 levels deep for git repos, next to the Claude Code and Codex logs.");
                edit_list(ui, &mut draft.roots, true);
                ui.separator();
                ui.strong("Hidden paths");
                ui.weak("Whole folder names (Temp) or full paths. \"Hide from Hangar\" adds to this list.");
                edit_list(ui, &mut draft.excludes, false);
                ui.separator();
                // The tray and the login entry belong to the standalone app: in a host they'd
                // register the host's exe. The timer only runs in background mode.
                if !embedded {
                    ui.strong("Background");
                    ui.checkbox(&mut draft.background, "Keep running in the tray when the window is closed");
                    ui.checkbox(&mut draft.autostart, "Start Hangar in the tray when I log in");
                }
                if !embedded || background {
                    ui.horizontal(|ui| {
                        ui.label("Rescan in the background every");
                        ui.add(egui::DragValue::new(&mut draft.scan_minutes).range(1..=1440));
                        ui.label("minutes");
                    });
                    ui.separator();
                }
                ui.strong("Terminal");
                ui.weak("Opens Resume a session; the tool's command is added at the end, e.g. wt -d . cmd /k. Empty: cmd on Windows, Terminal on macOS.");
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut draft.terminal).desired_width(400.0));
                    if let Some(program) = draft.terminal.split_whitespace().next()
                        && !on_path(program)
                    {
                        ui.colored_label(ui.visuals().warn_fg_color, "not found in PATH");
                    }
                });
                ui.separator();
                ui.horizontal(|ui| {
                    save = ui.button("Save and rescan").clicked();
                    cancel = ui.button("Cancel").clicked();
                });
                ui.separator();
                ui.horizontal(|ui| {
                    ui.weak(format!("Hangar {VERSION}"));
                    // Hangar's own releases say nothing about the host's.
                    if embedded {
                        return;
                    }
                    if checking {
                        ui.spinner();
                    } else if ui.button("Check for updates").clicked() {
                        check = true;
                    }
                    match update {
                        Some(Ok(v)) if newer(v, VERSION) => {
                            ui.hyperlink_to(format!("Hangar {v} is available"), RELEASES_URL);
                        }
                        Some(Ok(_)) => {
                            ui.label("You have the latest version");
                        }
                        Some(Err(e)) => {
                            ui.label(format!("Couldn't check: {e}"));
                        }
                        None => {}
                    }
                });
            });
        if check {
            self.check_updates();
        }
        if save {
            let mut cfg = self.settings.take().expect("settings open");
            for list in [&mut cfg.roots, &mut cfg.excludes] {
                list.iter_mut().for_each(|s| *s = s.trim().to_string());
                list.retain(|s| !s.is_empty());
            }
            // Starting at login only makes sense in the tray.
            cfg.background |= cfg.autostart;
            // The theme is picked outside Settings; keep a change made while this window was open.
            cfg.theme.clone_from(&self.cfg.theme);
            // Register first, so the saved setting never claims a login start that isn't there.
            if cfg.autostart != self.cfg.autostart
                && let Err(e) = crate::set_autostart(cfg.autostart)
            {
                self.message = format!("start at login not changed: {e}");
                cfg.autostart = self.cfg.autostart;
            }
            self.cfg = cfg;
            if let Err(e) = crate::save_config(&self.cfg_path, &self.cfg) {
                self.message = format!("settings not saved: {e}");
                return;
            }
            self.start_scan();
        } else if cancel || !open {
            self.settings = None;
        }
    }

    fn clean_window(&mut self, ctx: &egui::Context) {
        let mut open = self.show_clean;
        let missing = self.rows.iter().filter(|r| r.missing).count();
        egui::Window::new("Clean up")
            .id(egui::Id::unique("hangar clean up"))
            .open(&mut open)
            .resizable(false)
            .enabled(!self.scanning())
            .show(ctx, |ui| {
                ui.strong("Missing projects");
                ui.label(format!(
                    "{missing} projects whose folder is gone. Forgetting removes them and their history from Hangar."
                ));
                if ui
                    .add_enabled(missing > 0, egui::Button::new("Forget all missing"))
                    .clicked()
                {
                    // Exactly the rows counted above; hidden (excluded) projects stay.
                    let paths: Vec<String> = self
                        .rows
                        .iter()
                        .filter(|r| r.missing)
                        .map(|r| r.path.clone())
                        .collect();
                    self.message = match scan::forget(&mut self.db, &paths) {
                        Ok(n) => format!("forgot {n} missing projects"),
                        Err(e) => format!("forget failed: {e}"),
                    };
                    self.selected = None;
                    self.reload();
                }

                ui.separator();
                ui.strong("Old AI session logs");
                ui.horizontal(|ui| {
                    ui.label("Not touched for");
                    if ui
                        .add(egui::DragValue::new(&mut self.log_days).range(7..=3650))
                        .changed()
                    {
                        self.old_logs = None;
                    }
                    ui.label("days");
                    if ui.button("Find").clicked() {
                        self.old_logs = Some(scan::old_logs(
                            &self.home,
                            &scan::hermes_home(&self.home),
                            self.log_days,
                        ));
                    }
                });
                if let Some((files, size)) = &self.old_logs {
                    ui.label(format!(
                        "{} AI session log files, {:.1} MB. Hangar keeps their imported history.",
                        files.len(),
                        *size as f64 / 1e6
                    ));
                    let label = format!("Move {} files to the Recycle Bin / Trash", files.len());
                    if ui
                        .add_enabled(!files.is_empty(), egui::Button::new(label))
                        .clicked()
                    {
                        self.message = match scan::trash_logs(files, self.log_days) {
                            Ok(n) => format!("moved {n} log files to the Recycle Bin / Trash"),
                            Err(e) => format!("trash failed: {e}"),
                        };
                        self.old_logs = None;
                    }
                }
            });
        self.show_clean = open;
    }
}

impl App {
    /// The selected project: facts, manual fields and clean-up actions. Returns the action clicked,
    /// a clone clicked (to select it) and the Project entry clicked.
    fn detail_panel(
        &mut self,
        ui: &mut egui::Ui,
        scanning: bool,
    ) -> (Option<Action>, Option<Row>, Option<String>) {
        let (mut action, mut clicked, mut entry) = (None, None, None);
        let Some(current) = self.selected.clone() else {
            return (None, None, None);
        };
        let entries = self.project_entries(Some(&current));
        let move_targets: Vec<String> = self
            .move_targets(&current)
            .iter()
            .map(|r| r.path.clone())
            .collect();
        let open_clean = std::mem::take(&mut self.open_clean);
        let Some(sel) = self.selected.as_mut() else {
            return (None, None, None);
        };
        let guard = scan::delete_guard(&sel.path, &self.home, &self.cfg.roots, &self.data_dir);
        let key = scan::origin_key(&sel.origin);
        let clones: Vec<&Row> = self
            .rows
            .iter()
            .filter(|r| r.path != sel.path && key.is_some() && scan::origin_key(&r.origin) == key)
            .collect();
        egui::Panel::right("detail")
            .resizable(true)
            .default_size(450.0)
            .show(ui, |ui| {
                // While a scan writes, edits wait: SQLite has one writer.
                ui.add_enabled_ui(!scanning, |ui| {
                ui.heading(&sel.name);
                ui.label(&sel.path);
                ui.label(&sel.origin);
                ui.label(format!(
                    "{} sessions ({}), first seen {}",
                    sel.sessions,
                    sel.tools,
                    sel.first_seen.get(..10).unwrap_or("")
                ));
                let git = scan::git_label(sel);
                let last = sel.git_last_commit.as_deref().and_then(|t| t.get(..10));
                let git_line = match last {
                    Some(d) => format!("Git: {git}, last commit {d}"),
                    None => format!("Git: {git}"),
                };
                if sel.at_risk {
                    ui.colored_label(ui.visuals().warn_fg_color, format!("{git_line} (at risk)"));
                } else {
                    ui.label(git_line);
                }
                if !sel.stack.is_empty() {
                    ui.label(format!("Stack: {}", sel.stack));
                }
                if !clones.is_empty() {
                    ui.collapsing(format!("Other clones ({})", clones.len()), |ui| {
                        for c in &clones {
                            if ui.link(&c.path).clicked() {
                                clicked = Some((*c).clone());
                            }
                        }
                    });
                }
                if sel.missing {
                    ui.separator();
                    if move_targets.is_empty() {
                        ui.weak("Folder is gone. No project with the same repo or name found to merge into.");
                    } else {
                        ui.label("Folder is gone. If it moved, merge its history into the new location:");
                        for t in &move_targets {
                            if ui
                                .button(format!("Merge into {t}"))
                                .on_hover_text("Moves sessions, fills empty tags/status/notes, and maps the old path to this one")
                                .clicked()
                            {
                                action = Some(Action::Merge(t.clone()));
                            }
                        }
                    }
                }
                for ids in DETAIL_BUTTONS {
                    if let Some(id) = buttons(ui, &entries, ids) {
                        entry = Some(id);
                    }
                }
                if !self.resumable.is_empty() {
                    ui.collapsing("Resume a session", |ui| {
                        for s in &self.resumable {
                            let tool = tool_name(s);
                            if ui
                                .button(resume_label(s))
                                .on_hover_text(format!("Opens a terminal in {}", s.cwd))
                                .clicked()
                            {
                                self.message = match resume(s, &self.cfg.terminal) {
                                    Ok(()) => format!("resuming {tool} session {}", s.session),
                                    Err(e) => format!("resume failed: {e}"),
                                };
                            }
                        }
                    });
                }
                ui.separator();
                egui::Grid::new("manual").num_columns(2).show(ui, |ui| {
                    ui.label("Tags");
                    ui.text_edit_singleline(&mut sel.tags);
                    ui.end_row();
                    ui.label("Status");
                    let auto = format!("auto ({})", sel.shown_status);
                    let shown = |s: &str| if s.is_empty() { auto.clone() } else { s.into() };
                    egui::ComboBox::from_id_salt("status")
                        .selected_text(shown(&sel.status))
                        .show_ui(ui, |ui| {
                            for s in STATUSES {
                                ui.selectable_value(&mut sel.status, s.to_string(), shown(s));
                            }
                        });
                    ui.end_row();
                    ui.label("Notes");
                    ui.text_edit_multiline(&mut sel.notes);
                    ui.end_row();
                });
                if ui.button("Save").clicked() {
                    action = Some(Action::Save);
                }

                // Opened by the folder entries of the Project menu: they ask here, by name.
                egui::CollapsingHeader::new("Clean")
                    .open(open_clean.then_some(true))
                    .show(ui, |ui| {
                    if ui
                        .button("Hide from Hangar…")
                        .on_hover_text("Adds this path to excludes in config.toml")
                        .clicked()
                    {
                        action = Some(Action::Hide);
                    }
                    if ui
                        .add_enabled(sel.missing, egui::Button::new("Forget…"))
                        .on_hover_text("Removes this project and its history from Hangar")
                        .on_disabled_hover_text(
                            "Only for missing projects; use Hide for existing ones",
                        )
                        .clicked()
                    {
                        action = Some(Action::Forget);
                    }
                    ui.separator();
                    match guard {
                        Some(why) => {
                            ui.weak(format!("Folder can't be deleted: {why}."));
                        }
                        None => {
                            if sel.at_risk {
                                ui.colored_label(
                                    ui.visuals().warn_fg_color,
                                    format!("This folder holds work that isn't pushed anywhere ({}).", scan::git_label(sel)),
                                );
                            }
                            let size = sel
                                .disk_bytes
                                .map_or(String::new(), |b| format!(" ({})", disk_size(b)));
                            ui.label(format!(
                                "Delete or move the folder{size}: type \"{}\" to confirm.",
                                sel.name
                            ));
                            let name = ui.text_edit_singleline(&mut self.confirm_name);
                            if open_clean {
                                name.request_focus();
                            }
                            let confirmed = self.confirm_name == sel.name;
                            if ui
                                .add_enabled(
                                    confirmed,
                                    egui::Button::new("Move folder to Recycle Bin / Trash"),
                                )
                                .clicked()
                            {
                                action = Some(Action::TrashFolder);
                            }
                            if ui
                                .add_enabled(confirmed, egui::Button::new("Delete permanently"))
                                .on_hover_text("Skips the Recycle Bin / Trash: this can't be undone")
                                .clicked()
                            {
                                action = Some(Action::DeleteFolder);
                            }
                            ui.horizontal(|ui| {
                                ui.label("Move into folder");
                                ui.text_edit_singleline(&mut self.move_to);
                            });
                            if ui
                                .add_enabled(
                                    confirmed && !self.move_to.trim().is_empty(),
                                    egui::Button::new("Move folder"),
                                )
                                .on_hover_text("Same drive or volume only; sessions and notes follow")
                                .clicked()
                            {
                                action = Some(Action::MoveFolder);
                            }
                        }
                    }
                });

                ui.separator();
                egui::ScrollArea::vertical().show(ui, |ui| ui.monospace(&self.full_text));
                });
            });
        (action, clicked, entry)
    }
}

impl App {
    /// Background work for every frame (scan results, timers). Keyboard shortcuts are only
    /// handled when `active` (the section is the one on screen).
    pub fn logic(&mut self, ctx: &egui::Context, active: bool) {
        if self.failed.is_some() {
            return;
        }
        self.poll_scan();
        if self.update_check.as_ref().is_some_and(|h| h.is_finished()) {
            let h = self.update_check.take().expect("checked above");
            self.update = Some(h.join().unwrap_or_else(|_| Err("check crashed".into())));
        }
        let background = self.background();
        #[cfg(any(windows, target_os = "macos"))]
        if !self.embedded {
            if background && self.tray.is_none() && !self.tray_failed {
                self.tray = tray::create(ctx, self.menu.0.clone());
                self.tray_failed = self.tray.is_none();
            } else if !background {
                self.tray = None;
                self.tray_failed = false;
            }
            let cmds: Vec<tray::Cmd> = self.menu.1.try_iter().collect();
            for cmd in cmds {
                match cmd {
                    tray::Cmd::Show => self.show(ctx),
                    tray::Cmd::Rescan => self.start_scan(),
                    tray::Cmd::Quit => self.quit(ctx),
                }
            }
        }
        // On macOS the menu bar usually takes ⌘, before egui sees it; when both see it, opening
        // Settings twice is opening it once.
        if active && ctx.input_mut(|i| i.consume_shortcut(&SETTINGS_KEY)) {
            self.open_settings();
        }
        if active && ctx.input_mut(|i| i.consume_shortcut(&RESCAN_KEY)) {
            self.start_scan();
        }
        // A second `hangar` start leaves this file and exits; bring this window forward instead.
        // Embedded, the file is for a standalone Hangar to find.
        let request = self.data_dir.join("show-request");
        if !self.embedded && request.exists() {
            let _ = std::fs::remove_file(&request);
            self.show(ctx);
        }
        if background && self.last_scan.elapsed() >= Duration::from_secs(self.cfg.scan_minutes * 60)
        {
            self.start_scan();
        }
        // Keep ticking even when idle: the show-request file and the scan timer are only seen on a frame.
        // Embedded, the host's window isn't woken every second for nothing: only while a thread
        // is running or the scan timer is on.
        if self.scanning() || (self.embedded && self.update_check.is_some()) {
            ctx.request_repaint_after(Duration::from_millis(250));
        } else if !self.embedded || background {
            ctx.request_repaint_after(Duration::from_secs(1));
        }
    }

    /// Draws the whole app into `ui`.
    pub fn ui(&mut self, ui: &mut egui::Ui) {
        if let Some(e) = &self.failed {
            egui::CentralPanel::default().show(ui, |ui| {
                ui.colored_label(
                    ui.visuals().error_fg_color,
                    format!("Hangar failed to start: {e}"),
                );
            });
            return;
        }
        let ctx = ui.ctx().clone();
        if !self.embedded {
            self.window_visibility(&ctx);
        }
        self.confirm_dialog(&ctx);
        let scanning = self.scanning();
        egui::Panel::top("top").show(ui, |ui| {
            // On a Mac the menus are in the menu bar; embedded, the host shows them.
            if !self.embedded
                && !cfg!(target_os = "macos")
                && let Some(id) = menu::show(ui, &self.menus())
            {
                self.menu_action(&ctx, &id);
            }
            ui.horizontal(|ui| {
                ui.label("Filter");
                ui.text_edit_singleline(&mut self.filter);
                ui.checkbox(&mut self.at_risk_only, "At risk only")
                    .on_hover_text("No git, no remote, uncommitted changes or unpushed commits");
                let rescan_key = ui.ctx().format_shortcut(&RESCAN_KEY);
                if ui
                    .add_enabled(
                        !scanning,
                        egui::Button::new("Rescan").shortcut_text(rescan_key),
                    )
                    .clicked()
                {
                    self.start_scan();
                }
                if scanning {
                    ui.spinner();
                }
                ui.label(format!("{} projects", self.rows.len()));
                ui.weak(&self.message);
            });
        });

        if self.show_clean {
            let ctx = ui.ctx().clone();
            self.clean_window(&ctx);
        }
        if self.settings.is_some() {
            let ctx = ui.ctx().clone();
            self.settings_window(&ctx);
        }

        let (action, mut clicked, entry) = self.detail_panel(ui, scanning);
        let mut toggle: Option<String> = None;
        match action {
            // The detail panel's Hide and Forget ask first, as the menus do.
            Some(a @ (Action::Hide | Action::Forget)) => {
                if let Some(sel) = self.selected.clone() {
                    self.confirm = Some((a, sel));
                }
            }
            Some(a) => self.apply(a),
            None => {}
        }
        if let Some(id) = entry {
            self.menu_action(&ctx, &id);
        }
        // A right-click menu entry: the row it was chosen on, and the entry's id.
        let mut chosen: Option<(Row, String)> = None;

        egui::CentralPanel::default().show(ui, |ui| {
            let f = self.filter.to_lowercase();
            egui::ScrollArea::both().show(ui, |ui| {
                egui::Grid::new("projects")
                    .striped(true)
                    .num_columns(13)
                    .show(ui, |ui| {
                        for (h, tip) in COLUMNS {
                            ui.strong(format!("{h} ℹ")).on_hover_text(tip);
                        }
                        ui.end_row();
                        let haystack = |r: &Row| {
                            format!(
                                "{} {} {} {} {} {}",
                                r.name, r.path, r.tags, r.shown_status, r.stack, r.description
                            )
                            .to_lowercase()
                        };
                        for r in self
                            .rows
                            .iter()
                            .filter(|r| !self.at_risk_only || r.at_risk)
                            .filter(|r| f.is_empty() || haystack(r).contains(&f))
                        {
                            let is_sel = self.selected.as_ref().is_some_and(|s| s.path == r.path);
                            let name = if r.missing {
                                format!("{} (missing)", r.name)
                            } else {
                                r.name.clone()
                            };
                            let pads = self.scratch.get(&r.path);
                            let open_now = self.expanded.contains(&r.path);
                            let name_cell = ui.horizontal(|ui| {
                                match pads {
                                    Some(p) => {
                                        let arrow = if open_now { "▾" } else { "▸" };
                                        if ui
                                            .small_button(arrow)
                                            .on_hover_text(format!(
                                                "{} Claude scratchpads",
                                                p.len()
                                            ))
                                            .clicked()
                                        {
                                            toggle = Some(r.path.clone());
                                        }
                                    }
                                    None => ui.add_space(ui.spacing().interact_size.y + 2.0),
                                }
                                ui.selectable_label(is_sel, name).on_hover_text(&r.path)
                            });
                            // Every cell is part of the row: a click on its text selects the row
                            // and a right-click opens the row's menu, rather than selecting text.
                            let cell = |ui: &mut egui::Ui, text: egui::RichText| {
                                ui.add(
                                    egui::Label::new(text)
                                        .selectable(false)
                                        .sense(egui::Sense::click()),
                                )
                            };
                            let warn = ui.visuals().warn_fg_color;
                            let mut row = name_cell.inner;
                            row = row.union(cell(
                                ui,
                                Path::new(&r.path)
                                    .parent()
                                    .map_or(String::new(), |p| p.display().to_string())
                                    .into(),
                            ));
                            // Derived statuses are dimmed so hand-set ones stand out.
                            row = row.union(if r.status.is_empty() {
                                cell(ui, egui::RichText::new(&r.shown_status).weak())
                            } else {
                                cell(ui, egui::RichText::new(&r.status))
                            });
                            let git = scan::git_label(r);
                            row = row.union(if r.at_risk {
                                cell(ui, egui::RichText::new(&git).color(warn))
                            } else if git == "?" {
                                cell(ui, egui::RichText::new(&git)).on_hover_text(UNKNOWN_GIT)
                            } else {
                                cell(ui, egui::RichText::new(&git))
                            });
                            let size = r.disk_bytes.map_or(String::new(), disk_size);
                            let clones = if r.clones > 0 {
                                r.clones.to_string()
                            } else {
                                String::new()
                            };
                            for text in [
                                r.stack.clone(),
                                clones,
                                size,
                                r.tags.clone(),
                                r.tools.clone(),
                                r.sessions.to_string(),
                                hours(r.active_secs),
                                hours(r.week_secs),
                                r.last_active.get(..16).unwrap_or("").replace('T', " "),
                                r.description.chars().take(120).collect::<String>(),
                            ] {
                                row = row.union(cell(ui, text.into()));
                            }
                            if row.clicked() || row.secondary_clicked() {
                                clicked = Some(r.clone());
                            }
                            // The right-click selects the row, the detail panel appears and the
                            // row's own id shifts; a menu keyed by it would never open.
                            egui::Popup::context_menu(&row)
                                .id(egui::Id::unique(("hangar row menu", &r.path)))
                                .show(|ui| {
                                    let entries = self.project_entries(Some(r));
                                    if let Some(id) = menu::items(ui, &entries) {
                                        chosen = Some((r.clone(), id));
                                    }
                                });
                            ui.end_row();
                            for p in pads.filter(|_| open_now).into_iter().flatten() {
                                let short = p.session.get(..8).unwrap_or(&p.session);
                                let path = p.path.display().to_string();
                                if ui
                                    .link(format!("      ↳ scratchpad {short}"))
                                    .on_hover_text(format!("Open {path}"))
                                    .clicked()
                                {
                                    open(&path);
                                }
                                ui.weak(
                                    p.path
                                        .parent()
                                        .map_or(String::new(), |d| d.display().to_string()),
                                );
                                ui.weak("temp");
                                for _ in 0..8 {
                                    ui.label("");
                                }
                                ui.weak(&p.modified);
                                ui.weak(format!("{} items", p.items));
                                ui.end_row();
                            }
                        }
                    });
            });
        });
        if let Some(r) = clicked {
            self.select(r);
        }
        if let Some((r, id)) = chosen {
            if self.selected.as_ref().is_none_or(|s| s.path != r.path) {
                self.select(r);
            }
            self.menu_action(&ctx, &id);
        }
        if let Some(p) = toggle
            && !self.expanded.remove(&p)
        {
            self.expanded.insert(p);
        }
    }
}

/// Editable list of strings with remove buttons and an add button; `dirs` flags paths that aren't folders.
fn edit_list(ui: &mut egui::Ui, list: &mut Vec<String>, dirs: bool) {
    let mut remove = None;
    for (i, item) in list.iter_mut().enumerate() {
        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(item).desired_width(400.0));
            if ui.button("Remove").clicked() {
                remove = Some(i);
            }
            if dirs && !item.trim().is_empty() && !Path::new(item.trim()).is_dir() {
                ui.colored_label(ui.visuals().warn_fg_color, "folder not found");
            }
        });
    }
    if let Some(i) = remove {
        list.remove(i);
    }
    if ui.button("Add").clicked() {
        list.push(String::new());
    }
}

/// Tray icon with the version, Open / Rescan / Quit, and the macOS app menu; Windows and macOS only
/// (Linux would need GTK).
#[cfg(any(windows, target_os = "macos"))]
mod tray {
    use eframe::egui;
    use std::sync::Arc;
    use std::sync::mpsc::Sender;
    use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
    use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

    pub enum Cmd {
        Show,
        Rescan,
        Quit,
    }

    /// One handler for every native menu (tray and, on a Mac, the menu bar): muda keeps only the
    /// last one set. Handlers run outside egui; they queue a command and wake the (possibly
    /// hidden) window.
    pub fn listen(ctx: &egui::Context, tx: Sender<Cmd>) {
        let ctx = ctx.clone();
        MenuEvent::set_event_handler(Some(Arc::new(move |e: MenuEvent| {
            #[cfg(target_os = "macos")]
            if crate::menu::route(e.id.as_ref()) {
                ctx.request_repaint();
                return;
            }
            let cmd = match e.id.as_ref() {
                "open" => Cmd::Show,
                "rescan" => Cmd::Rescan,
                "quit" => Cmd::Quit,
                _ => return,
            };
            let _ = tx.send(cmd);
            ctx.request_repaint();
        })));
    }

    pub fn create(ctx: &egui::Context, tx: Sender<Cmd>) -> Option<TrayIcon> {
        let menu = Menu::new();
        let version = MenuItem::new(format!("Hangar {}", super::VERSION), false, None);
        menu.append_items(&[
            &version,
            &PredefinedMenuItem::separator(),
            &MenuItem::with_id("open", "Open Hangar", true, None),
            &MenuItem::with_id("rescan", "Rescan now", true, None),
            &MenuItem::with_id("quit", "Quit Hangar", true, None),
        ])
        .ok()?;
        let png = eframe::icon_data::from_png_bytes(include_bytes!("../assets/hangar.png")).ok()?;
        let icon = tray_icon::Icon::from_rgba(png.rgba, png.width, png.height).ok()?;
        let tray = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip("Hangar")
            .with_icon(icon)
            .build()
            .ok()?;
        let ctx = ctx.clone();
        TrayIconEvent::set_event_handler(Some(move |e: TrayIconEvent| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = e
            {
                let _ = tx.send(Cmd::Show);
                ctx.request_repaint();
            }
        }));
        Some(tray)
    }
}

fn apply_theme(ctx: &egui::Context, theme: &str) {
    use egui::{Color32, Theme, ThemePreference, Visuals};
    ctx.set_visuals_of(Theme::Dark, Visuals::dark());
    ctx.set_visuals_of(Theme::Light, Visuals::light());
    match theme {
        "dark" => ctx.set_theme(ThemePreference::Dark),
        "light" => ctx.set_theme(ThemePreference::Light),
        "hangar" => {
            // Colours from the logo: navy hangar, coral and cyan accents.
            let coral = Color32::from_rgb(0xE8, 0x7A, 0x5D);
            let mut v = Visuals::dark();
            v.panel_fill = Color32::from_rgb(0x14, 0x1B, 0x26);
            v.window_fill = Color32::from_rgb(0x18, 0x21, 0x31);
            v.extreme_bg_color = Color32::from_rgb(0x0E, 0x14, 0x1D);
            v.faint_bg_color = Color32::from_rgb(0x1A, 0x25, 0x36);
            v.hyperlink_color = Color32::from_rgb(0x4F, 0xC3, 0xF7);
            v.selection.bg_fill = coral.linear_multiply(0.6);
            v.selection.stroke.color = Color32::WHITE;
            v.widgets.hovered.bg_stroke.color = Color32::from_rgb(0x4F, 0xC3, 0xF7);
            v.widgets.active.bg_fill = coral;
            ctx.set_visuals_of(Theme::Dark, v);
            ctx.set_theme(ThemePreference::Dark);
        }
        _ => ctx.set_theme(ThemePreference::System),
    }
}

/// "812 MB", "1.4 GB": decimal units, one decimal from GB up.
pub fn disk_size(bytes: i64) -> String {
    match bytes as f64 {
        b if b >= 1e9 => format!("{:.1} GB", b / 1e9),
        b if b >= 1e6 => format!("{:.0} MB", b / 1e6),
        b => format!("{:.0} KB", b / 1e3),
    }
}

pub fn hours(secs: f64) -> String {
    format!("{:.1}h", secs / 3600.0)
}

const VERSION: &str = env!("CARGO_PKG_VERSION");
/// ⌘, on macOS, Ctrl+, elsewhere.
const SETTINGS_KEY: egui::KeyboardShortcut =
    egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::Comma);
/// ⌘R on macOS, Ctrl+R elsewhere; `start_scan` ignores it while a scan runs.
const RESCAN_KEY: egui::KeyboardShortcut =
    egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::R);
const RELEASES_URL: &str = "https://github.com/evandervecht/hangar/releases/latest";
/// HTTPS only, redirects included, and no more than a release's JSON.
const CURL_ARGS: &[&str] = &[
    "-fsSL",
    "--max-time",
    "10",
    "--proto",
    "=https",
    "--proto-redir",
    "=https",
    "--max-filesize",
    "1M",
];

/// Version of the latest GitHub release. Uses the curl that ships with Windows 10+ and macOS, so
/// Hangar needs no HTTP library; it only runs when the user clicks "Check for updates".
fn latest_release() -> Result<String, String> {
    // The web redirect, not api.github.com: the API allows 60 unauthenticated calls an hour per IP
    // and answers 403 once a shared office or VPN address has used them (#41).
    let out = scan::quiet_cmd("curl")
        .args(CURL_ARGS)
        .args(["-I", "-w", "%{url_effective}", RELEASES_URL])
        .output()
        .map_err(|e| format!("curl: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    release_tag(&String::from_utf8_lossy(&out.stdout)).ok_or_else(|| "no release found".into())
}

/// curl's output is the response headers, then the URL `releases/latest` redirected to:
/// `…/releases/tag/v1.2.3` when there's a release.
fn release_tag(out: &str) -> Option<String> {
    let url = out.lines().last()?;
    let tag = url.rsplit_once("/releases/tag/")?.1.trim();
    (!tag.is_empty()).then(|| tag.trim_start_matches('v').to_string())
}

/// `latest` is a higher a.b.c than `current`; a part that isn't a number counts as 0.
fn newer(latest: &str, current: &str) -> bool {
    let parts = |s: &str| -> Vec<u64> { s.split('.').map(|p| p.parse().unwrap_or(0)).collect() };
    parts(latest) > parts(current)
}

/// The jumps to the sibling apps of the Patina suite: a row of buttons in the detail panel, the
/// items of a project row's context menu.
/// The detail panel's rows of buttons, as ids of Project entries.
const DETAIL_BUTTONS: [&[&str]; 2] = [
    &[
        "project.open_folder",
        "project.open_origin",
        "project.copy_path",
    ],
    &["project.rustdu", "project.redline"],
];

/// Draws the enabled entries among `ids` as a row of buttons; returns the id clicked.
fn buttons(ui: &mut egui::Ui, entries: &[MenuItem], ids: &[&str]) -> Option<String> {
    let shown: Vec<(&String, &String)> = entries
        .iter()
        .filter_map(|e| match e {
            MenuItem::Action {
                id,
                label,
                enabled: true,
                ..
            } if ids.contains(&id.as_str()) => Some((id, label)),
            _ => None,
        })
        .collect();
    if shown.is_empty() {
        return None;
    }
    ui.horizontal(|ui| {
        let mut clicked = None;
        for (id, label) in shown {
            let mut button = ui.button(label);
            if let Some(tip) = project_tip(id) {
                button = button.on_hover_text(tip);
            }
            if button.clicked() {
                clicked = Some(id.clone());
            }
        }
        clicked
    })
    .inner
}

fn project_tip(id: &str) -> Option<&'static str> {
    match id {
        "project.rustdu" => Some("Disk usage of the project folder"),
        "project.redline" => Some(
            "The processes running from, working in or holding a file open in the project folder",
        ),
        _ => None,
    }
}

fn tool_name(s: &scan::Resumable) -> &'static str {
    if s.tool == "claude" {
        "Claude Code"
    } else {
        "Codex"
    }
}

fn resume_label(s: &scan::Resumable) -> String {
    format!("{}, {}", tool_name(s), s.last)
}

/// What a menu id does; the one list of ids `menus` may use.
#[derive(Debug, PartialEq)]
enum MenuCmd {
    Settings,
    CheckUpdates,
    CleanUp,
    Quit,
    /// A key of `THEMES`.
    Theme(&'static str),
    Project(ProjectCmd),
}

/// What an entry of the Project menu (and a row's right-click menu) does.
#[derive(Debug, PartialEq)]
enum ProjectCmd {
    OpenFolder,
    OpenOrigin,
    CopyPath,
    RustDu,
    Redline,
    /// The nth of `App::resumable`.
    Resume(usize),
    /// Into the nth of `App::move_targets`.
    Merge(usize),
    Hide,
    Forget,
    /// Trash, delete or move the folder: opens the Clean section, which asks for the name.
    Folder,
}

fn menu_cmd(id: &str) -> Option<MenuCmd> {
    match id {
        "hangar.settings" => Some(MenuCmd::Settings),
        "hangar.check_updates" => Some(MenuCmd::CheckUpdates),
        "hangar.clean_up" => Some(MenuCmd::CleanUp),
        "hangar.quit" => Some(MenuCmd::Quit),
        "project.open_folder" => Some(MenuCmd::Project(ProjectCmd::OpenFolder)),
        "project.open_origin" => Some(MenuCmd::Project(ProjectCmd::OpenOrigin)),
        "project.copy_path" => Some(MenuCmd::Project(ProjectCmd::CopyPath)),
        "project.rustdu" => Some(MenuCmd::Project(ProjectCmd::RustDu)),
        "project.redline" => Some(MenuCmd::Project(ProjectCmd::Redline)),
        "project.hide" => Some(MenuCmd::Project(ProjectCmd::Hide)),
        "project.forget" => Some(MenuCmd::Project(ProjectCmd::Forget)),
        "project.trash" | "project.delete" | "project.move" => {
            Some(MenuCmd::Project(ProjectCmd::Folder))
        }
        _ if id.starts_with("project.") => {
            let (kind, n) = id.strip_prefix("project.")?.split_once('.')?;
            let n = n.parse().ok()?;
            match kind {
                "resume" => Some(MenuCmd::Project(ProjectCmd::Resume(n))),
                "merge" => Some(MenuCmd::Project(ProjectCmd::Merge(n))),
                _ => None,
            }
        }
        _ => {
            let slug = id.strip_prefix("view.theme.")?;
            let (key, _) = THEMES.iter().find(|(key, _)| theme_slug(key) == slug)?;
            Some(MenuCmd::Theme(key))
        }
    }
}

/// The System theme's config value is empty; an id needs a word.
fn theme_slug(key: &str) -> &str {
    if key.is_empty() { "system" } else { key }
}

/// `hangar --patina-module`: Hangar drawn inside the Patina window from this process, opened as
/// `App::embedded` is (no tray, theme, window or single-window lock).
pub fn serve_module() -> std::io::Result<()> {
    crate::module::serve("Hangar", env!("CARGO_PKG_VERSION"), App::embedded)
}

impl crate::module::Module for App {
    fn logic(&mut self, ctx: &egui::Context, active: bool) {
        App::logic(self, ctx, active);
    }

    fn ui(&mut self, ui: &mut egui::Ui) {
        App::ui(self, ui);
    }

    fn menus(&self) -> Vec<Menu> {
        App::menus(self)
    }

    fn menu_action(&mut self, ctx: &egui::Context, id: &str) {
        App::menu_action(self, ctx, id);
    }

    fn take_links(&mut self) -> Vec<crate::module::Link> {
        use crate::module::Link as Wire;
        App::take_links(self)
            .into_iter()
            .map(|link| match link {
                Link::DiskUsage(folder) => Wire::DiskUsage(folder),
                Link::Processes(folder) => Wire::Processes(folder),
            })
            .collect()
    }

    fn open(&mut self, request: crate::module::Request) {
        use crate::module::Request;
        match request {
            Request::Folder(folder) => self.open_project(&folder),
            Request::Search(text) => self.filter = text,
            // Hangar knows folders, not processes.
            Request::Pid(_) => {}
        }
    }
}

#[cfg(test)]
fn test_app(embedded: bool) -> App {
    let db = Connection::open_in_memory().unwrap();
    let cfg = toml::from_str("theme = \"dark\"").unwrap();
    let mut app = App::new(db, PathBuf::new(), PathBuf::new(), cfg, PathBuf::new());
    app.embedded = embedded;
    app
}

#[cfg(test)]
fn action_ids(menus: &[Menu]) -> Vec<String> {
    let mut ids = Vec::new();
    for item in menus.iter().flat_map(|m| &m.items) {
        match item {
            MenuItem::Action { id, .. } => ids.push(id.clone()),
            MenuItem::Submenu(m) => ids.extend(action_ids(std::slice::from_ref(m))),
            MenuItem::Separator => {}
        }
    }
    ids
}

#[test]
fn every_menu_id_is_unique_and_handled() {
    for embedded in [false, true] {
        let ids = action_ids(&test_app(embedded).menus());
        let unique: HashSet<&String> = ids.iter().collect();
        assert_eq!(unique.len(), ids.len(), "{ids:?}");
        for id in &ids {
            assert!(menu_cmd(id).is_some(), "{id} does nothing");
        }
    }
    assert_eq!(
        action_ids(&test_app(false).menus()),
        [
            "hangar.settings",
            "hangar.check_updates",
            "hangar.clean_up",
            "hangar.quit",
            "view.theme.system",
            "view.theme.dark",
            "view.theme.light",
            "view.theme.hangar",
            "project.open_folder",
            "project.open_origin",
            "project.copy_path",
            "project.hide",
            "project.forget",
            "project.trash",
            "project.delete",
            "project.move"
        ]
    );
    assert_eq!(
        menu_cmd("project.resume.2"),
        Some(MenuCmd::Project(ProjectCmd::Resume(2)))
    );
    assert_eq!(
        menu_cmd("project.merge.0"),
        Some(MenuCmd::Project(ProjectCmd::Merge(0)))
    );
    assert_eq!(menu_cmd("project.resume.x"), None);
    assert_eq!(menu_cmd("project.unknown"), None);
    assert_eq!(
        menu_cmd("view.theme.hangar"),
        Some(MenuCmd::Theme("hangar"))
    );
    assert_eq!(menu_cmd("view.theme."), None);
    assert_eq!(menu_cmd("file.open"), None);
}

#[test]
fn menus_tick_the_theme_in_use() {
    let menus = test_app(false).menus();
    let MenuItem::Submenu(theme) = &menus[1].items[0] else {
        panic!("View starts with Theme");
    };
    let ticked: Vec<&str> = theme
        .items
        .iter()
        .filter_map(|i| match i {
            MenuItem::Action {
                label,
                checked: Some(true),
                ..
            } => Some(label.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(ticked, ["Dark"]);
}

#[test]
fn embedded_menus_leave_the_window_to_the_host() {
    let mut app = test_app(true);
    let menus = app.menus();
    let titles: Vec<&str> = menus.iter().map(|m| m.title.as_str()).collect();
    assert_eq!(
        titles,
        ["Hangar", "Project"],
        "no View menu: the host owns the theme"
    );
    assert_eq!(
        action_ids(&menus[..1]),
        ["hangar.settings", "hangar.clean_up"]
    );
    // A host that sends them anyway changes nothing.
    let ctx = egui::Context::default();
    app.menu_action(&ctx, "view.theme.light");
    app.menu_action(&ctx, "hangar.quit");
    assert_eq!(app.cfg.theme, "dark");
    assert!(!app.quitting);
    app.menu_action(&ctx, "hangar.clean_up");
    assert!(app.show_clean);
}

#[test]
fn the_right_click_menu_is_the_project_menu() {
    let dir = std::env::temp_dir().join(format!("hangar-menu-test-{}", std::process::id()));
    let folder = dir.join("app");
    std::fs::create_dir_all(&folder).unwrap();
    let here = Row {
        path: folder.display().to_string(),
        name: "app".into(),
        origin: "git@github.com:a/app.git".into(),
        ..Default::default()
    };
    // Moved away: the project with the same repo is where its history can go.
    let gone = Row {
        path: dir.join("old").join("app").display().to_string(),
        name: "app".into(),
        origin: "https://github.com/a/app".into(),
        missing: true,
        ..Default::default()
    };
    let enabled = |items: &[MenuItem]| -> Vec<(String, bool)> {
        items
            .iter()
            .filter_map(|i| match i {
                MenuItem::Action { id, enabled, .. } => Some((id.clone(), *enabled)),
                _ => None,
            })
            .collect()
    };
    for embedded in [false, true] {
        let mut app = test_app(embedded);
        app.home = dir.join("home");
        app.data_dir = dir.join("data");
        app.rows = vec![here.clone(), gone.clone()];
        let project_menu = |app: &App| {
            app.menus()
                .into_iter()
                .find(|m| m.title == "Project")
                .expect("a Project menu")
                .items
        };
        // Nothing selected: the menu bar has every entry greyed out.
        assert!(enabled(&project_menu(&app)).iter().all(|(_, on)| !on));
        for r in [&here, &gone] {
            app.select(r.clone());
            let bar = project_menu(&app);
            let row = app.project_entries(Some(r));
            // Labels, order, separators and what is greyed out.
            assert_eq!(row, bar, "{}", r.path);
            assert_eq!(enabled(&row), enabled(&bar));
            for (id, _) in enabled(&row) {
                assert!(menu_cmd(&id).is_some(), "{id} does nothing");
            }
        }
        let on =
            |r: &Row, id: &str| enabled(&app.project_entries(Some(r))).contains(&(id.into(), true));
        assert!(on(&here, "project.trash") && on(&here, "project.hide"));
        assert!(!on(&here, "project.forget") && !on(&gone, "project.trash"));
        assert!(on(&gone, "project.forget") && !on(&gone, "project.open_folder"));
        assert!(on(&gone, "project.merge.0"));
        assert_eq!(on(&here, "project.rustdu"), embedded);

        // Delete and move only open the Clean section, which asks for the name first.
        app.select(here.clone());
        let ctx = egui::Context::default();
        for id in ["project.trash", "project.delete", "project.move"] {
            app.menu_action(&ctx, id);
            assert!(std::mem::take(&mut app.open_clean), "{id}");
            assert!(folder.is_dir(), "{id} touched the folder");
        }
        app.menu_action(&ctx, "project.rustdu");
        app.menu_action(&ctx, "project.redline");
        assert_eq!(app.take_links().len(), if embedded { 2 } else { 0 });
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn hide_and_forget_ask_before_they_act() {
    let ctx = egui::Context::default();
    let mut app = test_app(false);
    let gone = Row {
        path: "/work/gone".into(),
        name: "gone".into(),
        missing: true,
        ..Default::default()
    };
    app.selected = Some(gone);
    let excludes = app.cfg.excludes.clone();
    app.menu_action(&ctx, "project.hide");
    assert!(matches!(&app.confirm, Some((Action::Hide, r)) if r.path == "/work/gone"));
    assert_eq!(
        app.cfg.excludes, excludes,
        "nothing is hidden before the yes"
    );
    app.confirm = None;
    app.menu_action(&ctx, "project.forget");
    assert!(matches!(&app.confirm, Some((Action::Forget, r)) if r.path == "/work/gone"));
    assert!(
        app.selected.is_some(),
        "nothing is forgotten before the yes"
    );
}

#[test]
fn module_requests_open_a_project_or_a_search() {
    use crate::module::{Module, Request};
    let mut app = test_app(true);
    app.open(Request::Search("hangar".into()));
    assert_eq!(app.filter, "hangar");
    // Hangar has no processes to show: the view stays as it was.
    app.open(Request::Pid(1));
    assert_eq!(app.filter, "hangar");
    // A folder no project owns becomes a search for its name.
    app.open(Request::Folder(PathBuf::from("/work/unknown-app")));
    assert_eq!(app.filter, "unknown-app");
    assert!(app.selected.is_none());
}

#[test]
fn module_links_go_to_rustdu_and_redline() {
    use crate::module::{Link as Wire, Module};
    let mut app = test_app(true);
    let folder = PathBuf::from("/work/app");
    app.links = vec![
        Link::DiskUsage(folder.clone()),
        Link::Processes(folder.clone()),
    ];
    assert_eq!(
        Module::take_links(&mut app),
        [Wire::DiskUsage(folder.clone()), Wire::Processes(folder)]
    );
    assert!(Module::take_links(&mut app).is_empty(), "handed out once");
}

/// The project `folder` belongs to: the one at that path, else its nearest ancestor.
fn owner<'a>(projects: impl IntoIterator<Item = &'a str>, folder: &Path) -> Option<&'a str> {
    // Whole path segments: /work/app doesn't own /work/app-old. The longest ancestor is the nearest.
    projects
        .into_iter()
        .filter(|p| !p.is_empty() && folder.starts_with(p))
        .max_by_key(|p| p.len())
}

#[test]
fn owner_is_the_project_itself_or_its_nearest_ancestor() {
    let projects = ["/work", "/work/app", "/work/app/vendor/lib", "/other", ""];
    let owner = |folder: &str| owner(projects, Path::new(folder));
    assert_eq!(owner("/work/app"), Some("/work/app"));
    assert_eq!(owner("/work/app/"), Some("/work/app"));
    assert_eq!(owner("/work/app/src/bin"), Some("/work/app"));
    assert_eq!(
        owner("/work/app/vendor/lib/src"),
        Some("/work/app/vendor/lib")
    );
    assert_eq!(owner("/work/notes"), Some("/work"));
    assert_eq!(owner("/work/app-old"), Some("/work"));
    assert_eq!(owner("/elsewhere/app"), None);
    assert_eq!(owner("/"), None);
}

// The path can come from a session log: a file or an unreachable share would be launched, not browsed.
fn is_folder(path: &str) -> bool {
    Path::new(path).is_dir()
}

fn open(path: &str) {
    if !is_folder(path) {
        return;
    }
    let cmd = if cfg!(windows) {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let _ = std::process::Command::new(cmd).arg(path).spawn();
}

/// Reopen a session in its own tool, in a new terminal window in the folder it started in.
fn resume(s: &scan::Resumable, terminal: &str) -> Result<(), String> {
    resume_command(s, terminal)?
        .current_dir(&s.cwd)
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Tells cmd.exe not to look for a command in the current folder first: the terminal starts in the
/// session's folder, where a repo could hold its own `claude.bat`.
const NO_CWD_SEARCH: &str = "NoDefaultCurrentDirectoryInExePath";

/// `terminal` (Settings) is a program plus its arguments; the tool's words go after it as separate
/// arguments, never through a shell. Empty: the platform's own terminal.
fn resume_command(s: &scan::Resumable, terminal: &str) -> Result<std::process::Command, String> {
    // The id comes from a log file and goes through a shell: only ids made of id characters,
    // and never one the tool would read as a flag.
    if s.session.is_empty()
        || s.session.starts_with('-')
        || !s
            .session
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        return Err(format!("unexpected session id {:?}", s.session));
    }
    let words = match s.tool.as_str() {
        "claude" => ["claude", "--resume", &s.session],
        "codex" => ["codex", "resume", &s.session],
        t => return Err(format!("{t} sessions can't be resumed")),
    };
    // shortcut: split on whitespace, so a program path with spaces doesn't work; add quoting if users need it.
    let mut prefix = terminal.split_whitespace();
    if let Some(program) = prefix.next() {
        let mut c = std::process::Command::new(program);
        c.args(prefix).args(words).env(NO_CWD_SEARCH, "1");
        return Ok(c);
    }
    let cmd = words.join(" ");
    #[cfg(windows)]
    let c = {
        use std::os::windows::process::CommandExt;
        // start's first quoted argument is the window title.
        let mut c = scan::quiet_cmd("cmd");
        c.raw_arg(format!("/C start \"Hangar\" cmd /K {cmd}"));
        c.env(NO_CWD_SEARCH, "1");
        Ok(c)
    };
    #[cfg(target_os = "macos")]
    let c = {
        let mut c = std::process::Command::new("osascript");
        c.args(["-e", &terminal_script(&s.cwd, &cmd)]);
        Ok(c)
    };
    #[cfg(not(any(windows, target_os = "macos")))]
    let c = Err(format!(
        "run `{cmd}` in {}, or set a terminal in Settings",
        s.cwd
    ));
    c
}

/// `program` is a file, or a name found in PATH (with a PATHEXT extension on Windows).
fn on_path(program: &str) -> bool {
    let p = Path::new(program);
    if p.components().count() > 1 {
        return p.is_file();
    }
    let mut exts = vec![String::new()];
    if cfg!(windows) {
        let pathext = std::env::var("PATHEXT").unwrap_or_else(|_| ".EXE;.CMD;.BAT;.COM".into());
        exts.extend(pathext.split(';').map(String::from));
    }
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).any(|dir| {
        exts.iter()
            .any(|e| dir.join(format!("{program}{e}")).is_file())
    })
}

/// AppleScript that runs `cmd` in `cwd` in a new Terminal window. `cwd` comes from a log file:
/// shell-quoted, then the whole line escaped for an AppleScript string.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn terminal_script(cwd: &str, cmd: &str) -> String {
    let sh = format!("cd '{}' && {cmd}", cwd.replace('\'', r"'\''"));
    let line = sh.replace('\\', r"\\").replace('"', r#"\""#);
    format!("tell application \"Terminal\"\nactivate\ndo script \"{line}\"\nend tell")
}

#[test]
fn rescan_key_is_not_the_settings_key() {
    assert_ne!(RESCAN_KEY, SETTINGS_KEY);
    assert_eq!(RESCAN_KEY.logical_key, egui::Key::R);
}

#[test]
fn terminal_script_quotes_odd_folder_names() {
    assert_eq!(
        terminal_script(r#"/Users/me/it's "a\b""#, "claude --resume x"),
        "tell application \"Terminal\"\nactivate\ndo script \
         \"cd '/Users/me/it'\\\\''s \\\"a\\\\b\\\"' && claude --resume x\"\nend tell"
    );
}

/// `git@host:a/b.git` and `https://host/a/b.git` -> `https://host/a/b`; other remotes (file paths) get no button.
fn browser_url(origin: &str) -> Option<String> {
    let url = if let Some(rest) = origin.strip_prefix("git@") {
        format!("https://{}", rest.replacen(':', "/", 1))
    } else if origin.starts_with("https://") || origin.starts_with("http://") {
        origin.to_string()
    } else {
        return None;
    };
    Some(url.trim_end_matches(".git").to_string())
}

#[test]
fn browser_urls() {
    assert_eq!(
        browser_url("git@github.com:a/b.git").as_deref(),
        Some("https://github.com/a/b")
    );
    assert_eq!(
        browser_url("https://github.com/a/b").as_deref(),
        Some("https://github.com/a/b")
    );
    assert_eq!(browser_url("local only"), None);
}

#[test]
fn resume_refuses_ids_a_shell_would_read() {
    let s = |session: &str| scan::Resumable {
        tool: "claude".into(),
        session: session.into(),
        last: String::new(),
        cwd: ".".into(),
    };
    for bad in ["", "a&calc", "a b", "a\"b", "a;rm", "-x", "--help"] {
        assert!(
            resume(&s(bad), "")
                .unwrap_err()
                .starts_with("unexpected session id")
        );
    }
}

#[test]
fn resume_uses_the_configured_terminal() {
    let s = scan::Resumable {
        tool: "codex".into(),
        session: "abc-1".into(),
        last: String::new(),
        cwd: ".".into(),
    };
    let c = resume_command(&s, "  wt -d .  cmd /k ").unwrap();
    assert_eq!(c.get_program(), "wt");
    let args: Vec<_> = c.get_args().collect();
    assert_eq!(args, ["-d", ".", "cmd", "/k", "codex", "resume", "abc-1"]);
    assert!(
        c.get_envs()
            .any(|(k, v)| k == NO_CWD_SEARCH && v.is_some_and(|v| v == "1")),
        "the terminal must not resolve the tool from the session folder"
    );
}

#[test]
fn on_path_finds_programs() {
    let exe = std::env::current_exe().unwrap();
    assert!(on_path(exe.to_str().unwrap()));
    assert!(!on_path("hangar-no-such-terminal"));
    assert!(!on_path("./hangar-no-such-terminal"));
    // Found by name alone, with PATHEXT on Windows.
    assert!(on_path(if cfg!(windows) { "cmd" } else { "sh" }));
}

#[test]
fn update_check_stays_on_https_and_small() {
    let args = CURL_ARGS.join(" ");
    for want in [
        "--proto =https",
        "--proto-redir =https",
        "--max-filesize 1M",
    ] {
        assert!(args.contains(want), "{want} missing from {args}");
    }
}

#[test]
fn release_tag_reads_the_redirect() {
    let headers = "HTTP/1.1 302 Found\r\nLocation: x\r\n\r\nHTTP/1.1 200 OK\r\n\r\n";
    let url = "https://github.com/evandervecht/hangar/releases/tag/v0.8.2";
    assert_eq!(
        release_tag(&format!("{headers}{url}")).as_deref(),
        Some("0.8.2")
    );
    assert_eq!(release_tag(url).as_deref(), Some("0.8.2"));
    // No release yet: `latest` lands on the releases list.
    assert_eq!(
        release_tag("https://github.com/evandervecht/hangar/releases"),
        None
    );
    assert_eq!(release_tag(""), None);
}

#[test]
fn newer_compares_numbers_not_text() {
    assert!(newer("0.7.10", "0.7.9"));
    assert!(newer("1.0.0", "0.9.9"));
    assert!(!newer("0.7.1", "0.7.1"));
    assert!(!newer("0.7.0", "0.7.1"));
}

#[test]
fn open_takes_only_existing_folders() {
    let base = std::env::temp_dir().join("hangar-open-folder-test");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    let file = base.join("session.jsonl");
    std::fs::write(&file, "{}").unwrap();
    assert!(is_folder(base.to_str().unwrap()));
    assert!(!is_folder(file.to_str().unwrap()));
    assert!(!is_folder(base.join("missing").to_str().unwrap()));
    std::fs::remove_dir_all(&base).unwrap();
}
