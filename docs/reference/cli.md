# CLI

```
hangar [scan | list [--json | --csv] | --tray | --version | --help]
```

| Command | Does | Output |
|---|---|---|
| `hangar` | opens the window and scans in the background; if Hangar already runs, shows that window instead | none |
| `hangar --tray` | starts hidden in the tray, in background mode (used by start at login) | none |
| `hangar scan` | imports new and changed session logs, scans the roots, refreshes project fields and git health | `imported N log files, M projects (data: <folder>)` |
| `hangar list` | prints every visible project from the database, without scanning | a text table, newest activity first |
| `hangar list --json` | the same rows as a JSON array | see [export fields](project-fields.md#export-fields) |
| `hangar list --csv` | the same rows as RFC 4180 CSV with a header row | see [export fields](project-fields.md#export-fields) |
| `hangar --version`, `-V` | prints the version | `hangar <version>` |
| `hangar --help`, `-h` | prints usage | exit code 0 |
| `hangar --patina-module` | runs Hangar as a [Patina](https://github.com/7ucardie/Patina) module, started by Patina: no window or tray, it draws inside Patina's window over stdin and stdout | the module protocol (src/module.rs), not text |
| anything else | prints usage | exit code 2 |

`hangar list` columns: `PROJECT` (full path, `(missing)` if the folder is gone), `STATUS`, `GIT`, `TOOLS`, `SESSIONS`, `ACTIVE`, `7 DAYS`, `LAST (UTC)`, `ORIGIN`.

Errors (unreadable config, database problems) are printed to stderr with exit code 1. When the window fails to start, the reason is also written to `hangar.log` in the [data folder](configuration.md#data-folder).

Which of these you can rely on across versions: [Stability](stability.md).
