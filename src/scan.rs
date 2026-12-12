use rusqlite::{Connection, params};
use serde::Serialize;
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// Gaps between log lines longer than this don't count as active time.
pub const IDLE_SECS: f64 = 15.0 * 60.0;
const SKIP_DIRS: [&str; 3] = ["node_modules", "target", ".venv"];
const ROOT_DEPTH: usize = 4;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS projects(
  path TEXT PRIMARY KEY, name TEXT NOT NULL, origin TEXT NOT NULL, description TEXT NOT NULL,
  missing INTEGER NOT NULL, host TEXT NOT NULL, first_seen TEXT NOT NULL,
  tags TEXT NOT NULL DEFAULT '', status TEXT NOT NULL DEFAULT '', notes TEXT NOT NULL DEFAULT '');
CREATE TABLE IF NOT EXISTS activity(file TEXT NOT NULL, project TEXT NOT NULL, tool TEXT NOT NULL,
  session TEXT NOT NULL, day TEXT NOT NULL, first TEXT NOT NULL, last TEXT NOT NULL, secs REAL NOT NULL);
CREATE INDEX IF NOT EXISTS activity_file ON activity(file);
CREATE INDEX IF NOT EXISTS activity_project ON activity(project);
CREATE TABLE IF NOT EXISTS files(path TEXT PRIMARY KEY, mtime INTEGER NOT NULL, size INTEGER NOT NULL);
";

/// Log lines of the file being imported; folded into `activity` and cleared per file.
const LINES: &str = "CREATE TEMP TABLE IF NOT EXISTS lines(file TEXT, project TEXT, tool TEXT, session TEXT, ts TEXT);";

/// One `activity` row per file, project, tool, session and UTC day: first and last line, and the sum of
/// the gaps between lines that are at most ?1 seconds (longer gaps are breaks). `{src}` holds the lines.
const FOLD: &str = "
INSERT INTO activity(file, project, tool, session, day, first, last, secs)
SELECT file, project, tool, session, substr(ts, 1, 10), min(ts), max(ts),
  coalesce(sum(CASE WHEN gap <= ?1 THEN gap ELSE 0 END), 0)
FROM (SELECT file, project, tool, session, ts,
        (julianday(ts) - julianday(LAG(ts) OVER (PARTITION BY tool, session ORDER BY ts))) * 86400 AS gap
      FROM {src})
GROUP BY file, project, tool, session, substr(ts, 1, 10)";

fn fold(db: &Connection, src: &str) -> rusqlite::Result<()> {
    db.execute(&FOLD.replace("{src}", src), [IDLE_SECS])?;
    Ok(())
}

pub fn open(path: &Path) -> rusqlite::Result<Connection> {
    let db = Connection::open(path)?;
    // The window reads while a background scan writes; WAL lets both proceed, the timeout covers commits.
    db.busy_timeout(std::time::Duration::from_secs(60))?;
    db.pragma_update(None, "journal_mode", "WAL")?;
    init(&db)?;
    Ok(db)
}

fn init(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(SCHEMA)?;
    migrate(db)?;
    db.execute_batch(LINES)
}

const VERSION: i64 = 6;

fn migrate(db: &Connection) -> rusqlite::Result<()> {
    let version = |db: &Connection| db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0));
    // v0.5 kept one row per log line in `events`. An older Hangar still running (or a downgrade) may
    // recreate it after the upgrade, so fold it whenever it exists, not only once.
    let has_events = |db: &Connection| {
        db.query_row(
            "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'events'",
            [],
            |r| r.get::<_, bool>(0),
        )
    };
    if version(db)? >= VERSION && !has_events(db)? {
        return Ok(());
    }
    // IMMEDIATE takes the write lock first, so a second Hangar starting at the same moment waits
    // and then finds the work done, instead of failing on "duplicate column".
    db.execute_batch("BEGIN IMMEDIATE")?;
    let result = (|| {
        let v = version(db)?;
        if v < 1 {
            // v0.1.0 stored 'active' as a default, not a choice; empty status now means "derived from activity".
            db.execute(
                "UPDATE projects SET status = '' WHERE status = 'active'",
                [],
            )?;
        }
        if v < 2 {
            // Nullable/defaulted columns, so older Hangar versions still read this database.
            db.execute_batch(
                "ALTER TABLE projects ADD COLUMN git_changed INTEGER;
                 ALTER TABLE projects ADD COLUMN git_unpushed INTEGER;
                 ALTER TABLE projects ADD COLUMN git_last_commit TEXT;
                 ALTER TABLE projects ADD COLUMN stack TEXT NOT NULL DEFAULT '';
                 CREATE TABLE IF NOT EXISTS moves(from_path TEXT PRIMARY KEY, to_path TEXT NOT NULL);",
            )?;
        }
        if v < 4 {
            // Subfolders a session cd'ed into now count toward its start folder (session_project):
            // import those logs again on the next scan. Logs with no history left belong to forgotten
            // projects, which must not come back.
            // shortcut: a log that also fed a forgotten project brings that part back; rare, Forget it again.
            db.execute(
                "DELETE FROM files WHERE path IN (SELECT file FROM activity)",
                [],
            )?;
        }
        let has_stashed = db.query_row(
            "SELECT count(*) FROM pragma_table_info('projects') WHERE name = 'git_stashed'",
            [],
            |r| r.get::<_, bool>(0),
        )?;
        if v < 5 && !has_stashed {
            db.execute("ALTER TABLE projects ADD COLUMN git_stashed INTEGER", [])?;
        }
        let has_disk = db.query_row(
            "SELECT count(*) FROM pragma_table_info('projects') WHERE name = 'disk_bytes'",
            [],
            |r| r.get::<_, bool>(0),
        )?;
        if !has_disk {
            db.execute("ALTER TABLE projects ADD COLUMN disk_bytes INTEGER", [])?;
        }
        let converted = has_events(db)?;
        if converted {
            // Fold into daily summaries, keeping every hour. A file the old version re-imported
            // replaces its earlier summary.
            db.execute(
                "DELETE FROM activity WHERE file IN (SELECT file FROM events)",
                [],
            )?;
            fold(db, "events")?;
            db.execute("DROP TABLE events", [])?;
        }
        db.execute_batch(&format!("PRAGMA user_version = {VERSION}"))?;
        Ok(converted)
    })();
    match result {
        Ok(converted) => {
            db.execute_batch("COMMIT")?;
            if converted {
                db.execute_batch("VACUUM")?; // give the space of the dropped line table back
            }
            Ok(())
        }
        Err(e) => {
            let _ = db.execute_batch("ROLLBACK");
            Err(e)
        }
    }
}

pub struct Stats {
    pub files: usize,
    pub projects: usize,
}

/// Import new/changed logs, scan roots, refresh automatic project fields.
/// `hermes` is Hermes Agent's folder, normally `hermes_home(home)`.
pub fn run(
    db: &mut Connection,
    home: &Path,
    hermes: &Path,
    roots: &[String],
    excludes: &[String],
) -> rusqlite::Result<Stats> {
    let tx = db.transaction()?;
    let moves: Vec<(String, String)> = {
        let mut st = tx.prepare("SELECT from_path, to_path FROM moves")?;
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?
    };
    let mut cache = HashMap::new();
    let norm_home = normalize(&home.to_string_lossy());
    let mut files = 0;
    for (tool, file) in log_files(home, hermes) {
        let Ok(meta) = fs::metadata(&file) else {
            continue;
        };
        let stamp = |m: &fs::Metadata| {
            m.modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs() as i64)
        };
        let (mut mtime, mut size) = (stamp(&meta), meta.len() as i64);
        // SQLite stores (Hermes) write to a -wal file first; count it, or new sessions go unseen until a checkpoint.
        if let Ok(wal) = fs::metadata(format!("{}-wal", file.display())) {
            mtime = mtime.max(stamp(&wal));
            size += wal.len() as i64;
        }
        let key = file.to_string_lossy().to_string();
        let seen: Option<(i64, i64)> = tx
            .query_row(
                "SELECT mtime, size FROM files WHERE path = ?1",
                [&key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .ok();
        if seen == Some((mtime, size)) {
            continue;
        }
        tx.execute("DELETE FROM activity WHERE file = ?1", [&key])?;
        if tool == "hermes" {
            import_hermes(&tx, &file, &key, &norm_home, &moves, &mut cache)?;
        } else {
            let cwd = if tool == "gemini" {
                gemini_cwd(&file, home)
            } else {
                None
            };
            import_file(&tx, &file, &key, tool, cwd, &norm_home, &moves, &mut cache)?;
        }
        fold(&tx, "lines")?;
        tx.execute("DELETE FROM lines", [])?;
        tx.execute(
            "INSERT OR REPLACE INTO files(path, mtime, size) VALUES (?1, ?2, ?3)",
            params![key, mtime, size],
        )?;
        files += 1;
    }

    let mut projects: Vec<String> = {
        let mut st = tx.prepare("SELECT DISTINCT project FROM activity")?;
        st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?
    };
    for root in roots {
        scan_root(Path::new(root), ROOT_DEPTH, excludes, &mut projects);
    }
    projects.sort();
    projects.dedup();
    let host = hostname();
    for p in &projects {
        let dir = Path::new(p);
        let name = dir
            .file_name()
            .map_or(p.clone(), |n| n.to_string_lossy().to_string());
        if !dir.exists() {
            // Gone: keep the last-known origin, description and git facts; they identify a moved project.
            tx.execute(
                "INSERT INTO projects(path, name, origin, description, missing, host, first_seen)
                 VALUES (?1, ?2, 'no git', '', 1, ?3, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
                 ON CONFLICT(path) DO UPDATE SET missing = 1",
                params![p, name, host],
            )?;
            continue;
        }
        let summary = description_file(dir)
            .map(|f| first_paragraph(&fs::read_to_string(f).unwrap_or_default()));
        // Upsert touches automatic columns only: tags/status/notes are the user's.
        tx.execute(
            "INSERT INTO projects(path, name, origin, description, missing, host, first_seen, stack)
             VALUES (?1, ?2, ?3, ?4, 0, ?5, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), ?6)
             ON CONFLICT(path) DO UPDATE SET name = ?2, origin = ?3, description = ?4, missing = 0, host = ?5, stack = ?6",
            params![p, name, origin(dir), summary.unwrap_or_default(), host, stack(dir)],
        )?;
    }
    // git can be slow or hang: run it with no write lock held, or the window's saves wait out the busy timeout.
    tx.commit()?;
    let repos: Vec<&String> = projects
        .iter()
        .filter(|p| Path::new(p).join(".git").exists() && !excluded(p, excludes))
        .collect();
    let health = par_map(&repos, |p| git_health(Path::new(p)));
    let present: Vec<&String> = projects
        .iter()
        .filter(|p| Path::new(p).is_dir() && !excluded(p, excludes))
        .collect();
    let sizes = par_map(&present, |p| dir_size(Path::new(p)));
    let tx = db.transaction()?;
    for (p, n) in present.iter().zip(sizes) {
        tx.execute(
            "UPDATE projects SET disk_bytes = ?2 WHERE path = ?1",
            params![p, n],
        )?;
    }
    for (p, g) in repos.iter().zip(health) {
        tx.execute(
            "UPDATE projects SET git_changed = ?2, git_unpushed = ?3, git_stashed = ?4, git_last_commit = ?5
             WHERE path = ?1",
            params![p, g.changed, g.unpushed, g.stashed, g.last],
        )?;
    }
    // Projects not seen this run (log deleted, repo removed) keep their history but get re-checked.
    let mut st = tx.prepare("SELECT path FROM projects")?;
    let all: Vec<String> = st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
    drop(st);
    for p in all {
        // No sessions, not found under a root, nothing typed by hand, folder still there: a leftover
        // (e.g. a subfolder that older versions counted as its own project). Gone folders stay, flagged missing.
        if projects.binary_search(&p).is_err() && Path::new(&p).exists() {
            tx.execute(
                "DELETE FROM projects WHERE path = ?1 AND tags = '' AND status = '' AND notes = ''
                   AND NOT EXISTS (SELECT 1 FROM activity WHERE project = ?1)",
                [&p],
            )?;
        }
        tx.execute(
            "UPDATE projects SET missing = ?2 WHERE path = ?1",
            params![p, !Path::new(&p).exists()],
        )?;
    }
    tx.commit()?;
    let visible = projects.iter().filter(|p| !excluded(p, excludes)).count();
    Ok(Stats {
        files,
        projects: visible,
    })
}

#[allow(clippy::too_many_arguments)]
fn import_file(
    tx: &Connection,
    file: &Path,
    key: &str,
    tool: &str,
    gemini_cwd: Option<String>,
    home: &str,
    moves: &[(String, String)],
    cache: &mut HashMap<String, (String, String)>,
) -> rusqlite::Result<()> {
    let Ok(f) = fs::File::open(file) else {
        return Ok(());
    };
    if tool == "gemini" && gemini_cwd.is_none() {
        return Ok(()); // project folder unknown: nothing to attribute the session to
    }
    let mut codex = Codex::default();
    let mut gemini = Gemini {
        cwd: gemini_cwd.unwrap_or_default(),
        ..Default::default()
    };
    let mut ins = tx.prepare_cached(
        "INSERT INTO lines(file, project, tool, session, ts) VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    // Folder and project each session started in; see session_project.
    let mut starts: HashMap<String, (String, String)> = HashMap::new();
    let mut resolved: HashMap<(String, String), String> = HashMap::new();
    for line in BufReader::new(f).lines() {
        // Unparseable lines (partial writes, unknown shapes) are skipped.
        let Ok(line) = line else { continue };
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let ev = match tool {
            "claude" => claude_event(&v),
            "gemini" => gemini.feed(&v),
            _ => codex.feed(&v),
        };
        let Some((cwd, session, ts)) = ev else {
            continue;
        };
        let (dir, root) = locate(&cwd, home, moves, cache);
        let start = starts
            .entry(session.clone())
            .or_insert_with(|| (dir.clone(), root.clone()));
        let project = resolved
            .entry((start.0.clone(), dir.clone()))
            .or_insert_with(|| session_project(&dir, &root, start));
        ins.execute(params![key, project.as_str(), tool, session, ts])?;
    }
    Ok(())
}

/// Hermes Agent keeps sessions in SQLite (`sessions.cwd`, `messages.timestamp` in epoch seconds).
/// Opened read-only; a locked or unreadable store is skipped, not an error.
fn import_hermes(
    tx: &Connection,
    file: &Path,
    key: &str,
    home: &str,
    moves: &[(String, String)],
    cache: &mut HashMap<String, (String, String)>,
) -> rusqlite::Result<()> {
    use rusqlite::OpenFlags;
    let Ok(src) = Connection::open_with_flags(
        file,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) else {
        return Ok(());
    };
    let rows: Vec<(String, String, String)> = match src.prepare(
        "SELECT s.id, s.cwd, strftime('%Y-%m-%dT%H:%M:%fZ', m.timestamp, 'unixepoch')
         FROM messages m JOIN sessions s ON s.id = m.session_id
         WHERE s.cwd IS NOT NULL AND s.cwd <> '' AND m.timestamp IS NOT NULL",
    ) {
        Ok(mut st) => st
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .map(|it| it.filter_map(Result::ok).collect())
            .unwrap_or_default(),
        Err(_) => return Ok(()), // schema we don't know: skip rather than fail the scan
    };
    let mut ins = tx.prepare_cached(
        "INSERT INTO lines(file, project, tool, session, ts) VALUES (?1, ?2, 'hermes', ?3, ?4)",
    )?;
    for (session, cwd, ts) in rows {
        let (_, project) = locate(&cwd, home, moves, cache);
        ins.execute(params![key, project, session, ts])?;
    }
    Ok(())
}

/// (folder, project) of a logged cwd: the folder in one spelling with merges applied, and the
/// nearest git repo around it. Cached per cwd: both touch the filesystem.
fn locate(
    cwd: &str,
    home: &str,
    moves: &[(String, String)],
    cache: &mut HashMap<String, (String, String)>,
) -> (String, String) {
    cache
        .entry(cwd.to_string())
        .or_insert_with(|| {
            let dir = apply_moves(&normalize(cwd), moves);
            let root = project_root(&dir, home);
            (dir, root)
        })
        .clone()
}

/// Project of a log line in folder `dir` (whose own repo is `root`), for a session started in
/// `start` (folder, project). Inside the start folder, plain subfolders (src, scripts) count toward
/// the start, and so does everything when the start lies in a repo. A repo inside a start folder
/// that isn't one (a clone in a scratch or workspace folder) keeps its own time; repos nested in it
/// (submodules, vendored code) count toward it. Outside the start folder, `dir`'s own repo.
fn session_project(dir: &str, root: &str, start: &(String, String)) -> String {
    let (folder, start_root) = (Path::new(&start.0), &start.1);
    let Ok(rest) = Path::new(dir).strip_prefix(folder) else {
        return root.to_string();
    };
    if Path::new(start_root).join(".git").exists() {
        return start_root.clone();
    }
    let mut p = folder.to_path_buf();
    for c in rest.components() {
        p.push(c);
        if p.join(".git").exists() {
            return p.to_string_lossy().to_string();
        }
    }
    start_root.clone()
}

/// Gemini CLI sessions: first line holds `sessionId` and `startTime`, message lines a `timestamp`.
#[derive(Default)]
struct Gemini {
    cwd: String,
    session: String,
    subagent: bool,
}

impl Gemini {
    fn feed(&mut self, v: &Value) -> Option<(String, String, String)> {
        if let Some(id) = v["sessionId"].as_str() {
            self.session = id.into();
            // Subagent sessions run inside a main session; like Claude's subagent files they aren't counted.
            self.subagent = v["kind"].as_str() == Some("subagent");
            let start = v["startTime"].as_str()?;
            return (!self.subagent)
                .then(|| (self.cwd.clone(), self.session.clone(), start.into()));
        }
        if self.session.is_empty() || self.subagent {
            return None;
        }
        Some((
            self.cwd.clone(),
            self.session.clone(),
            v["timestamp"].as_str()?.into(),
        ))
    }
}

/// Project folder of a Gemini CLI chat file `~/.gemini/tmp/<key>/chats/session-*.jsonl`:
/// from `<key>/.project_root`, else from `~/.gemini/projects.json` (path -> key).
fn gemini_cwd(file: &Path, home: &Path) -> Option<String> {
    let key_dir = file.parent()?.parent()?;
    if let Ok(root) = fs::read_to_string(key_dir.join(".project_root")) {
        let root = root.trim();
        if !root.is_empty() {
            return Some(root.to_string());
        }
    }
    let key = key_dir.file_name()?.to_str()?;
    let map: Value =
        serde_json::from_str(&fs::read_to_string(home.join(".gemini").join("projects.json")).ok()?)
            .ok()?;
    map["projects"]
        .as_object()?
        .iter()
        .find(|(_, v)| v.as_str() == Some(key))
        .map(|(path, _)| path.clone())
}

/// (cwd, session, timestamp) from one Claude Code transcript line.
fn claude_event(v: &Value) -> Option<(String, String, String)> {
    Some((
        v["cwd"].as_str()?.into(),
        v["sessionId"].as_str()?.into(),
        v["timestamp"].as_str()?.into(),
    ))
}

/// Codex rollouts state cwd/session once (session_meta) and on change (turn_context).
#[derive(Default)]
struct Codex {
    cwd: String,
    session: String,
}

impl Codex {
    fn feed(&mut self, v: &Value) -> Option<(String, String, String)> {
        let p = &v["payload"];
        match v["type"].as_str() {
            Some("session_meta") => {
                if let Some(id) = p["id"].as_str() {
                    self.session = id.into();
                }
                if let Some(c) = p["cwd"].as_str() {
                    self.cwd = c.into();
                }
            }
            Some("turn_context") => {
                if let Some(c) = p["cwd"].as_str() {
                    self.cwd = c.into();
                }
            }
            _ => {}
        }
        if self.cwd.is_empty() || self.session.is_empty() {
            return None;
        }
        Some((
            self.cwd.clone(),
            self.session.clone(),
            v["timestamp"].as_str()?.into(),
        ))
    }
}

/// One spelling per folder, so logs and the root scan agree on project keys.
pub fn normalize(p: &str) -> String {
    if let Ok(c) = fs::canonicalize(p) {
        let s = c.to_string_lossy();
        return match s.strip_prefix(r"\\?\") {
            Some(rest) if !rest.starts_with("UNC\\") => rest.to_string(),
            _ => s.to_string(),
        };
    }
    let mut s = p.trim_end_matches(['\\', '/']).to_string();
    if s.is_empty() {
        return p.to_string();
    }
    if s.as_bytes().get(1) == Some(&b':') {
        s[..1].make_ascii_uppercase();
    }
    s
}

/// Every Claude Code and Codex session log under `home`, tagged with its tool.
fn log_files(home: &Path, hermes_home: &Path) -> Vec<(&'static str, PathBuf)> {
    let mut logs = Vec::new();
    for dir in read_dirs(&home.join(".claude").join("projects")) {
        logs.extend(jsonl_in(&dir).into_iter().map(|f| ("claude", f)));
    }
    logs.extend(
        jsonl_tree(&home.join(".codex").join("sessions"))
            .into_iter()
            .map(|f| ("codex", f)),
    );
    for key_dir in read_dirs(&home.join(".gemini").join("tmp")) {
        logs.extend(
            jsonl_in(&key_dir.join("chats"))
                .into_iter()
                .map(|f| ("gemini", f)),
        );
    }
    let mut stores = vec![hermes_home.join("state.db")];
    stores.extend(
        read_dirs(&hermes_home.join("profiles"))
            .into_iter()
            .map(|d| d.join("state.db")),
    );
    logs.extend(
        stores
            .into_iter()
            .filter(|f| f.is_file())
            .map(|f| ("hermes", f)),
    );
    logs
}

/// Where Hermes Agent keeps its data: `HERMES_HOME`, else `%LOCALAPPDATA%\hermes` or `~/.hermes`.
pub fn hermes_home(home: &Path) -> PathBuf {
    std::env::var_os("HERMES_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            if cfg!(windows) {
                std::env::var_os("LOCALAPPDATA")
                    .map_or_else(|| home.join(".hermes"), |d| PathBuf::from(d).join("hermes"))
            } else {
                home.join(".hermes")
            }
        })
}

/// Rewrites a path that lies in (or is) a merged-away project to the project it was merged into.
fn apply_moves(path: &str, moves: &[(String, String)]) -> String {
    for (from, to) in moves {
        if let Ok(rest) = Path::new(path).strip_prefix(from) {
            return if rest.as_os_str().is_empty() {
                to.clone()
            } else {
                Path::new(to).join(rest).to_string_lossy().to_string()
            };
        }
    }
    path.to_string()
}

/// Nearest folder containing `.git`, else the cwd itself. The walk ends at `home` (normalized) and
/// before a folder another account owns: a `.git` planted above them must not claim your sessions.
// shortcut: a deleted repo's sessions fall back to their own cwd (e.g. repo\src), fine while folders rarely vanish.
fn project_root(cwd: &str, home: &str) -> String {
    let n = normalize(cwd);
    let mut p = Path::new(&n);
    loop {
        if p.join(".git").exists() {
            return p.to_string_lossy().to_string();
        }
        match p.parent() {
            Some(q) if p != Path::new(home) && !foreign(q) => p = q,
            _ => return n,
        }
    }
}

/// Owned by another account (Unix only). A folder that's gone isn't, so the walk passes deleted subfolders.
fn foreign(p: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        fs::metadata(p).is_ok_and(|m| m.uid() != uid())
    }
    #[cfg(not(unix))]
    {
        let _ = p;
        false
    }
}

#[cfg(unix)]
fn uid() -> u32 {
    unsafe extern "C" {
        safe fn getuid() -> u32;
    }
    getuid()
}

/// Exclude patterns match whole path segments, case-insensitive: `Temp` hides `..\Temp\..` but not `templates`.
pub fn excluded(path: &str, excludes: &[String]) -> bool {
    let segs: Vec<String> = path.split(['\\', '/']).map(str::to_lowercase).collect();
    excludes.iter().any(|e| {
        let pat: Vec<String> = e
            .split(['\\', '/'])
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase)
            .collect();
        !pat.is_empty() && segs.windows(pat.len()).any(|w| w == pat.as_slice())
    })
}

fn scan_root(dir: &Path, depth: usize, excludes: &[String], out: &mut Vec<String>) {
    if dir.join(".git").exists() {
        out.push(normalize(&dir.to_string_lossy()));
        return;
    }
    if depth == 0 {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        // file_type() doesn't follow symlinks, so link loops can't recurse.
        if !e.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let p = e.path();
        if SKIP_DIRS.iter().any(|s| e.file_name() == *s) || excluded(&p.to_string_lossy(), excludes)
        {
            continue;
        }
        scan_root(&p, depth - 1, excludes, out);
    }
}

fn read_dirs(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = fs::read_dir(dir) else {
        return vec![];
    };
    rd.flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path())
        .collect()
}

fn jsonl_in(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = fs::read_dir(dir) else {
        return vec![];
    };
    rd.flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().is_some_and(|x| x == "jsonl"))
        .collect()
}

fn jsonl_tree(dir: &Path) -> Vec<PathBuf> {
    let mut out = jsonl_in(dir);
    for d in read_dirs(dir) {
        out.extend(jsonl_tree(&d));
    }
    out
}

pub fn description_file(dir: &Path) -> Option<PathBuf> {
    // A symlink may only point inside the project: its text lands in the db and on screen.
    let inside = |f: &Path| {
        !f.is_symlink()
            || matches!((f.canonicalize(), dir.canonicalize()), (Ok(t), Ok(d)) if t.starts_with(&d))
    };
    ["README.md", "CLAUDE.md", "AGENTS.md"]
        .iter()
        .map(|f| dir.join(f))
        .find(|f| f.is_file() && inside(f))
}

/// First prose paragraph of a markdown file: skips frontmatter, headings, badges, html, tables, code.
pub fn first_paragraph(md: &str) -> String {
    let mut out: Vec<&str> = vec![];
    let mut lines = md.lines().peekable();
    if lines.peek().is_some_and(|l| l.trim() == "---") {
        lines.next();
        lines.by_ref().find(|l| l.trim() == "---");
    }
    let mut in_code = false;
    for l in lines {
        let t = l.trim();
        if t.starts_with("```") {
            in_code = !in_code;
        }
        let skip = in_code
            || t.starts_with("```")
            || t.is_empty()
            || ["#", "![", "[!", "[<", "<", "|", "---"]
                .iter()
                .any(|p| t.starts_with(p));
        if skip {
            if !out.is_empty() {
                break;
            }
            continue;
        }
        out.push(t);
    }
    plain(&out.join(" "))
}

/// Inline markdown to plain text: `[text](url)` -> `text`, drops `**`, `__` and backticks.
fn plain(s: &str) -> String {
    let s = s.replace("**", "").replace("__", "").replace('`', "");
    let mut out = String::new();
    let mut rest = s.as_str();
    while let Some(open) = rest.find('[') {
        let link = rest[open..]
            .find("](")
            .and_then(|mid| rest[open + mid..].find(')').map(|end| (mid, mid + end)));
        let Some((mid, end)) = link else { break };
        out.push_str(&rest[..open]);
        out.push_str(&rest[open + 1..open + mid]);
        rest = &rest[open + end + 1..];
    }
    out.push_str(rest);
    out
}

pub fn origin(dir: &Path) -> String {
    let Some(gitdir) = gitdir(dir) else {
        return "no git".into();
    };
    parse_origin(&fs::read_to_string(gitdir.join("config")).unwrap_or_default())
        .unwrap_or_else(|| "local only".into())
}

/// The git dir holding the repo's shared config; `None` when the folder has no `.git`.
fn gitdir(dir: &Path) -> Option<PathBuf> {
    let dotgit = dir.join(".git");
    if dotgit.is_dir() {
        return Some(dotgit);
    }
    if !dotgit.is_file() {
        return None;
    }
    // Worktrees and submodules: `.git` is a file pointing at the real git dir. Git reads it as bytes:
    // the prefix is exactly `gitdir: `, trailing newlines go, and the rest is the path as written.
    // Anything else is unknown (None), so the repo is treated as unsafe rather than checked elsewhere.
    let s = fs::read(&dotgit).ok()?;
    let target = s.strip_prefix(b"gitdir: ")?;
    let end = target
        .iter()
        .rposition(|&b| b != b'\n' && b != b'\r')
        .map_or(0, |i| i + 1);
    let target = std::str::from_utf8(&target[..end])
        .ok()
        .filter(|t| !t.is_empty())?;
    let g = dir.join(target);
    Some(match fs::read_to_string(g.join("commondir")) {
        Ok(c) => g.join(c.trim()),
        Err(_) => g,
    })
}

/// Whether git may run on this repo: its shared config must be readable as UTF-8 (git accepts other
/// bytes in comments, so a lossy read could hide a filter) and must not run programs (see `config_runs_filters`).
fn repo_config_is_safe(dir: &Path) -> bool {
    gitdir(dir)
        .and_then(|g| fs::read(g.join("config")).ok())
        .and_then(|b| String::from_utf8(b).ok())
        .is_some_and(|c| !config_runs_filters(&c))
}

/// A repo config that defines a filter, includes another file that could, or turns on worktree
/// config (a `config.worktree` that git then reads). Such a config doesn't come with a clone, only
/// with a copied folder, and `git status` would run its filter's command.
/// Git accepts several section headers on one line, so every `[` is checked, not only line starts.
fn config_runs_filters(config: &str) -> bool {
    let lower = config.to_ascii_lowercase();
    lower.split('[').skip(1).any(|s| {
        let s = s.trim_start();
        s.starts_with("filter") || s.starts_with("include")
    }) || lower.contains("worktreeconfig")
}

fn parse_origin(cfg: &str) -> Option<String> {
    let mut in_origin = false;
    for l in cfg.lines().map(str::trim) {
        if l.starts_with('[') {
            in_origin = l == "[remote \"origin\"]";
        } else if in_origin
            && let Some(("url", v)) = l.split_once('=').map(|(k, v)| (k.trim(), v.trim()))
        {
            return Some(strip_credentials(v));
        }
    }
    None
}

/// `https://user:token@host/x?token=y` -> `https://host/x`: tokens must not end up in the db or on screen.
fn strip_credentials(url: &str) -> String {
    // Query first: an `@` inside it would otherwise pass for the end of a user:token.
    let url = url.split('?').next().unwrap_or_default();
    if let Some((scheme, rest)) = url.split_once("://") {
        let host_end = rest.find('/').unwrap_or(rest.len());
        if let Some(at) = rest[..host_end].rfind('@') {
            return format!("{scheme}://{}", &rest[at + 1..]);
        }
    }
    url.to_string()
}

/// A console program run without its own window: once the GUI has no console, Windows would open one per call.
pub fn quiet_cmd(program: &str) -> std::process::Command {
    #[allow(unused_mut)]
    let mut cmd = std::process::Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

fn hostname() -> String {
    quiet_cmd("hostname")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".into())
}

#[derive(Clone, Default, Serialize)]
pub struct Row {
    pub path: String,
    pub name: String,
    pub origin: String,
    pub description: String,
    pub missing: bool,
    pub tags: String,
    pub status: String,
    pub notes: String,
    pub tools: String,
    pub sessions: i64,
    pub first_seen: String,
    pub last_active: String,
    pub active_secs: f64,
    pub week_secs: f64,
    /// `status` if set by hand, else "active" (session in the last 14 days) or "idle".
    pub shown_status: String,
    /// Files with uncommitted changes; None when unknown (not a repo, git failed, folder gone).
    pub git_changed: Option<i64>,
    /// Commits on a local branch (or a detached HEAD) that no remote has; None when unknown.
    pub git_unpushed: Option<i64>,
    /// Entries in `git stash list`; None when unknown.
    pub git_stashed: Option<i64>,
    pub git_last_commit: Option<String>,
    pub stack: String,
    /// Bytes of files in the folder (symlinks not followed); None until scanned or when the folder is gone.
    pub disk_bytes: Option<i64>,
    /// Other visible projects with the same origin repo.
    pub clones: usize,
    pub at_risk: bool,
}

const LIST_SQL: &str = "
WITH a AS (
  SELECT project, group_concat(DISTINCT tool) AS tools, count(DISTINCT tool || session) AS sessions,
    min(first) AS first, max(last) AS last, sum(secs) AS total,
    sum(CASE WHEN day >= date('now', '-6 days') THEN secs ELSE 0 END) AS week
  FROM activity GROUP BY project)
SELECT p.path, p.name, p.origin, p.description, p.missing, p.tags, p.status, p.notes,
  coalesce(a.tools, ''), coalesce(a.sessions, 0), coalesce(a.first, p.first_seen), coalesce(a.last, ''),
  coalesce(a.total, 0), coalesce(a.week, 0),
  CASE WHEN p.status <> '' THEN p.status
       WHEN julianday(a.last) >= julianday('now', '-14 days') THEN 'active' ELSE 'idle' END,
  p.git_changed, p.git_unpushed, p.git_last_commit, p.stack, p.git_stashed, p.disk_bytes
FROM projects p LEFT JOIN a ON a.project = p.path
ORDER BY coalesce(a.last, '') DESC, p.name";

/// All projects, newest activity first, excluded paths hidden (so editing excludes needs no re-import).
pub fn list(db: &Connection, excludes: &[String]) -> rusqlite::Result<Vec<Row>> {
    let mut st = db.prepare(LIST_SQL)?;
    let rows = st.query_map([], |r| {
        Ok(Row {
            path: r.get(0)?,
            name: r.get(1)?,
            origin: r.get(2)?,
            description: r.get(3)?,
            missing: r.get(4)?,
            tags: r.get(5)?,
            status: r.get(6)?,
            notes: r.get(7)?,
            tools: r.get(8)?,
            sessions: r.get(9)?,
            first_seen: r.get(10)?,
            last_active: r.get(11)?,
            active_secs: r.get(12)?,
            week_secs: r.get(13)?,
            shown_status: r.get(14)?,
            git_changed: r.get(15)?,
            git_unpushed: r.get(16)?,
            git_last_commit: r.get(17)?,
            stack: r.get(18)?,
            git_stashed: r.get(19)?,
            disk_bytes: r.get(20)?,
            clones: 0,
            at_risk: false,
        })
    })?;
    let mut rows: Vec<Row> = rows
        .filter_map(Result::ok)
        .filter(|r| !excluded(&r.path, excludes))
        .collect();
    let mut per_repo: HashMap<String, usize> = HashMap::new();
    for k in rows.iter().filter_map(|r| origin_key(&r.origin)) {
        *per_repo.entry(k).or_default() += 1;
    }
    for r in &mut rows {
        r.clones = origin_key(&r.origin).map_or(0, |k| per_repo[&k] - 1);
        r.at_risk = at_risk(r);
    }
    Ok(rows)
}

/// Short git state for tables: "3 changed, 1 unpushed", "local only", "clean", "?" when unknown.
pub fn git_label(r: &Row) -> String {
    if r.missing {
        return String::new();
    }
    if r.origin == "no git" {
        return "no git".into();
    }
    let (Some(changed), Some(unpushed)) = (r.git_changed, r.git_unpushed) else {
        return "?".into();
    };
    let mut parts = vec![];
    if changed > 0 {
        parts.push(format!("{changed} changed"));
    }
    if unpushed > 0 && r.origin != "local only" {
        parts.push(format!("{unpushed} unpushed"));
    }
    if let Some(n) = r.git_stashed.filter(|&n| n > 0) {
        parts.push(format!("{n} stashed"));
    }
    if r.origin == "local only" {
        parts.push("local only".into());
    }
    if parts.is_empty() {
        "clean".into()
    } else {
        parts.join(", ")
    }
}

/// Work that exists in one place only: no git, no remote, uncommitted changes, unpushed commits or stashes.
pub fn at_risk(r: &Row) -> bool {
    !r.missing
        && (r.origin == "no git"
            || r.origin == "local only"
            || r.git_changed.is_some_and(|n| n > 0)
            || r.git_unpushed.is_some_and(|n| n > 0)
            || r.git_stashed.is_some_and(|n| n > 0))
}

/// Same repo regardless of URL style: `git@h:a/b.git`, `https://h/a/b`, `ssh://u@h:22/a/b.git` -> `h/a/b`.
pub fn origin_key(origin: &str) -> Option<String> {
    let rest = if let Some((_, r)) = origin.split_once("://") {
        let (host, path) = r.split_once('/')?;
        let host = host.rsplit('@').next()?.split(':').next()?;
        format!("{host}/{path}")
    } else if let Some((user_host, path)) = origin.split_once(':') {
        // scp-style `git@host:a/b`; anything else without a scheme isn't a remote URL.
        if !user_host.contains('@') {
            return None;
        }
        format!("{}/{path}", user_host.rsplit('@').next()?)
    } else {
        return None;
    };
    let key = rest
        .trim_end_matches('/')
        .trim_end_matches(".git")
        .to_lowercase();
    key.contains('/').then_some(key)
}

/// `f` over `items` in parallel, in order: git is slow to start on Windows and folder walks wait on disk.
fn par_map<T: Send>(items: &[&String], f: impl Fn(&String) -> T + Sync) -> Vec<T> {
    let workers = std::thread::available_parallelism().map_or(4, |n| n.get().min(8));
    let chunk = items.len().div_ceil(workers).max(1);
    let f = &f;
    std::thread::scope(|s| {
        let handles: Vec<_> = items
            .chunks(chunk)
            .map(|c| s.spawn(move || c.iter().map(|p| f(p)).collect::<Vec<_>>()))
            .collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().expect("scan worker panicked"))
            .collect()
    })
}

/// Total bytes of the files under `dir`; symlinks are not followed, unreadable entries count as 0.
/// shortcut: walks node_modules and target too (that is the disk they use); slow on huge trees, cache by mtime if it hurts.
fn dir_size(dir: &Path) -> i64 {
    let (mut total, mut todo) = (0, vec![dir.to_path_buf()]);
    while let Some(d) = todo.pop() {
        for e in fs::read_dir(&d).into_iter().flatten().flatten() {
            match e.metadata() {
                Ok(m) if m.is_dir() => todo.push(e.path()),
                Ok(m) if m.is_file() => total += m.len() as i64,
                _ => {}
            }
        }
    }
    total
}

/// What `git` says about a repo; each field None when git couldn't tell.
#[derive(Debug, PartialEq)]
struct GitHealth {
    changed: Option<i64>,
    unpushed: Option<i64>,
    stashed: Option<i64>,
    last: Option<String>,
}

fn git_health(dir: &Path) -> GitHealth {
    // --no-optional-locks: never take index.lock in repos an agent may be working in.
    // core.fsmonitor off: a repo's own config (e.g. from an unzipped archive) could name any program to run.
    // log.showSignature off: a repo's config could turn it on and name a gpg program, which log would run.
    // status would run a filter the repo's config defines, so it's skipped there and shows `?`.
    // --ignore-submodules=dirty: no status inside submodules, whose configs aren't checked here.
    let safe = repo_config_is_safe(dir);
    let git = |args: &[&str]| {
        let out = quiet_cmd("git")
            .args([
                "--no-optional-locks",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "log.showSignature=false",
            ])
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    // Every local branch, not only the checked-out one; HEAD covers a detached checkout.
    let unpushed = git(&[
        "rev-list",
        "--count",
        "HEAD",
        "--branches",
        "--not",
        "--remotes",
    ])
    .and_then(|s| s.parse().ok());
    GitHealth {
        changed: safe
            .then(|| git(&["status", "--porcelain", "--ignore-submodules=dirty"]))
            .flatten()
            .map(|s| s.lines().count() as i64),
        unpushed,
        stashed: git(&["stash", "list"]).map(|s| s.lines().count() as i64),
        last: git(&["log", "-1", "--format=%cI"]).filter(|s| !s.is_empty()),
    }
}

/// Languages and tools, from marker files in the project folder itself.
// shortcut: only the top folder is checked, so monorepos with code in subfolders show less; recurse if that matters.
pub fn stack(dir: &Path) -> String {
    const MARKERS: [(&str, &str); 12] = [
        ("Cargo.toml", "rust"),
        ("package.json", "node"),
        ("tsconfig.json", "typescript"),
        ("pyproject.toml", "python"),
        ("requirements.txt", "python"),
        ("go.mod", "go"),
        ("pom.xml", "java"),
        ("build.gradle", "java"),
        ("Gemfile", "ruby"),
        ("composer.json", "php"),
        ("Dockerfile", "docker"),
        ("pubspec.yaml", "dart"),
    ];
    let mut found: Vec<&str> = MARKERS
        .iter()
        .filter(|(f, _)| dir.join(f).is_file())
        .map(|(_, s)| *s)
        .collect();
    let exts: Vec<String> = fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| Some(e.path().extension()?.to_string_lossy().to_lowercase()))
                .collect()
        })
        .unwrap_or_default();
    for (ext, s) in [("tf", "terraform"), ("csproj", "dotnet"), ("sln", "dotnet")] {
        if exts.iter().any(|e| e == ext) {
            found.push(s);
        }
    }
    found.dedup();
    found.join(", ")
}

/// Merge a moved or renamed project into the one it became: history moves over, empty manual fields
/// are filled from the old project, and future log lines from the old path land on the new one.
pub fn merge(db: &mut Connection, from: &str, to: &str) -> Result<(), Box<dyn std::error::Error>> {
    if from == to {
        return Err("can't merge a project into itself".into());
    }
    let tx = db.transaction()?;
    let exists: bool =
        tx.query_row("SELECT count(*) FROM projects WHERE path = ?1", [to], |r| {
            r.get(0)
        })?;
    if !exists {
        return Err(format!("{to} is not a known project").into());
    }
    tx.execute(
        "UPDATE activity SET project = ?2 WHERE project = ?1",
        [from, to],
    )?;
    tx.execute(
        "UPDATE projects SET
           tags = CASE WHEN tags = '' THEN coalesce((SELECT tags FROM projects WHERE path = ?1), '') ELSE tags END,
           status = CASE WHEN status = '' THEN coalesce((SELECT status FROM projects WHERE path = ?1), '') ELSE status END,
           notes = CASE WHEN notes = '' THEN coalesce((SELECT notes FROM projects WHERE path = ?1), '') ELSE notes END,
           first_seen = min(first_seen, coalesce((SELECT first_seen FROM projects WHERE path = ?1), first_seen))
         WHERE path = ?2",
        [from, to],
    )?;
    tx.execute("DELETE FROM projects WHERE path = ?1", [from])?;
    tx.execute(
        "UPDATE moves SET to_path = ?2 WHERE to_path = ?1",
        [from, to],
    )?;
    tx.execute(
        "INSERT OR REPLACE INTO moves(from_path, to_path) VALUES (?1, ?2)",
        [from, to],
    )?;
    Ok(tx.commit()?)
}

/// RFC 4180 CSV of the rows, for spreadsheets and other tools.
pub fn csv(rows: &[Row]) -> String {
    let q = |s: &str| {
        // A cell starting with = + - @ (or tab/CR) runs as a formula in Excel or Sheets; READMEs are untrusted.
        let s = if s.starts_with(['=', '+', '-', '@', '\t', '\r']) {
            format!("'{s}")
        } else {
            s.to_string()
        };
        if s.contains([',', '"', '\n', '\r']) {
            format!("\"{}\"", s.replace('"', "\"\""))
        } else {
            s
        }
    };
    let opt = |n: Option<i64>| n.map_or(String::new(), |n| n.to_string());
    let mut out = String::from(
        "path,name,status,tags,notes,origin,clones,stack,git_changed,git_unpushed,git_last_commit,at_risk,missing,tools,sessions,active_hours,week_hours,first_seen,last_active,description,git_stashed,disk_bytes\r\n",
    );
    for r in rows {
        let fields = [
            q(&r.path),
            q(&r.name),
            q(&r.shown_status),
            q(&r.tags),
            q(&r.notes),
            q(&r.origin),
            r.clones.to_string(),
            q(&r.stack),
            opt(r.git_changed),
            opt(r.git_unpushed),
            q(r.git_last_commit.as_deref().unwrap_or("")),
            r.at_risk.to_string(),
            r.missing.to_string(),
            q(&r.tools),
            r.sessions.to_string(),
            format!("{:.2}", r.active_secs / 3600.0),
            format!("{:.2}", r.week_secs / 3600.0),
            q(&r.first_seen),
            q(&r.last_active),
            q(&r.description),
            opt(r.git_stashed), // new columns go at the end: scripts may read columns by position
            opt(r.disk_bytes),
        ];
        out.push_str(&fields.join(","));
        out.push_str("\r\n");
    }
    out
}

pub fn save_manual(db: &Connection, r: &Row) -> rusqlite::Result<()> {
    db.execute(
        "UPDATE projects SET tags = ?2, status = ?3, notes = ?4 WHERE path = ?1",
        params![r.path, r.tags, r.status, r.notes],
    )?;
    Ok(())
}

/// A non-empty Claude Code scratchpad: `<temp>/claude/<encoded cwd>/<session id>/scratchpad`.
#[derive(Clone)]
pub struct Scratchpad {
    pub path: PathBuf,
    pub session: String,
    /// Files and folders directly inside it.
    pub items: u64,
    /// Newest change among those, UTC "YYYY-MM-DD HH:MM".
    pub modified: String,
}

/// Scratchpads per project path, newest first. The session id in the folder name links each one to
/// the project that session ran in, so it follows merges and moves like the session does.
/// shortcut: a scratchpad whose session Hangar never imported is left out; match the encoded
/// folder name against project paths if that turns out to matter.
pub fn scratchpads(db: &Connection, temp: &Path) -> HashMap<String, Vec<Scratchpad>> {
    let mut out: HashMap<String, Vec<Scratchpad>> = HashMap::new();
    for cwd in read_dirs(&temp.join("claude")) {
        for session_dir in read_dirs(&cwd) {
            let path = session_dir.join("scratchpad");
            // read_dirs skips symlinked folders; the leaf gets the same check, and in a shared
            // /tmp/claude only this user's own count.
            if !fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir()) || foreign(&path) {
                continue;
            }
            // Top level only: a scratchpad can hold tens of thousands of files (a cloned repo,
            // node_modules) and this runs on the UI thread.
            let (mut items, mut newest) = (0, 0);
            for e in fs::read_dir(&path).into_iter().flatten().flatten() {
                items += 1;
                let t = e.metadata().and_then(|m| m.modified()).ok();
                let t = t.and_then(|t| t.duration_since(UNIX_EPOCH).ok());
                newest = newest.max(t.map_or(0, |d| d.as_secs() as i64));
            }
            if items == 0 {
                continue;
            }
            let session = session_dir
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            let Ok(project) = db.query_row(
                "SELECT project FROM activity WHERE tool = 'claude' AND session = ?1 LIMIT 1",
                [&session],
                |r| r.get::<_, String>(0),
            ) else {
                continue;
            };
            let modified = db
                .query_row(
                    "SELECT strftime('%Y-%m-%d %H:%M', ?1, 'unixepoch')",
                    [newest],
                    |r| r.get(0),
                )
                .unwrap_or_default();
            out.entry(project).or_default().push(Scratchpad {
                path,
                session,
                items,
                modified,
            });
        }
    }
    for pads in out.values_mut() {
        pads.sort_by(|a, b| b.modified.cmp(&a.modified));
    }
    out
}

/// A session that can be reopened in its own tool: `claude --resume <id>` or `codex resume <id>`.
#[derive(Clone)]
pub struct Resumable {
    pub tool: String,
    pub session: String,
    /// Last activity, UTC "YYYY-MM-DD HH:MM".
    pub last: String,
    /// Folder the session started in; the project folder if that one is gone.
    pub cwd: String,
}

/// The project's newest Claude Code and Codex sessions whose log still exists, newest first.
/// Gemini CLI and Hermes Agent sessions are left out: their resume by id isn't verified.
pub fn resumable(db: &Connection, project: &str, limit: usize) -> Vec<Resumable> {
    let Ok(mut st) = db.prepare(
        "SELECT tool, session, replace(substr(max(last), 1, 16), 'T', ' '), min(file) FROM activity
         WHERE project = ?1 AND tool IN ('claude', 'codex')
         GROUP BY tool, session ORDER BY max(last) DESC",
    ) else {
        return vec![];
    };
    let rows = st.query_map([project], |r| {
        Ok::<(String, String, String, String), _>((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
    });
    rows.into_iter()
        .flatten()
        .flatten()
        .filter(|(.., file)| Path::new(file).exists()) // moved to the Trash by Clean: nothing to resume
        .take(limit)
        .map(|(tool, session, last, file)| {
            let cwd = start_cwd(Path::new(&file), &tool, &session)
                .filter(|c| Path::new(c).is_dir())
                .unwrap_or_else(|| project.to_string());
            Resumable {
                tool,
                session,
                last,
                cwd,
            }
        })
        .collect()
}

/// First folder a session logged in `file`.
fn start_cwd(file: &Path, tool: &str, session: &str) -> Option<String> {
    let mut codex = Codex::default();
    BufReader::new(fs::File::open(file).ok()?)
        .lines()
        .map_while(Result::ok)
        .filter_map(|l| serde_json::from_str::<Value>(&l).ok())
        .filter_map(|v| match tool {
            "claude" => claude_event(&v),
            _ => codex.feed(&v),
        })
        .find(|(_, s, _)| s == session)
        .map(|(cwd, ..)| cwd)
}

/// Drop these projects and their history from the database (folders and logs are untouched).
/// The caller passes the exact paths it showed, so hidden projects are never caught along.
pub fn forget(db: &mut Connection, paths: &[String]) -> rusqlite::Result<usize> {
    let tx = db.transaction()?;
    let mut n = 0;
    for p in paths {
        tx.execute("DELETE FROM activity WHERE project = ?1", [p])?;
        n += tx.execute("DELETE FROM projects WHERE path = ?1", [p])?;
    }
    tx.commit()?;
    Ok(n)
}

/// Session logs not modified in `days` days, with their total size in bytes.
pub fn old_logs(home: &Path, hermes: &Path, days: u64) -> (Vec<PathBuf>, u64) {
    let cutoff = days_ago(days);
    let mut size = 0;
    let files = log_files(home, hermes)
        .into_iter()
        .filter(|(tool, _)| *tool != "hermes") // a live SQLite store, not a log file
        .map(|(_, f)| f)
        .filter(|f| old_size(f, cutoff).inspect(|n| size += n).is_some())
        .collect();
    (files, size)
}

fn days_ago(days: u64) -> std::time::SystemTime {
    std::time::SystemTime::now() - std::time::Duration::from_secs(days * 86400)
}

/// Size of `f` if it wasn't modified since `cutoff`.
fn old_size(f: &Path, cutoff: std::time::SystemTime) -> Option<u64> {
    let m = fs::metadata(f).ok()?;
    m.modified().is_ok_and(|t| t < cutoff).then_some(m.len())
}

/// Move logs to the Recycle Bin / Trash, plus Claude's `<session>/` folder (subagents, tool results) next to each.
/// Hangar keeps the imported history, so the projects' time stays in the list. Each file's age is
/// checked again: a log written since **Find** belongs to a running session and stays.
pub fn trash_logs(files: &[PathBuf], days: u64) -> Result<usize, trash::Error> {
    let cutoff = days_ago(days);
    let files: Vec<PathBuf> = files
        .iter()
        .filter(|f| old_size(f, cutoff).is_some())
        .cloned()
        .collect();
    if files.is_empty() {
        return Ok(0);
    }
    let mut all = files.clone();
    all.extend(
        files
            .iter()
            .map(|f| f.with_extension(""))
            .filter(|d| d.is_dir()),
    );
    trash::delete_all(&all)?;
    Ok(files.len())
}

/// Why a project folder must not be trashed, if it mustn't: home, its parents, a scan root, the AI
/// tools' own data, private folders (`~/.ssh`, AppData, `~/Library`, Hangar's data) or Documents itself.
/// Every path is normalized first: a root typed as `c:\projects` must still protect `C:\Projects`.
pub fn delete_guard(
    path: &str,
    home: &Path,
    roots: &[String],
    data: &Path,
) -> Option<&'static str> {
    let n = |p: &Path| PathBuf::from(normalize(&p.to_string_lossy()));
    let (p, home, data) = (n(Path::new(path)), n(home), n(data));
    // The same tool folders log_files reads.
    let tool_data = [
        home.join(".claude"),
        home.join(".codex"),
        home.join(".gemini"),
        n(&hermes_home(&home)),
    ];
    let private = [
        home.join(".ssh"),
        home.join("AppData"),
        home.join("Library"),
        data.clone(),
    ];
    // Projects often live inside Documents, so only the folder itself (and above) is refused.
    let holders = [home.join("Documents"), data];
    if !p.is_dir() {
        Some("folder doesn't exist")
    } else if home.starts_with(&p) || p.parent().is_none() {
        Some("this is your home folder or one of its parents")
    } else if roots.iter().any(|r| n(Path::new(r)).starts_with(&p)) {
        Some("this is (a parent of) a scan root")
    } else if tool_data.iter().any(|d| p.starts_with(d)) {
        Some("this is AI tool data")
    } else if private.iter().any(|d| p.starts_with(d)) {
        Some("this is private or app data")
    } else if holders.iter().any(|d| d.starts_with(&p)) {
        Some("this is (a parent of) Documents or Hangar's data")
    } else {
        None
    }
}

/// Move a project folder to the Recycle Bin / Trash. The guard runs again here, not only when the button is shown.
pub fn trash_folder(path: &str, home: &Path, roots: &[String], data: &Path) -> Result<(), String> {
    if let Some(why) = delete_guard(path, home, roots, data) {
        return Err(why.to_string());
    }
    trash::delete(path).map_err(|e| e.to_string())
}

/// Delete a project folder for good, past the Recycle Bin / Trash. Same guard as `trash_folder`.
pub fn delete_folder(path: &str, home: &Path, roots: &[String], data: &Path) -> Result<(), String> {
    if let Some(why) = delete_guard(path, home, roots, data) {
        return Err(why.to_string());
    }
    fs::remove_dir_all(path).map_err(|e| e.to_string())
}

/// Move a project folder into `dest` and let its record, history and old-path alias follow.
/// Returns the new path. Same guard as `trash_folder`: the source leaves its place either way.
pub fn move_folder(
    db: &mut Connection,
    path: &str,
    dest: &str,
    home: &Path,
    roots: &[String],
    data: &Path,
) -> Result<String, String> {
    if let Some(why) = delete_guard(path, home, roots, data) {
        return Err(why.to_string());
    }
    let dest = PathBuf::from(normalize(dest.trim()));
    let name = Path::new(path).file_name().ok_or("folder has no name")?;
    let target = dest.join(name);
    if !dest.is_dir() {
        return Err(format!("{} is not a folder", dest.display()));
    }
    if dest.starts_with(normalize(path)) {
        return Err("can't move a folder into itself".into());
    }
    // rename would replace an empty folder on Unix.
    if target.exists() {
        return Err(format!("{} already exists", target.display()));
    }
    let to = normalize(&target.to_string_lossy());
    // A record left at `to` (its folder was removed earlier) would fail the UPDATE after the rename.
    let taken: bool = db
        .query_row(
            "SELECT count(*) FROM projects WHERE path = ?1",
            [&to],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    if taken {
        return Err(format!(
            "Hangar already has a record at {to}; move the folder by hand and use Merge into…"
        ));
    }
    // shortcut: rename only, so a move to another drive or volume fails; add copy + delete if users ask.
    fs::rename(path, &target).map_err(|e| e.to_string())?;
    let moved = |e: String| {
        format!("moved to {to}, but Hangar's record didn't follow ({e}); use Merge into…")
    };
    db.execute(
        "UPDATE projects SET path = ?2, missing = 0 WHERE path = ?1",
        [path, &to],
    )
    .map_err(|e| moved(e.to_string()))?;
    // The row is already at `to`; merge moves the history and records the alias.
    merge(db, path, &to).map_err(|e| moved(e.to_string()))?;
    Ok(to)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delete_guard_protects_home_and_roots() {
        let home = std::env::temp_dir();
        let root = home.join("hangar-guard-root");
        let proj = root.join("proj");
        fs::create_dir_all(&proj).unwrap();
        let roots = vec![root.to_string_lossy().to_string()];
        let data = home.join("hangar-guard-data");
        let s = |p: &Path| p.to_string_lossy().to_string();
        assert!(delete_guard(&s(&home), &home, &roots, &data).is_some());
        assert!(delete_guard(&s(home.parent().unwrap()), &home, &roots, &data).is_some());
        assert!(delete_guard(&s(&root), &home, &roots, &data).is_some());
        assert!(delete_guard(&s(&home.join(".claude").join("x")), &home, &roots, &data).is_some());
        let gemini = home.join(".gemini").join("x");
        fs::create_dir_all(&gemini).unwrap();
        assert!(delete_guard(&s(&gemini), &home, &roots, &data).is_some());
        if cfg!(windows) {
            // A root typed in another case still protects the folder.
            let lower = vec![s(&root).to_lowercase()];
            assert!(delete_guard(&s(&root), &home, &lower, &data).is_some());
        }
        assert_eq!(delete_guard(&s(&proj), &home, &roots, &data), None);
        fs::remove_dir_all(&root).unwrap();
        fs::remove_dir_all(&gemini).unwrap();
    }

    #[test]
    fn delete_guard_protects_private_folders() {
        let home = std::env::temp_dir().join("hangar-guard-home");
        let _ = fs::remove_dir_all(&home);
        let data = home.join(".local").join("share").join("hangar");
        let s = |p: &Path| p.to_string_lossy().to_string();
        let refused = [
            home.join(".ssh"),
            home.join("AppData").join("Roaming").join("x"),
            home.join("Library").join("x"),
            home.join("Documents"),
            data.clone(),
            home.join(".local").join("share"), // holds Hangar's data
        ];
        for p in &refused {
            fs::create_dir_all(p).unwrap();
            assert!(
                delete_guard(&s(p), &home, &[], &data).is_some(),
                "{}",
                p.display()
            );
        }
        // A project inside Documents is still yours to delete.
        let proj = home.join("Documents").join("proj");
        fs::create_dir_all(&proj).unwrap();
        assert_eq!(delete_guard(&s(&proj), &home, &[], &data), None);
        // The guard runs again when the folder is trashed: a refused folder stays.
        assert!(trash_folder(&s(&data), &home, &[], &data).is_err());
        assert!(data.is_dir());
        assert!(delete_folder(&s(&data), &home, &[], &data).is_err());
        assert!(data.is_dir());
        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn delete_folder_removes_read_only_files() {
        let home = std::env::temp_dir().join("hangar-delete-home");
        let _ = fs::remove_dir_all(&home);
        let objects = home.join("proj").join(".git").join("objects");
        fs::create_dir_all(&objects).unwrap();
        // git writes its objects read-only; on Windows that can stop a delete halfway.
        let obj = objects.join("ab");
        fs::write(&obj, "x").unwrap();
        let mut perm = fs::metadata(&obj).unwrap().permissions();
        perm.set_readonly(true);
        fs::set_permissions(&obj, perm).unwrap();
        let proj = normalize(&home.join("proj").to_string_lossy());
        delete_folder(&proj, &home, &[], &home.join("data")).unwrap();
        assert!(!Path::new(&proj).exists());
        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn move_folder_moves_record_history_and_alias() {
        let home = std::env::temp_dir().join("hangar-move-home");
        let _ = fs::remove_dir_all(&home);
        let (src, dest) = (home.join("old").join("app"), home.join("new"));
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&dest).unwrap();
        let data = home.join("data");
        let from = normalize(&src.to_string_lossy());
        let mut db = test_db();
        add_project(&db, &from, "no git");
        db.execute("UPDATE projects SET tags = 'keep' WHERE path = ?1", [&from])
            .unwrap();
        db.execute(
            "INSERT INTO lines VALUES ('f',?1,'claude','s','2026-01-01T00:00:00.000Z')",
            [&from],
        )
        .unwrap();
        fold(&db, "lines").unwrap();
        let d = dest.to_string_lossy().to_string();
        // Into itself, into a folder inside itself, or onto an existing folder: refused, nothing moves.
        let sub = src.join("sub");
        fs::create_dir_all(&sub).unwrap();
        let err = move_folder(&mut db, &from, &from, &home, &[], &data).unwrap_err();
        assert!(err.contains("into itself"), "{err}");
        let err =
            move_folder(&mut db, &from, &sub.to_string_lossy(), &home, &[], &data).unwrap_err();
        assert!(err.contains("into itself"), "{err}");
        assert!(src.is_dir() && sub.is_dir());
        fs::create_dir_all(dest.join("app")).unwrap();
        let err = move_folder(&mut db, &from, &d, &home, &[], &data).unwrap_err();
        assert!(err.contains("already exists"), "{err}");
        assert!(src.is_dir());
        fs::remove_dir(dest.join("app")).unwrap();

        let to = move_folder(&mut db, &from, &d, &home, &[], &data).unwrap();
        assert!(!src.exists() && Path::new(&to).is_dir());
        let rows = list(&db, &[]).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            (
                rows[0].path.as_str(),
                rows[0].tags.as_str(),
                rows[0].sessions
            ),
            (to.as_str(), "keep", 1)
        );
        let alias: String = db
            .query_row(
                "SELECT to_path FROM moves WHERE from_path = ?1",
                [&from],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(alias, to);
        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn move_folder_refuses_destination_record() {
        let home = std::env::temp_dir().join("hangar-move-record-home");
        let _ = fs::remove_dir_all(&home);
        let (src, dest) = (home.join("old").join("app"), home.join("new"));
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&dest).unwrap();
        let data = home.join("data");
        let from = normalize(&src.to_string_lossy());
        let mut db = test_db();
        add_project(&db, &from, "no git");
        let d = dest.to_string_lossy().to_string();
        // A record left by a folder removed earlier, at the path the move would take. Spelled as
        // move_folder spells it: dest is canonicalized there (Windows short names, macOS /var symlink).
        let taken = normalize(&PathBuf::from(normalize(&d)).join("app").to_string_lossy());
        add_project(&db, &taken, "no git");
        assert!(move_folder(&mut db, &from, &d, &home, &[], &data).is_err());
        assert!(src.is_dir() && !dest.join("app").exists());
        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn trash_logs_skips_logs_written_since_find() {
        let dir = std::env::temp_dir().join("hangar-trash-logs-test");
        fs::create_dir_all(&dir).unwrap();
        let log = dir.join("live.jsonl");
        fs::write(&log, "{}").unwrap(); // just written: a running session
        assert_eq!(trash_logs(std::slice::from_ref(&log), 7).unwrap(), 0);
        assert!(log.exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn project_root_stops_at_home() {
        let base = std::env::temp_dir().join("hangar-root-home-test");
        let _ = fs::remove_dir_all(&base);
        let work = base.join("home").join("work").join("src");
        let outside = base.join("out").join("proj");
        for d in [base.join(".git"), work.clone(), outside.join(".git")] {
            fs::create_dir_all(d).unwrap();
        }
        let s = |p: &Path| normalize(&p.to_string_lossy());
        let home = s(&base.join("home"));
        // A .git above home doesn't claim the sessions under it.
        assert_eq!(project_root(&s(&work), &home), s(&work));
        // Outside home the nearest repo still counts, also from a subfolder that's gone.
        let gone = Path::new(&s(&outside)).join("gone").join("x");
        assert_eq!(project_root(&s(&gone), &home), s(&outside));
        fs::remove_dir_all(&base).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn scratchpads_skip_links_and_other_users() {
        let temp = std::env::temp_dir().join("hangar-scratch-link-test");
        let _ = fs::remove_dir_all(&temp);
        let elsewhere = temp.join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        fs::write(elsewhere.join("a.txt"), "x").unwrap();
        let session = temp.join("claude").join("-p").join("s1");
        fs::create_dir_all(&session).unwrap();
        std::os::unix::fs::symlink(&elsewhere, session.join("scratchpad")).unwrap();
        let db = test_db();
        db.execute(
            "INSERT INTO lines VALUES ('f', '/p', 'claude', 's1', '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
        fold(&db, "lines").unwrap();
        assert!(scratchpads(&db, &temp).is_empty());
        // `/` belongs to root: someone else, unless the tests run as root.
        assert_eq!(foreign(Path::new("/")), uid() != 0);
        assert!(!foreign(&temp));
        fs::remove_dir_all(&temp).unwrap();
    }

    #[test]
    fn status_and_line_history_migrate() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(SCHEMA).unwrap();
        // v0.5 and older kept one row per log line in `events`.
        db.execute_batch("CREATE TABLE events(file, project, tool, session, ts)")
            .unwrap();
        for (p, status) in [("/old", "active"), ("/paused", "paused")] {
            db.execute(
                "INSERT INTO projects(path, name, origin, description, missing, host, first_seen, status) VALUES (?1,'n','','',0,'h','',?2)",
                [p, status],
            )
            .unwrap();
        }
        for ago in ["-10 minutes", "-5 minutes"] {
            db.execute(
                "INSERT INTO events VALUES ('f','/recent','claude','s',strftime('%Y-%m-%dT%H:%M:%fZ','now',?1))",
                [ago],
            )
            .unwrap();
        }
        db.execute(
            "INSERT INTO projects(path, name, origin, description, missing, host, first_seen) VALUES ('/recent','n','','',0,'h','')",
            [],
        )
        .unwrap();
        migrate(&db).unwrap();
        let rows: HashMap<String, Row> = list(&db, &[])
            .unwrap()
            .into_iter()
            .map(|r| (r.path.clone(), r))
            .collect();
        assert_eq!(rows["/old"].shown_status, "idle");
        assert_eq!(rows["/paused"].shown_status, "paused");
        assert_eq!(rows["/recent"].shown_status, "active");
        // The 5 minutes between the two old lines survive the fold, in total and in the last 7 days.
        assert!((rows["/recent"].active_secs - 300.0).abs() < 1.0);
        assert!((rows["/recent"].week_secs - 300.0).abs() < 1.0);
        assert_eq!(rows["/recent"].sessions, 1);
    }

    fn test_db() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        init(&db).unwrap();
        db
    }

    fn add_project(db: &Connection, path: &str, origin: &str) {
        db.execute(
            "INSERT INTO projects(path, name, origin, description, missing, host, first_seen) VALUES (?1,'n',?2,'',0,'h','2026-01-01')",
            [path, origin],
        )
        .unwrap();
    }

    #[test]
    fn migration_from_v1_adds_columns() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(SCHEMA).unwrap();
        db.execute_batch("PRAGMA user_version = 1;").unwrap();
        add_project(&db, "/p", "no git");
        migrate(&db).unwrap();
        migrate(&db).unwrap(); // idempotent: a second launch must not fail on duplicate columns
        let v: i64 = db
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v, VERSION);
        assert_eq!(list(&db, &[]).unwrap()[0].git_changed, None);
    }

    #[test]
    fn migration_to_v4_reimports_only_logs_with_history() {
        let db = test_db();
        db.execute_batch(
            "PRAGMA user_version = 3;
             INSERT INTO files VALUES ('kept', 1, 1), ('forgotten', 1, 1);
             INSERT INTO lines VALUES ('kept','/p','claude','s','2026-01-01T00:00:00.000Z');",
        )
        .unwrap();
        fold(&db, "lines").unwrap();
        migrate(&db).unwrap();
        let left: Vec<String> = db
            .prepare("SELECT path FROM files")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(left, ["forgotten"]);
    }

    #[test]
    fn origin_keys_match_across_url_styles() {
        let key = Some("github.com/acme/app".to_string());
        for url in [
            "git@github.com:acme/app.git",
            "https://github.com/acme/app",
            "https://github.com/Acme/App.git/",
            "ssh://git@github.com:22/acme/app.git",
            "https://user:tok@github.com/acme/app.git",
        ] {
            assert_eq!(origin_key(url), key, "{url}");
        }
        assert_eq!(origin_key("local only"), None);
        assert_eq!(origin_key("no git"), None);
        assert_eq!(origin_key(r"C:\repos\app.git"), None);
    }

    #[test]
    fn clones_and_risk_are_computed() {
        let db = test_db();
        add_project(&db, "/a", "git@github.com:acme/app.git");
        add_project(&db, "/b", "https://github.com/acme/app");
        add_project(&db, "/c", "local only");
        db.execute(
            "UPDATE projects SET git_changed = 0, git_unpushed = 2 WHERE path = '/a'",
            [],
        )
        .unwrap();
        db.execute(
            "UPDATE projects SET git_changed = 0, git_unpushed = 0 WHERE path = '/b'",
            [],
        )
        .unwrap();
        let rows: HashMap<String, Row> = list(&db, &[])
            .unwrap()
            .into_iter()
            .map(|r| (r.path.clone(), r))
            .collect();
        assert_eq!(
            (rows["/a"].clones, rows["/b"].clones, rows["/c"].clones),
            (1, 1, 0)
        );
        assert!(rows["/a"].at_risk && !rows["/b"].at_risk && rows["/c"].at_risk);
        assert_eq!(git_label(&rows["/a"]), "2 unpushed");
        assert_eq!(git_label(&rows["/b"]), "clean");
        assert_eq!(git_label(&rows["/c"]), "?");
    }

    #[test]
    fn merge_moves_history_and_aliases_old_paths() {
        let mut db = test_db();
        add_project(&db, "/old/app", "https://h/a/app");
        add_project(&db, "/new/app", "https://h/a/app");
        db.execute(
            "UPDATE projects SET tags = 'keep', first_seen = '2025-01-01' WHERE path = '/old/app'",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO lines VALUES ('f','/old/app','claude','s','2026-01-01T00:00:00.000Z')",
            [],
        )
        .unwrap();
        fold(&db, "lines").unwrap();
        merge(&mut db, "/old/app", "/new/app").unwrap();
        let rows = list(&db, &[]).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            (
                rows[0].path.as_str(),
                rows[0].tags.as_str(),
                rows[0].sessions
            ),
            ("/new/app", "keep", 1)
        );
        assert_eq!(rows[0].first_seen, "2026-01-01T00:00:00.000Z"); // from activity, which moved over
        let moves = vec![("/old/app".to_string(), "/new/app".to_string())];
        assert_eq!(
            Path::new(&apply_moves("/old/app/src", &moves)),
            Path::new("/new/app/src")
        );
        assert_eq!(apply_moves("/old/app", &moves), "/new/app");
        assert_eq!(apply_moves("/old/apple", &moves), "/old/apple");
        assert!(merge(&mut db, "/new/app", "/new/app").is_err());
        // A later merge of the target keeps the chain pointing at the final project.
        add_project(&db, "/final/app", "https://h/a/app");
        merge(&mut db, "/new/app", "/final/app").unwrap();
        let to: String = db
            .query_row(
                "SELECT to_path FROM moves WHERE from_path = '/old/app'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(to, "/final/app");
    }

    #[test]
    fn csv_quotes_awkward_fields() {
        let db = test_db();
        add_project(&db, "/p", "no git");
        db.execute(
            "UPDATE projects SET notes = 'a, \"b\"' || char(10) || 'c' WHERE path = '/p'",
            [],
        )
        .unwrap();
        let out = csv(&list(&db, &[]).unwrap());
        assert!(out.contains("\"a, \"\"b\"\"\nc\""), "{out}");
        assert_eq!(out.matches("\r\n").count(), 2);
    }

    #[test]
    fn csv_cells_never_start_a_formula() {
        let db = test_db();
        add_project(&db, "/p", "no git");
        db.execute(
            "UPDATE projects SET notes = '=HYPERLINK(\"x\")', tags = '@a', description = '-1+2' WHERE path = '/p'",
            [],
        )
        .unwrap();
        let out = csv(&list(&db, &[]).unwrap());
        assert!(out.contains("\"'=HYPERLINK(\"\"x\"\")\""), "{out}");
        assert!(out.contains(",'@a,") && out.contains(",'-1+2,"), "{out}");
    }

    #[test]
    fn scratchpads_attach_to_their_session_project() {
        let temp = std::env::temp_dir().join("hangar-scratch-test");
        let _ = fs::remove_dir_all(&temp);
        let pad = temp
            .join("claude")
            .join("C--p")
            .join("s1")
            .join("scratchpad");
        fs::create_dir_all(pad.join("sub")).unwrap();
        fs::write(pad.join("sub").join("a.txt"), "hello").unwrap();
        fs::create_dir_all(
            temp.join("claude")
                .join("C--p")
                .join("s2")
                .join("scratchpad"),
        )
        .unwrap(); // empty: left out
        let db = test_db();
        db.execute(
            "INSERT INTO lines VALUES ('f', '/p', 'claude', 's1', '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
        fold(&db, "lines").unwrap();
        let found = scratchpads(&db, &temp);
        let pads = &found["/p"];
        assert_eq!(pads.len(), 1);
        assert_eq!((pads[0].session.as_str(), pads[0].items), ("s1", 1));
        assert_eq!(pads[0].modified.len(), 16);
        fs::remove_dir_all(&temp).unwrap();
    }

    #[test]
    fn resumable_sessions_start_where_they_started() {
        let home = std::env::temp_dir().join("hangar-resume-test");
        let _ = fs::remove_dir_all(&home);
        let repo = home.join("repo");
        let sub = repo.join("src");
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::create_dir_all(&sub).unwrap();
        let logs = home.join(".claude").join("projects").join("repo");
        fs::create_dir_all(&logs).unwrap();
        let line = |cwd: &Path, session: &str, ts: &str| {
            serde_json::json!({"cwd": cwd.to_string_lossy(), "sessionId": session, "timestamp": ts})
                .to_string()
        };
        // Started in a subfolder, then moved to the repo root; an older session from the root.
        fs::write(
            logs.join("new.jsonl"),
            [
                line(&sub, "new", "2026-01-02T10:00:00.000Z"),
                line(&repo, "new", "2026-01-02T10:05:00.000Z"),
            ]
            .join("\n"),
        )
        .unwrap();
        fs::write(
            logs.join("old.jsonl"),
            line(&repo, "old", "2026-01-01T10:00:00.000Z"),
        )
        .unwrap();
        let mut db = test_db();
        run(&mut db, &home, &home.join(".hermes"), &[], &[]).unwrap();
        let project = normalize(&repo.to_string_lossy());
        let got = resumable(&db, &project, 5);
        let ids: Vec<&str> = got.iter().map(|r| r.session.as_str()).collect();
        assert_eq!(ids, ["new", "old"]);
        assert_eq!(got[0].cwd, sub.to_string_lossy());
        assert_eq!(got[0].last, "2026-01-02 10:05");
        // A log moved to the Trash can't be resumed.
        fs::remove_file(logs.join("old.jsonl")).unwrap();
        assert_eq!(resumable(&db, &project, 5).len(), 1);
        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn forget_drops_only_the_given_projects() {
        let mut db = test_db();
        for p in ["/gone", "/gone-but-hidden"] {
            add_project(&db, p, "no git");
            db.execute(
                "INSERT INTO lines VALUES ('f', ?1, 'claude', 's', '2026-01-01T00:00:00Z')",
                [p],
            )
            .unwrap();
        }
        fold(&db, "lines").unwrap();
        db.execute("UPDATE projects SET missing = 1", []).unwrap();
        assert_eq!(forget(&mut db, &["/gone".to_string()]).unwrap(), 1);
        let left: Vec<String> = list(&db, &[])
            .unwrap()
            .into_iter()
            .map(|r| r.path)
            .collect();
        assert_eq!(left, ["/gone-but-hidden"]);
        let n: i64 = db
            .query_row(
                "SELECT count(*) FROM activity WHERE project = '/gone'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn sessions_count_toward_their_start_folder() {
        let home = std::env::temp_dir().join("hangar-start-test");
        let _ = fs::remove_dir_all(&home);
        let scratch = home.join("temp3");
        let notes = scratch.join("notes");
        let clone = scratch.join("BitNet");
        let nested = clone.join("3rdparty").join("llama");
        let other = home.join("other");
        for d in [&clone, &nested, &other] {
            fs::create_dir_all(d.join(".git")).unwrap();
        }
        fs::create_dir_all(&notes).unwrap();
        let logs = home.join(".claude").join("projects").join("temp3");
        fs::create_dir_all(&logs).unwrap();
        let line = |cwd: &Path, ts: &str| {
            serde_json::json!({"cwd": cwd.to_string_lossy(), "sessionId": "s", "timestamp": ts})
                .to_string()
        };
        // Started in a scratch folder: a plain subfolder, a clone, a repo nested in the clone,
        // then a repo outside the start folder.
        fs::write(
            logs.join("s.jsonl"),
            [
                line(&scratch, "2026-01-01T10:00:00.000Z"),
                line(&notes, "2026-01-01T10:02:00.000Z"),
                line(&clone, "2026-01-01T10:05:00.000Z"),
                line(&nested, "2026-01-01T10:07:00.000Z"),
                line(&other, "2026-01-01T10:08:00.000Z"),
            ]
            .join("\n"),
        )
        .unwrap();
        let mut db = test_db();
        let n = |p: &Path| normalize(&p.to_string_lossy());
        // What older versions left behind: every folder as a project of its own.
        for p in [&notes, &nested] {
            add_project(&db, &n(p), "no git");
        }
        run(&mut db, &home, &home.join(".hermes"), &[], &[]).unwrap();
        let rows: HashMap<String, Row> = list(&db, &[])
            .unwrap()
            .into_iter()
            .map(|r| (r.path.clone(), r))
            .collect();
        let mut paths: Vec<&String> = rows.keys().collect();
        paths.sort();
        let mut want = [n(&scratch), n(&clone), n(&other)];
        want.sort();
        assert_eq!(paths, want.iter().collect::<Vec<_>>());
        assert!((rows[&n(&scratch)].active_secs - 120.0).abs() < 0.01);
        assert!((rows[&n(&clone)].active_secs - 300.0).abs() < 0.01);
        assert_eq!(rows[&n(&other)].sessions, 1);
        // A leftover with something typed by hand is kept.
        add_project(&db, &n(&notes), "no git");
        db.execute(
            "UPDATE projects SET notes = 'mine' WHERE path = ?1",
            [n(&notes)],
        )
        .unwrap();
        run(&mut db, &home, &home.join(".hermes"), &[], &[]).unwrap();
        assert!(list(&db, &[]).unwrap().iter().any(|r| r.path == n(&notes)));
        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn missing_folder_keeps_last_known_facts() {
        let home = std::env::temp_dir().join("hangar-missing-test");
        let gone = home.join("gone-project");
        let _ = fs::remove_dir_all(&home);
        fs::create_dir_all(&home).unwrap();
        let mut db = test_db();
        add_project(&db, &gone.to_string_lossy(), "https://h/a/gone");
        db.execute(
            "UPDATE projects SET description = 'kept' WHERE missing = 0",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO lines VALUES ('f', ?1, 'claude', 's', '2026-01-01T00:00:00.000Z')",
            [gone.to_string_lossy()],
        )
        .unwrap();
        fold(&db, "lines").unwrap();
        db.execute("DELETE FROM lines", []).unwrap();
        run(&mut db, &home, &home.join(".hermes"), &[], &[]).unwrap();
        let rows = list(&db, &[]).unwrap();
        let r = rows
            .iter()
            .find(|r| r.path == gone.to_string_lossy())
            .unwrap();
        assert!(r.missing);
        assert_eq!(
            (r.origin.as_str(), r.description.as_str()),
            ("https://h/a/gone", "kept")
        );
        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn disk_size_sums_files_and_migration_adds_column() {
        let dir = std::env::temp_dir().join("hangar-disk-size-test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(dir.join("a.txt"), "12345").unwrap();
        fs::write(dir.join("sub").join("b.txt"), "123").unwrap();
        assert_eq!(dir_size(&dir), 8);
        assert_eq!(dir_size(&dir.join("nope")), 0);
        fs::remove_dir_all(&dir).unwrap();

        // a v5 database: every column up to git_stashed, no disk_bytes yet
        let db = test_db();
        db.execute_batch("ALTER TABLE projects DROP COLUMN disk_bytes; PRAGMA user_version = 5;")
            .unwrap();
        add_project(&db, "/p", "no git");
        migrate(&db).unwrap();
        db.execute("UPDATE projects SET disk_bytes = 42", [])
            .unwrap();
        assert_eq!(list(&db, &[]).unwrap()[0].disk_bytes, Some(42));
        assert!(csv(&list(&db, &[]).unwrap()).contains(",disk_bytes\r\n"));
    }

    #[test]
    fn git_health_skips_status_when_the_repo_config_defines_a_filter() {
        let dir = std::env::temp_dir().join("hangar-git-filter-test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(&dir)
            .output()
            .unwrap();
        fs::write(dir.join("a.txt"), "a").unwrap();
        assert_eq!(git_health(&dir).changed, Some(1));

        // What a zipped repo can carry: a filter command in its own config.
        let config = dir.join(".git").join("config");
        let mut text = fs::read_to_string(&config).unwrap();
        text.push_str("[filter \"x\"]\n\tclean = echo run-me\n");
        fs::write(&config, &text).unwrap();
        let health = git_health(&dir);
        assert_eq!((health.changed, health.stashed), (None, Some(0)));

        assert!(config_runs_filters("  [Include]\n\tpath = /elsewhere\n"));
        assert!(config_runs_filters("[includeIf \"gitdir:~/\"]\n"));
        assert!(!config_runs_filters(
            "[core]\n\tfilemode = false\n[remote \"origin\"]\n"
        ));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn gitdir_reads_the_gitfile_the_way_git_does() {
        let dir = std::env::temp_dir().join("hangar-gitfile-test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("real")).unwrap();
        let gitfile = dir.join(".git");
        let read = |bytes: &[u8]| {
            fs::write(&gitfile, bytes).unwrap();
            gitdir(&dir)
        };
        assert_eq!(read(b"gitdir: real\r\n"), Some(dir.join("real")));
        assert_eq!(read(b"gitdir:real\n"), None);
        assert_eq!(read(b"gitdir: real  \n"), Some(dir.join("real  ")));
        assert_eq!(read(b"gitdir: \xff\n"), None);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn git_health_skips_status_when_a_section_header_shares_a_line() {
        let dir = std::env::temp_dir().join("hangar-git-header-test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(&dir)
            .output()
            .unwrap();
        fs::write(dir.join("a.txt"), "a").unwrap();
        let config = dir.join(".git").join("config");
        let mut text = fs::read_to_string(&config).unwrap();
        text.push_str("[core][filter \"x\"]\n\tclean = echo run-me\n");
        fs::write(&config, &text).unwrap();
        assert_eq!(git_health(&dir).changed, None);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn git_health_skips_status_when_the_config_is_not_utf8() {
        let dir = std::env::temp_dir().join("hangar-git-bytes-test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(&dir)
            .output()
            .unwrap();
        fs::write(dir.join("a.txt"), "a").unwrap();
        let config = dir.join(".git").join("config");
        let mut bytes = fs::read(&config).unwrap();
        bytes.extend_from_slice(b"# \xff\n[filter \"x\"]\n\tclean = echo run-me\n");
        fs::write(&config, &bytes).unwrap();
        assert_eq!(git_health(&dir).changed, None);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn git_health_skips_status_when_worktree_config_is_enabled() {
        let dir = std::env::temp_dir().join("hangar-git-worktree-test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(&dir)
            .output()
            .unwrap();
        fs::write(dir.join("a.txt"), "a").unwrap();
        let config = dir.join(".git").join("config");
        let mut text = fs::read_to_string(&config).unwrap();
        text.push_str("[extensions]\n\tworktreeConfig = true\n");
        fs::write(&config, &text).unwrap();
        fs::write(
            dir.join(".git").join("config.worktree"),
            "[filter \"x\"]\n\tclean = echo run-me\n",
        )
        .unwrap();
        assert_eq!(git_health(&dir).changed, None);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn git_health_reads_a_real_repo() {
        let dir = std::env::temp_dir().join("hangar-git-health-test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .args([
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@t",
                    "-c",
                    "commit.gpgsign=false",
                    "-C",
                ])
                .arg(&dir)
                .args(args)
                .output()
                .unwrap()
        };
        git(&["init", "-q"]);
        fs::write(dir.join("a.txt"), "a").unwrap();
        git(&["add", "a.txt"]);
        git(&["commit", "-q", "-m", "one"]);
        // An unpushed commit on a branch that isn't checked out, and a stash.
        git(&["branch", "side"]);
        git(&["checkout", "-q", "side"]);
        fs::write(dir.join("c.txt"), "c").unwrap();
        git(&["add", "c.txt"]);
        git(&["commit", "-q", "-m", "two"]);
        git(&["checkout", "-q", "-"]);
        fs::write(dir.join("a.txt"), "changed").unwrap();
        git(&["stash", "-q"]);
        fs::write(dir.join("b.txt"), "b").unwrap();
        let g = git_health(&dir);
        assert_eq!(
            (g.changed, g.unpushed, g.stashed),
            (Some(1), Some(2), Some(1))
        );
        assert!(g.last.is_some());
        let none = GitHealth {
            changed: None,
            unpushed: None,
            stashed: None,
            last: None,
        };
        assert_eq!(git_health(&dir.join("nope")), none);
        // A scan writes the same facts, though git runs outside its write transaction.
        let mut db = test_db();
        let root = dir.to_string_lossy().to_string();
        run(
            &mut db,
            &dir.join("home"),
            &dir.join("hermes"),
            &[root],
            &[],
        )
        .unwrap();
        let rows = list(&db, &[]).unwrap();
        assert_eq!(
            (
                rows[0].git_changed,
                rows[0].git_unpushed,
                rows[0].git_stashed
            ),
            (Some(1), Some(2), Some(1))
        );
        fs::write(dir.join("Cargo.toml"), "").unwrap();
        fs::write(dir.join("main.tf"), "").unwrap();
        assert_eq!(stack(&dir), "rust, terraform");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn gemini_and_hermes_are_imported() {
        let home = std::env::temp_dir().join("hangar-tools-test");
        let _ = fs::remove_dir_all(&home);
        let proj = home.join("proj");
        fs::create_dir_all(&proj).unwrap();
        let p = proj.to_string_lossy().to_string();
        // Gemini: key dir found through projects.json, one subagent session that must be ignored.
        let chats = home.join(".gemini").join("tmp").join("proj").join("chats");
        fs::create_dir_all(&chats).unwrap();
        fs::write(
            home.join(".gemini").join("projects.json"),
            serde_json::json!({"projects": {p.clone(): "proj"}}).to_string(),
        )
        .unwrap();
        fs::write(
            chats.join("session-2026-01-01T10-00-aaaa.jsonl"),
            [
                r#"{"sessionId":"g1","projectHash":"x","startTime":"2026-01-01T10:00:00.000Z","lastUpdated":"2026-01-01T10:05:00.000Z","kind":"main"}"#,
                r#"{"id":"1","timestamp":"2026-01-01T10:01:00.000Z","type":"user","content":"hi"}"#,
                r#"{"$set":{"summary":"x"}}"#,
                r#"{"id":"2","timestamp":"2026-01-01T10:05:00.000Z","type":"gemini","content":"yo"}"#,
            ]
            .join("\n"),
        )
        .unwrap();
        fs::write(
            chats.join("session-2026-01-01T11-00-bbbb.jsonl"),
            r#"{"sessionId":"g2","startTime":"2026-01-01T11:00:00.000Z","kind":"subagent"}"#
                .to_string()
                + "\n"
                + r#"{"id":"1","timestamp":"2026-01-01T11:01:00.000Z","type":"user"}"#,
        )
        .unwrap();
        // Hermes: documented sessions/messages tables, epoch seconds.
        let hermes = home.join("hermes");
        fs::create_dir_all(&hermes).unwrap();
        let h = Connection::open(hermes.join("state.db")).unwrap();
        h.execute_batch(
            "CREATE TABLE sessions(id TEXT PRIMARY KEY, source TEXT, started_at REAL, cwd TEXT);
             CREATE TABLE messages(id INTEGER PRIMARY KEY, session_id TEXT, role TEXT, timestamp REAL);
             INSERT INTO messages(session_id, role, timestamp) VALUES ('h1','user',1767261600.0),('h1','assistant',1767261660.0),('h2','user',1767261600.0);",
        )
        .unwrap();
        h.execute("INSERT INTO sessions VALUES ('h1','cli',1767261600.0,?1),('h2','gateway',1767261600.0,NULL)", [&p]).unwrap();
        drop(h);
        let mut db = test_db();
        run(&mut db, &home, &hermes, &[], &[]).unwrap();
        let r = &list(&db, &[]).unwrap()[0];
        assert_eq!(r.path, normalize(&p));
        assert_eq!(
            (r.tools.as_str(), r.sessions),
            ("gemini,hermes", 2),
            "{}",
            r.tools
        );
        assert!((r.active_secs - 360.0).abs() < 0.01, "{}", r.active_secs); // 5 min Gemini + 1 min Hermes
        // The log cleaner leaves the Hermes database alone.
        let (old, _) = old_logs(&home, &hermes, 0);
        assert!(
            old.iter()
                .all(|f| f.extension().is_some_and(|e| e == "jsonl"))
        );
        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn excludes_match_whole_segments() {
        let ex = vec!["Temp".to_string(), "plugins/cache".to_string()];
        assert!(excluded(r"C:\Users\x\AppData\Local\Temp\claude", &ex));
        assert!(!excluded(r"C:\src\templates", &ex));
        assert!(excluded("/Users/x/.claude/plugins/cache/foo", &ex));
        assert!(!excluded("/Users/x/plugins/other/cache", &ex));
    }

    #[test]
    fn normalize_unifies_spelling() {
        let dir = std::env::temp_dir();
        let a = normalize(&dir.to_string_lossy());
        let b = normalize(&format!("{}/", dir.to_string_lossy()));
        assert_eq!(a, b);
        if cfg!(windows) {
            assert_eq!(normalize(&dir.to_string_lossy().to_lowercase()), a);
            assert_eq!(normalize(r"c:\does\not\exist\"), r"C:\does\not\exist");
        }
    }

    #[test]
    fn paragraph_skips_noise() {
        let md = "---\nname: x\n---\n# Title\n![badge](x)\n\nThe real\ndescription.\n\nMore.";
        assert_eq!(first_paragraph(md), "The real description.");
        assert_eq!(first_paragraph("```\ncode\n```\nText"), "Text");
        // An image wrapped in a link (a banner) is not prose.
        assert_eq!(
            first_paragraph("[<img src=\"x.png\" width=800>](https://h)\n\nText"),
            "Text"
        );
        assert_eq!(
            first_paragraph(
                "**Fast.** A [CLI](https://example.com) for [Foo](https://foo.example) `v2` [sic]."
            ),
            "Fast. A CLI for Foo v2 [sic]."
        );
    }

    #[test]
    fn origin_parsing() {
        let cfg = "[core]\n\turl = nope\n[remote \"origin\"]\n\turl = https://me:tok@github.com/a/b.git\n";
        assert_eq!(
            parse_origin(cfg).as_deref(),
            Some("https://github.com/a/b.git")
        );
        assert_eq!(parse_origin("[remote \"upstream\"]\nurl = x"), None);
        assert_eq!(
            strip_credentials("git@github.com:a/b.git"),
            "git@github.com:a/b.git"
        );
        // Tokens also sit in query strings, sometimes with an `@` of their own.
        assert_eq!(
            strip_credentials("https://me:tok@h/a/b.git?token=x"),
            "https://h/a/b.git"
        );
        assert_eq!(strip_credentials("https://h?t=a@b"), "https://h");
    }

    #[test]
    fn description_skips_a_symlink_out_of_the_project() {
        let dir = std::env::temp_dir().join("hangar-symlink-test");
        let _ = fs::remove_dir_all(&dir);
        let proj = dir.join("proj");
        fs::create_dir_all(&proj).unwrap();
        fs::write(dir.join("secret.md"), "secret").unwrap();
        fs::write(proj.join("notes.md"), "inside").unwrap();
        #[cfg(unix)]
        let link = std::os::unix::fs::symlink;
        #[cfg(windows)]
        let link = std::os::windows::fs::symlink_file;
        link(dir.join("secret.md"), proj.join("README.md")).unwrap();
        link(proj.join("notes.md"), proj.join("CLAUDE.md")).unwrap();
        assert_eq!(description_file(&proj), Some(proj.join("CLAUDE.md")));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn codex_tracks_session_and_cwd() {
        let mut c = Codex::default();
        let lines = [
            r#"{"timestamp":"2026-08-06T18:46:19.577Z","type":"session_meta","payload":{"id":"s1","cwd":"/a"}}"#,
            r#"{"timestamp":"2026-08-06T18:47:00.000Z","type":"turn_context","payload":{"cwd":"/b"}}"#,
            r#"{"timestamp":"2026-08-06T18:48:00.000Z","type":"session_meta","payload":{"id":"s2","cwd":"/c"}}"#,
        ];
        let got: Vec<_> = lines
            .iter()
            .filter_map(|l| c.feed(&serde_json::from_str(l).unwrap()))
            .collect();
        assert_eq!(got[1].0, "/b");
        assert_eq!((got[2].0.as_str(), got[2].1.as_str()), ("/c", "s2"));
    }

    #[test]
    fn active_time_drops_idle_gaps() {
        let db = Connection::open_in_memory().unwrap();
        init(&db).unwrap();
        db.execute(
            "INSERT INTO projects(path, name, origin, description, missing, host, first_seen) VALUES ('/p','p','','',0,'h','')",
            [],
        )
        .unwrap();
        // Real log formats: 10 min of work, a 2 h idle gap, 5 more min.
        for ts in [
            "2026-08-06T10:00:00.000Z",
            "2026-08-06T10:10:00.000Z",
            "2026-08-06T12:10:00.000Z",
            "2026-08-06T12:15:00.589Z",
        ] {
            db.execute("INSERT INTO lines VALUES ('f','/p','claude','s',?1)", [ts])
                .unwrap();
        }
        fold(&db, "lines").unwrap();
        let r = &list(&db, &[]).unwrap()[0];
        assert!((r.active_secs - 900.589).abs() < 0.01, "{}", r.active_secs);
        assert_eq!(r.sessions, 1);
        assert_eq!(r.last_active, "2026-08-06T12:15:00.589Z");
    }
}
