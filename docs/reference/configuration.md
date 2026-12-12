# Configuration

## Data folder

| OS | Folder |
|---|---|
| Windows | `%APPDATA%\hangar` |
| macOS | `~/Library/Application Support/hangar` |
| Linux | `$XDG_DATA_HOME/hangar`, default `~/.local/share/hangar` |

| File | Holds |
|---|---|
| `config.toml` | settings, created with defaults on first run |
| `hangar.db` | all project data, including your tags, status and notes |

Deleting `hangar.db` (with Hangar closed) rebuilds it from the logs that still exist on the next scan. Manual fields are lost.

## config.toml

The **Settings** window edits `roots` and `excludes`; **Save and rescan** writes the file and scans again. Open it with **Hangar → Settings…** in the menu bar (at the top of the window on Windows and Linux, the Mac menu bar on macOS), ⌘, on macOS or Ctrl+, on Windows and Linux. Its bottom line shows the running version (like `hangar --version`) and **Check for updates** (also **Hangar → Check for updates**), which asks GitHub for the latest release and links to it when it's newer. Hangar never checks by itself. **Rescan** also runs on Ctrl+R (⌘R on macOS). **View → Theme** writes `theme`. Changes made to the file by hand take effect on the next launch. A key left out takes its default. If the file can't be read, Hangar doesn't start and writes the reason to `hangar.log`.

```toml
roots = ['C:\Users\you\Projects']
excludes = ["Temp", "scratchpad", "plugins/cache"]
theme = "hangar"
```

### roots

List of folders scanned for git repos.

| | |
|---|---|
| Type | list of paths |
| Default | `["~/Projects"]` (expanded to your home folder) |
| Depth | 4 levels below each root |
| Stops at | the first folder containing `.git` |
| Skips | `node_modules`, `target`, `.venv`, excluded paths |

### excludes

List of path patterns that hide projects.

| | |
|---|---|
| Type | list of strings |
| Default | `["Temp", "scratchpad", "plugins/cache"]` |
| Matching | whole path segments, case-insensitive; `/` or `\` separates segments in a pattern |
| Applied | when the list is shown and during the root scan; no rescan needed |

Examples: `Temp` hides `…\Local\Temp\…` but not `templates`. `plugins/cache` hides paths with `plugins` directly followed by `cache`. A full path hides that folder and everything under it.

### theme

| | |
|---|---|
| Type | string |
| Values | `""` or missing (System), `"dark"`, `"light"`, `"hangar"` |
| Default | System |

### background

| | |
|---|---|
| Type | `true` / `false` |
| Default | `false` |
| Effect | closing the window hides it to the tray, and Hangar rescans every `scan_minutes` |

### autostart

| | |
|---|---|
| Type | `true` / `false` |
| Default | `false` |
| Effect | start hidden in the tray at login; turns on `background`. Saving it in Settings adds or removes the login entry (see [Run Hangar in the background](../how-to/run-in-background.md#start-at-login)) |

### scan_minutes

| | |
|---|---|
| Type | whole number, 1 to 1440 |
| Default | `15` |
| Effect | minutes between background scans; a value outside 1 to 1440 is read as the nearest end |

### terminal

The terminal **Resume a session** opens. Set it in **Settings → Terminal**, which warns when the program isn't found in PATH.

| | |
|---|---|
| Type | string: a program and its arguments, separated by spaces |
| Default | `""`: cmd on Windows, Terminal on macOS; on Linux Resume shows the command to run instead |
| Effect | runs the program in the session's folder with the tool's command added at the end as separate arguments (`claude --resume <id>` or `codex resume <id>`), never through a shell |

Examples: `wt -d . cmd /k` (Windows Terminal; `cmd /k` finds `claude.cmd` and keeps the tab open), `alacritty -e`, `kitty`, `wezterm start --`, `gnome-terminal --`. Spaces split arguments, so use a program on PATH rather than a path with spaces in it.

## Other files in the data folder

| File | Holds |
|---|---|
| `hangar.lock` | held by the running window, so only one runs per user |
| `show-request` | left briefly by a second `hangar` start, asking the running one to show its window |
| `hangar.log` | written only when the window fails to start, for example because `config.toml` has a typo |
