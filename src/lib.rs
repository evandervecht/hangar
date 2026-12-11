//! Hangar as a library: the standalone binary (src/main.rs) and the Patina suite
//! (<https://github.com/7ucardie/Patina>), which shows Hangar as a section of its own window.
mod gui;
pub mod menu;
/// The Patina suite's module protocol: the same file in Patina and in every module.
pub mod module;
pub mod scan;

pub use gui::{App, Link, hours, run, serve_module};
pub use menu::{Menu, MenuItem};

use serde::{Deserialize, Serialize};
use std::env;
use std::error::Error;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Clone, Serialize, Deserialize)]
pub struct Config {
    /// Folders scanned (4 levels deep) for git repos never opened with an AI tool.
    #[serde(default = "default_roots")]
    pub roots: Vec<String>,
    /// Whole path segments to hide, e.g. "Temp" or "plugins/cache".
    #[serde(default = "default_excludes")]
    pub excludes: Vec<String>,
    /// "system" (default), "dark", "light" or "hangar".
    #[serde(default)]
    pub theme: String,
    /// Keep running in the tray when the window is closed, and rescan on a timer.
    #[serde(default)]
    pub background: bool,
    /// Start in the tray at login (implies background).
    #[serde(default)]
    pub autostart: bool,
    /// Minutes between background scans.
    #[serde(default = "default_scan_minutes")]
    pub scan_minutes: u64,
    /// Command that opens a terminal for Resume, e.g. "wt -d ." or "alacritty -e"; the tool's
    /// command is appended. Empty: cmd on Windows, Terminal on macOS.
    #[serde(default)]
    pub terminal: String,
}

fn default_scan_minutes() -> u64 {
    15
}

fn default_roots() -> Vec<String> {
    let home = env::home_dir().unwrap_or_default();
    vec![home.join("Projects").to_string_lossy().to_string()]
}

fn default_excludes() -> Vec<String> {
    ["Temp", "scratchpad", "plugins/cache"]
        .map(String::from)
        .to_vec()
}

pub fn data_dir(home: &Path) -> PathBuf {
    let base = if cfg!(windows) {
        env::var_os("APPDATA").map_or_else(|| home.join("AppData").join("Roaming"), PathBuf::from)
    } else if cfg!(target_os = "macos") {
        home.join("Library").join("Application Support")
    } else {
        env::var_os("XDG_DATA_HOME")
            .map_or_else(|| home.join(".local").join("share"), PathBuf::from)
    };
    base.join("hangar")
}

/// Reads config.toml; only a missing file is created with defaults, any other error leaves the file alone.
pub fn load_config(path: &Path) -> Result<Config, Box<dyn Error>> {
    match fs::read_to_string(path) {
        Ok(s) => {
            let mut cfg: Config = toml::from_str(&s)?;
            // 0 would rescan on every frame; a huge value overflows `* 60`.
            let minutes = cfg.scan_minutes.clamp(1, 1440);
            if minutes != cfg.scan_minutes {
                eprintln!("config: scan_minutes {} -> {minutes}", cfg.scan_minutes);
                cfg.scan_minutes = minutes;
            }
            Ok(cfg)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let cfg: Config = toml::from_str("")?; // every key takes its default
            save_config(path, &cfg)?;
            Ok(cfg)
        }
        Err(e) => Err(format!("can't read {}: {e}", path.display()).into()),
    }
}

/// Writes a temp file and renames it over the config, so a crash mid-write never leaves half a file.
pub fn save_config(path: &Path, cfg: &Config) -> Result<(), Box<dyn Error>> {
    let tmp = path.with_extension("toml.tmp");
    // A symlink planted at the temp path would redirect the write; create_new never follows one.
    let _ = fs::remove_file(&tmp);
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    opts.open(&tmp)?
        .write_all(toml::to_string(cfg)?.as_bytes())?;
    Ok(fs::rename(tmp, path)?)
}

/// Start (or stop) Hangar in the tray at login: HKCU Run key, LaunchAgent, or XDG autostart entry.
pub fn set_autostart(enabled: bool) -> Result<(), String> {
    let exe = env::current_exe().map_err(|e| e.to_string())?;
    let home = env::home_dir().ok_or("no home directory")?;
    if cfg!(windows) {
        let key = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
        let mut cmd = scan::quiet_cmd("reg");
        if enabled {
            let value = format!("\"{}\" --tray", exe.display());
            cmd.args([
                "add", key, "/v", "Hangar", "/t", "REG_SZ", "/d", &value, "/f",
            ]);
        } else {
            cmd.args(["delete", key, "/v", "Hangar", "/f"]);
        }
        let out = cmd.output().map_err(|e| e.to_string())?;
        // Deleting a value that isn't there is fine.
        if out.status.success() || !enabled {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
        }
    } else {
        let (file, body) = if cfg!(target_os = "macos") {
            (
                home.join("Library/LaunchAgents/io.github.evandervecht.hangar.plist"),
                format!(
                    r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>io.github.evandervecht.hangar</string>
  <key>ProgramArguments</key><array><string>{}</string><string>--tray</string></array>
  <key>RunAtLoad</key><true/>
</dict>
</plist>
"#,
                    // launchd ignores a plist that isn't valid XML, e.g. a path with "&".
                    exe.display()
                        .to_string()
                        .replace('&', "&amp;")
                        .replace('<', "&lt;")
                ),
            )
        } else {
            (
                home.join(".config/autostart/hangar.desktop"),
                format!(
                    "[Desktop Entry]\nType=Application\nName=Hangar\nExec={}\n",
                    desktop_exec(&exe.to_string_lossy())
                ),
            )
        };
        if enabled {
            fs::create_dir_all(file.parent().expect("autostart file has a folder"))
                .and_then(|()| fs::write(&file, body))
                .map_err(|e| e.to_string())
        } else {
            match fs::remove_file(&file) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
                _ => Ok(()),
            }
        }
    }
}

/// The autostart `Exec` value per the Desktop Entry spec: inside quotes `"`, `` ` ``, `$` and `\`
/// get a backslash, then the string rule doubles every backslash; `%` would start a field code.
fn desktop_exec(exe: &str) -> String {
    let mut q = String::new();
    for c in exe.chars() {
        match c {
            '"' | '`' | '$' => {
                q.push_str(r"\\");
                q.push(c);
            }
            '\\' => q.push_str(r"\\\\"),
            '%' => q.push_str("%%"),
            _ => q.push(c),
        }
    }
    format!("\"{q}\" --tray")
}

/// On Unix only you can read the data folder, the database and the config: they hold your notes and paths.
pub fn lock_down(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        // Created here rather than by SQLite, which would use the umask; its -wal file copies this mode.
        fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(dir.join("hangar.db"))?;
        for f in ["hangar.db", "config.toml"] {
            let f = dir.join(f);
            if f.exists() {
                fs::set_permissions(f, fs::Permissions::from_mode(0o600))?;
            }
        }
    }
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn config_fills_gaps_and_saves_whole() {
        let cfg: crate::Config = toml::from_str("theme = \"dark\"").unwrap();
        assert_eq!(cfg.excludes, crate::default_excludes());
        assert!(cfg.roots[0].ends_with("Projects"));
        assert_eq!(cfg.scan_minutes, 15);
        assert_eq!(cfg.terminal, "");
        let path = std::env::temp_dir().join("hangar-config-test.toml");
        // A file that isn't UTF-8 is an error, never replaced by defaults.
        std::fs::write(&path, b"\xff").unwrap();
        assert!(crate::load_config(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"\xff");
        crate::save_config(&path, &cfg).unwrap();
        let back: crate::Config = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(back.theme, "dark");
        assert!(!path.with_extension("toml.tmp").exists());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn scan_minutes_is_clamped_on_load() {
        let path = std::env::temp_dir().join("hangar-clamp-test.toml");
        for (raw, want) in [(0, 1), (999_999_999_999_u64, 1440), (30, 30)] {
            std::fs::write(&path, format!("scan_minutes = {raw}")).unwrap();
            assert_eq!(crate::load_config(&path).unwrap().scan_minutes, want);
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn save_config_replaces_a_stale_temp_file() {
        let path = std::env::temp_dir().join("hangar-stale-tmp-test.toml");
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, "left by a crash").unwrap();
        let cfg: crate::Config = toml::from_str("theme = \"light\"").unwrap();
        crate::save_config(&path, &cfg).unwrap();
        assert!(std::fs::read_to_string(&path).unwrap().contains("light"));
        assert!(!tmp.exists());
        std::fs::remove_file(path).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn save_config_never_writes_through_a_planted_symlink() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join("hangar-symlink-config-test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (path, victim) = (dir.join("config.toml"), dir.join("victim"));
        std::fs::write(&victim, "keep").unwrap();
        std::os::unix::fs::symlink(&victim, dir.join("config.toml.tmp")).unwrap();
        let cfg: crate::Config = toml::from_str("").unwrap();
        crate::save_config(&path, &cfg).unwrap();
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn data_folder_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join("hangar-private-test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config.toml"), "").unwrap();
        crate::lock_down(&dir).unwrap();
        let mode = |f: &str| std::fs::metadata(dir.join(f)).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(""), 0o700);
        assert_eq!((mode("hangar.db"), mode("config.toml")), (0o600, 0o600));
        // The empty file it creates is a valid database.
        crate::scan::open(&dir.join("hangar.db")).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn desktop_exec_escapes_per_the_spec() {
        assert_eq!(
            crate::desktop_exec(r#"/o'k/a b/$x"`\%y"#),
            r#""/o'k/a b/\\$x\\"\\`\\\\%%y" --tray"#
        );
    }

    /// Touches the real user's login items, so it only runs on request: `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn autostart_roundtrip() {
        let registered = || {
            if cfg!(windows) {
                crate::scan::quiet_cmd("reg")
                    .args([
                        "query",
                        r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
                        "/v",
                        "Hangar",
                    ])
                    .output()
                    .unwrap()
                    .status
                    .success()
            } else if cfg!(target_os = "macos") {
                std::env::home_dir()
                    .unwrap()
                    .join("Library/LaunchAgents/io.github.evandervecht.hangar.plist")
                    .exists()
            } else {
                std::env::home_dir()
                    .unwrap()
                    .join(".config/autostart/hangar.desktop")
                    .exists()
            }
        };
        crate::set_autostart(true).unwrap();
        assert!(registered());
        crate::set_autostart(false).unwrap();
        assert!(!registered());
        crate::set_autostart(false).unwrap(); // removing twice is fine
    }
}
