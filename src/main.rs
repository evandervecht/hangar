// Console subsystem so `hangar scan|list` print and pipes work; the window mode drops the console it was started with.
use hangar::{Config, data_dir, load_config, lock_down, scan, set_autostart};
use std::env;
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

/// When started from Explorer / the Start Menu, Windows gives this console app its own console window;
/// drop it so only the Hangar window shows. From a terminal the console is shared and stays.
fn release_own_console() {
    #[cfg(windows)]
    {
        unsafe extern "system" {
            fn GetConsoleProcessList(list: *mut u32, count: u32) -> u32;
            fn FreeConsole() -> i32;
        }
        let mut pids = [0u32; 2];
        // SAFETY: plain kernel32 calls; the buffer outlives the call and its length is passed.
        unsafe {
            if GetConsoleProcessList(pids.as_mut_ptr(), pids.len() as u32) == 1 {
                FreeConsole();
            }
        }
    }
}

fn run_window(
    dir: &Path,
    home: PathBuf,
    cfg: Config,
    cfg_path: PathBuf,
    tray: bool,
) -> Result<(), Box<dyn Error>> {
    // One window per user: a second start asks the running one to show itself, then exits.
    let lock = fs::File::create(dir.join("hangar.lock"))?;
    if lock.try_lock().is_err() {
        fs::write(dir.join("show-request"), "")?;
        return Ok(());
    }
    hangar::run(dir.to_path_buf(), home, cfg, cfg_path, tray)?;
    drop(lock);
    Ok(())
}

const USAGE: &str = "usage: hangar [scan | list [--json | --csv] | --tray | --version | --help]   (no argument opens the window)";

fn main() -> Result<(), Box<dyn Error>> {
    let arg = env::args().nth(1);
    match arg.as_deref() {
        // Patina starts Hangar this way to draw it inside its own window: no tray, window or lock.
        Some(hangar::module::ARG) => return Ok(hangar::serve_module()?),
        Some("--version" | "-V") => {
            println!("hangar {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        Some("--help" | "-h") => {
            println!("{USAGE}");
            return Ok(());
        }
        _ => {}
    }
    let home = env::home_dir().ok_or("no home directory")?;
    let dir = data_dir(&home);
    let window = matches!(arg.as_deref(), None | Some("--tray"));
    let result = start(home, &dir, arg.as_deref(), window);
    // Without a console, a failed window start (bad config.toml, locked database) would be silent:
    // leave the reason in the data folder.
    if window && let Err(e) = &result {
        let _ = fs::write(
            dir.join("hangar.log"),
            format!(
                "Hangar failed to start: {e}
"
            ),
        );
    }
    result
}

fn start(home: PathBuf, dir: &Path, arg: Option<&str>, window: bool) -> Result<(), Box<dyn Error>> {
    fs::create_dir_all(dir)?;
    lock_down(dir)?;
    let cfg_path = dir.join("config.toml");
    let cfg = load_config(&cfg_path)?;

    if window {
        release_own_console();
        // Re-register on each start, so the login entry follows the exe if it was moved. Not from a
        // cargo build (target/) or a quarantined macOS copy (AppTranslocation): those paths don't last.
        let exe = env::current_exe().unwrap_or_default();
        let lasting = !exe
            .components()
            .any(|c| c.as_os_str() == "target" || c.as_os_str() == "AppTranslocation");
        if cfg.autostart && lasting {
            let _ = set_autostart(true);
        }
        return run_window(dir, home, cfg, cfg_path, arg.is_some());
    }
    let mut db = scan::open(&dir.join("hangar.db"))?;

    match arg {
        Some("scan") => {
            let s = scan::run(
                &mut db,
                &home,
                &scan::hermes_home(&home),
                &cfg.roots,
                &cfg.excludes,
            )?;
            println!(
                "imported {} log files, {} projects (data: {})",
                s.files,
                s.projects,
                dir.display()
            );
        }
        Some("list") => {
            let rows = scan::list(&db, &cfg.excludes)?;
            match env::args().nth(2).as_deref() {
                Some("--json") => println!("{}", serde_json::to_string_pretty(&rows)?),
                Some("--csv") => print!("{}", scan::csv(&rows)),
                Some(_) => {
                    eprintln!("usage: hangar list [--json | --csv]");
                    std::process::exit(2);
                }
                None => {
                    println!(
                        "{:<55} {:<8} {:<20} {:<13} {:>8} {:>8} {:>7} {:<16} ORIGIN",
                        "PROJECT",
                        "STATUS",
                        "GIT",
                        "TOOLS",
                        "SESSIONS",
                        "ACTIVE",
                        "7 DAYS",
                        "LAST (UTC)"
                    );
                    for r in rows {
                        let name = if r.missing {
                            format!("{} (missing)", r.path)
                        } else {
                            r.path.clone()
                        };
                        println!(
                            "{:<55} {:<8} {:<20} {:<13} {:>8} {:>8} {:>7} {:<16} {}",
                            name,
                            r.shown_status,
                            scan::git_label(&r),
                            r.tools,
                            r.sessions,
                            hangar::hours(r.active_secs),
                            hangar::hours(r.week_secs),
                            r.last_active.get(..16).unwrap_or("").replace('T', " "),
                            r.origin
                        );
                    }
                }
            }
        }
        _ => {
            eprintln!("{USAGE}");
            std::process::exit(2);
        }
    }
    Ok(())
}
