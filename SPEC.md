# Hangar — v1 spec

A CMDB for your AI coding projects: where they live, what they are, how much time went into them.
Rust, one binary, Windows + macOS (Linux works too). Personal use; macOS releases signed and notarized, Windows builds unsigned.

## Interface
- `hangar` — egui window (scan on launch + Rescan button).
- `hangar scan` — import, print counts.
- `hangar list` — print the project table.

## Discovery
- Claude Code: `~/.claude/projects/*/*.jsonl` — `cwd`, `timestamp`, `sessionId` per line.
- Codex: `~/.codex/sessions/**/*.jsonl` — `session_meta` (id, cwd), `turn_context` (cwd), `timestamp` per line.
- Root scan: `config.toml` `roots` (default `~/Projects`), max 4 levels, stop at `.git`,
  skip `node_modules`, `target`, `.venv`. Only git repos count as projects here.
- Excludes (`config.toml`, whole path segments): `Temp`, `scratchpad`, `plugins/cache`.

## Project identity
Nearest parent folder containing `.git`, else the session cwd. Subfolders a session moves into count toward the folder it started in, except a git repo inside a non-repo start folder, which keeps its own time (schema 4). Folder gone → flagged **missing**, never deleted.

## Record
- Automatic: path, name, description, origin (URL / "local only" / "no git"), tools used, session count,
  first seen, last active, active time (total, last 7 days; gaps > 15 min ignored), host.
- Manual: tags, status (active / paused / archived), notes.
- Description: first paragraph of `README.md`, else `CLAUDE.md`, else `AGENTS.md`. Full file shown in the detail pane.

## Detail actions
Open folder, open origin, copy path.

## Storage
SQLite (bundled) + `config.toml` in `%APPDATA%\hangar` / `~/Library/Application Support/hangar` / `~/.local/share/hangar`.
Only new/changed log files are re-imported. History is never purged.

## Install
`install.ps1` (Windows) / `install.sh` (macOS, Linux): build release, copy binary, create data folder.

## v0.2 additions
- Status derived from activity (active < 14 days, else idle) unless set by hand.
- Cleaners: forget missing projects, hide a project, trash old AI logs, trash a project folder (guarded).
- Themes: System, Dark, Light, Hangar. App icon on the Windows exe and in a macOS `Hangar.app`.
- Installers add Hangar to PATH. Docs follow Diátaxis.

## v0.4 additions (CMDB)
- Git health per repo (changed files, unpushed commits, last commit; `?` when git can't read it) and an at-risk filter.
- Clones: projects grouped by normalized origin URL.
- Moved projects: manual "Merge into" with path aliases so later log lines follow; missing projects keep last-known facts.
- Stack detection from marker files. Export: `hangar list --json | --csv`.

## v0.5 additions
- Window opens at once; scans run on a background thread (WAL, busy timeout); no console window from the Start Menu.
- Tray (Windows, macOS), close-to-tray, timed background scans, start at login (`--tray`), single instance via lock file.
- Gemini CLI and Hermes Agent sessions. SHA256SUMS in releases.

## v0.6 additions
- Activity stored per session per day (schema 3) instead of per log line; "7 days" = today and the 6 days before (UTC).
- Release files `hangar-<version>-windows-amd64.{exe,zip}` and `hangar-<version>-darwin-{arm64,amd64}.tar.gz`
  (ad-hoc signed `Hangar.app`).

## v0.7 additions
- Windows installer (`hangar-<version>-windows-amd64-setup.exe`, Inno Setup): per user, no admin, same folder as `install.ps1`,
  Start Menu shortcut, optional PATH entry and desktop shortcut. Uninstall removes PATH and login entries and asks
  before deleting the data folder.
- `hangar --version` / `--help`; stability promise for 1.0 in `docs/reference/stability.md`.

## v0.8 additions
- Resume one of a project's last 5 Claude Code / Codex sessions from the detail pane: `claude --resume <id>` /
  `codex resume <id>` in a new terminal, in the folder the session started in. Only ids of letters, digits and `-`.

## v0.8.1 additions
- macOS releases signed with the Developer ID (hardened runtime, apple-events entitlement for Resume),
  notarized and stapled in `release.yml`. A tag with a hyphen (`v0.8.1-rc.1`) makes a pre-release.

## v0.8.2 additions
- Git: unpushed counts every local branch (`rev-list HEAD --branches --not --remotes`), new `git_stashed`
  (schema 5; at risk when > 0; exported last in CSV). Column headers explain themselves on hover (ℹ).
- REVIEW.md at the repo root: what the automated review lanes treat as blocker/major, minor and skip.
- The tray menu starts with the running version (`Hangar 0.8.x`, greyed out).
- CI `security` job: gitleaks over the full history, trivy (vuln, misconfig; HIGH/CRITICAL with a fix) over the repo.
- Menu bar in the window: **Hangar** (Settings… Ctrl/⌘+,, Check for updates, Clean up…, Quit) and **View → Theme**;
  the top bar keeps Filter, At risk only and Rescan. macOS: Hangar's own app menu (About, Settings… ⌘,, Hide,
  Quit ⌘Q, which really quits in background mode) and a Window menu.
- Hardening (#22): `scan_minutes` clamped to 1–1440 on load; git health runs outside the scan's write transaction;
  Check for updates is HTTPS-only and capped at 1 MB; origin URLs lose their query string; session ids can't start
  with `-`; a README/CLAUDE.md/AGENTS.md symlink out of the project is skipped.
- Hardening (#21): the delete guard also refuses `~/.ssh`, AppData, `~/Library`, Hangar's data folder and Documents
  itself, and runs again at trash time; **Move … files** re-checks each log's age; Unix data folder `0700`, `hangar.db`
  and `config.toml` `0600`; `config.toml.tmp` is created fresh (never through a symlink); scratchpads skip symlinks and
  other users' folders; the project walk stops at home and at folders another account owns; the `.desktop` `Exec` is escaped.
- Release hardening (#20): the release stays a draft until every file is uploaded, then a final job publishes it; build
  provenance attestations (`gh attestation verify`); empty `APPLE_TEAM_ID` fails the sign step; Rust 1.95.0 and the Apple CA
  SHA-256 pinned; installers build `--locked`; Dependabot `cooldown` 7 days.

## v0.8.3 additions
- Rescan has a shortcut: Ctrl+R, ⌘R on macOS (shown on the button; ignored while a scan runs).
- Disk size per project (schema 6, `disk_bytes`): bytes of the files in the folder, refreshed each scan; **Size** column; exported last in CSV and in JSON.

## v0.8.4 additions
- Resume opens the terminal set in `terminal` (Settings → Terminal, warns when not in PATH): a program and its arguments,
  the tool's command appended as separate arguments, no shell. Empty keeps cmd / Terminal; set, it also works on Linux.
- Clean → folder: **Delete permanently** and **Move folder** (into a typed folder, same drive/volume) next to Trash, behind
  the same typed name and `delete_guard`; a move takes the project's record, history and an old-path alias along (#42).
  The prompt shows the folder's size.
- Check for updates reads the `releases/latest` redirect on github.com instead of the GitHub API, which answered 403
  once a shared IP had used its 60 unauthenticated calls an hour (#41).
- Git health: no `git status` in a repo whose own config defines a filter or an include, or turns on worktree config
  (the uncommitted count shows `?`), and none inside submodules; git log never checks signatures; Resume sets `NoDefaultCurrentDirectoryInExePath` so cmd can't run a `claude.bat` from the
  session folder; **Open folder** only opens folders; `install.sh` adds `~/.local/bin` at the end of PATH.

## v0.8.5 additions
- egui/eframe 0.38, tray-icon 0.28.
- Hangar is a library plus a thin binary: `hangar::run` opens the window as before; `hangar::App::embedded` draws it
  inside another eframe window, for the [Patina](https://github.com/7ucardie/Patina) suite. Embedded: no tray, theme,
  Quit, close-to-tray, start-at-login or Check for updates, and projects whose folder exists offer **Inspect in RustDU**
  (disk usage) and **Inspect in Redline** (processes) in the detail pane and on right-click of their row (`hangar::Link`).
- Menus are data (`hangar::Menu`, `App::menus`, `App::menu_action`): drawn in the Mac menu bar on macOS (Hangar,
  View, Window; nothing in the window), as a row in the window on Windows and Linux, and by the host when embedded.
- Patina module: `hangar --patina-module` runs `App::embedded` in its own process and draws into the Patina window
  over stdin/stdout (src/module.rs, the suite's protocol, copied verbatim from Patina). A folder jump selects its
  project, a search fills the filter; Inspect links, menus and background scans work as embedded. Standalone unchanged.
- **Project** menu and a right-click menu on every row, built from one list (`project_entries`): Open folder, Open
  origin, Copy path, Inspect in RustDU / Redline (embedded), Resume a session, Merge into …, Hide from Hangar, Forget,
  and Move folder to Recycle Bin / Trash…, Delete permanently…, Move folder…, which open **Clean** to type the name.
  Right-click selects the row; a click on any cell's text selects it, standalone and embedded.
- **Hide from Hangar…** and **Forget…** ask first, wherever they are chosen (Project menu, right-click, detail pane).

## Deferred
Next: v1.0.0, starting with a public beta.
Cursor sessions once its format is verified.
Maybe later (CMDB): change history per project; owner/client field; several machines merged offline (export/import file).
Later: signed Windows builds (once Hangar has more users), rendered markdown, more AI tools.
Not planned: cost or token counts, conversation search, session memory, handing a session to another
tool or model, launching agents (Hangar isn't a launcher; AgentsView covers sessions and cost).
