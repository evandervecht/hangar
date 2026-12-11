# Add another AI tool

1. Find where the tool stores its per-session logs, and which fields hold the working folder, a session id and a timestamp.
2. In `src/scan.rs`, add the files to `log_files()` with a new tool name, next to `claude` and `codex`.
3. Write a parser that turns one log line into `(cwd, session, timestamp)` and call it from `import_file()`. If the tool only writes the working folder once per session, keep state the way the `Codex` parser does.
4. Add a unit test that feeds it real, anonymized log lines.
5. Run `cargo run -- scan` and then `cargo run -- list`, and check the new tool appears in the **Tools** column.

Timestamps must be ISO 8601 in UTC (`2026-01-01T12:00:00.000Z`). SQLite's `julianday()` computes active time from them, and it returns NULL for anything it can't parse, which silently zeroes the time.

Source layout, for orientation:

| File | What it does |
|---|---|
| `src/main.rs` | the `hangar` binary: CLI modes, single-window lock, starts the window |
| `src/lib.rs` | the `hangar` library: data folder, `config.toml`, start at login, and the public API (`run`, `App`, `Link`) |
| `src/scan.rs` | log parsing, root scan, SQLite schema and queries, cleaners, unit tests |
| `src/gui.rs` | the egui window and themes, standalone (`run`) or inside a host's window (`App::embedded`) |
| `build.rs` | embeds the Windows icon |
| `src/menu.rs` | the menus as data, drawn in the window (Windows, Linux) or the Mac menu bar |
| `packaging/macos-app.sh` | builds `Hangar.app` |

Hangar is also a library: the [Patina](https://github.com/7ucardie/Patina) suite shows it as a section of its own window, next to RustDU and Redline. There the host owns the window, the theme and the tray, and the host shows the menus (`App::menus`), and a project gains **Inspect in RustDU** and **Inspect in Redline** in the detail panel, the **Project** menu and on right-click of its row. Patina can also run Hangar as a module (`hangar --patina-module`, src/module.rs): the same `App::embedded`, in a process of its own.
