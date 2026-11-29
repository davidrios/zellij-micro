use crate::consts::{ZELLIJ_SESSION_INFO_CACHE_DIR, ZELLIJ_SOCK_DIR};
use rusqlite::{
    params, Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const SESSION_INDEX_FILE_NAME: &str = "session_index.sqlite";
pub const SESSION_LAYOUT_FILE_NAME: &str = "session-layout.kdl";
const BUSY_TIMEOUT: Duration = Duration::from_millis(2000);

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionContext {
    pub folder: Option<PathBuf>,
    pub repo: Option<String>,
    pub worktree: Option<String>,
    pub branch: Option<String>,
    pub facts: BTreeMap<String, String>,
}

impl SessionContext {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRow {
    pub name: String,
    pub context: SessionContext,
    pub created_at: u64,
    pub last_used_at: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionState {
    Running,
    Resumable,
}

#[derive(Debug)]
pub enum SessionIndexError {
    Database(rusqlite::Error),
    Io(std::io::Error),
}

impl std::fmt::Display for SessionIndexError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SessionIndexError::Database(e) => write!(f, "session index database error: {}", e),
            SessionIndexError::Io(e) => write!(f, "session index io error: {}", e),
        }
    }
}

impl std::error::Error for SessionIndexError {}

impl From<rusqlite::Error> for SessionIndexError {
    fn from(e: rusqlite::Error) -> Self {
        SessionIndexError::Database(e)
    }
}

impl From<std::io::Error> for SessionIndexError {
    fn from(e: std::io::Error) -> Self {
        SessionIndexError::Io(e)
    }
}

pub type Result<T> = std::result::Result<T, SessionIndexError>;

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn folder_key(path: &Path) -> String {
    let mut key = path.display().to_string();
    if !key.ends_with('/') {
        key.push('/');
    }
    key
}

pub fn index_file_name(sock_dir: &Path, sock_dir_overridden: bool) -> String {
    if !sock_dir_overridden {
        return SESSION_INDEX_FILE_NAME.to_owned();
    }
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(sock_dir.as_os_str().as_encoded_bytes());
    let hash: String = digest
        .iter()
        .take(6)
        .map(|byte| format!("{:02x}", byte))
        .collect();
    format!("session_index-{}.sqlite", hash)
}

pub fn default_index_path() -> PathBuf {
    let sock_dir_overridden = crate::envs::get_socket_dir().is_ok();
    ZELLIJ_SESSION_INFO_CACHE_DIR
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| ZELLIJ_SESSION_INFO_CACHE_DIR.clone())
        .join(index_file_name(&ZELLIJ_SOCK_DIR, sock_dir_overridden))
}

pub fn hostname() -> Option<String> {
    #[cfg(unix)]
    {
        let mut buffer = [0u8; 256];
        let result =
            unsafe { libc::gethostname(buffer.as_mut_ptr() as *mut libc::c_char, buffer.len()) };
        if result != 0 {
            return None;
        }
        let end = buffer.iter().position(|b| *b == 0).unwrap_or(buffer.len());
        let name = String::from_utf8_lossy(&buffer[..end]).trim().to_owned();
        if name.is_empty() {
            None
        } else {
            Some(name)
        }
    }
    #[cfg(not(unix))]
    {
        std::env::var("COMPUTERNAME").ok().filter(|h| !h.is_empty())
    }
}

pub struct SessionIndex {
    conn: Connection,
    sock_dir: PathBuf,
    cache_dir: PathBuf,
}

impl SessionIndex {
    pub fn open_default() -> Result<Self> {
        Self::open(
            &default_index_path(),
            ZELLIJ_SOCK_DIR.clone(),
            ZELLIJ_SESSION_INFO_CACHE_DIR.clone(),
        )
    }

    pub fn open(path: &Path, sock_dir: PathBuf, cache_dir: PathBuf) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let existed = path.exists();
        let conn = Connection::open(path)?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        let _: String = conn.query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))?;
        let integrity: String = conn.query_row("PRAGMA quick_check", [], |row| row.get(0))?;
        if integrity != "ok" {
            return Err(SessionIndexError::Database(rusqlite::Error::InvalidQuery));
        }
        let had_table: bool = conn
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type='table' AND name='sessions'",
                [],
                |_| Ok(true),
            )
            .optional()?
            .unwrap_or(false);
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS sessions (
                name TEXT PRIMARY KEY,
                folder TEXT,
                repo TEXT,
                worktree TEXT,
                branch TEXT,
                facts TEXT NOT NULL DEFAULT '{}',
                created_at INTEGER NOT NULL,
                last_used_at INTEGER NOT NULL,
                id TEXT
            );
            CREATE INDEX IF NOT EXISTS sessions_folder ON sessions(folder);
            CREATE INDEX IF NOT EXISTS sessions_repo_branch ON sessions(repo, branch);
            CREATE INDEX IF NOT EXISTS sessions_last_used_at ON sessions(last_used_at);",
        )?;
        add_id_column(&conn)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
        let mut index = SessionIndex {
            conn,
            sock_dir,
            cache_dir,
        };
        if !existed || !had_table {
            index.backfill_from_saved_sessions();
        }
        Ok(index)
    }

    fn backfill_from_saved_sessions(&mut self) {
        let Ok(entries) = std::fs::read_dir(&self.cache_dir) else {
            return;
        };
        let mut rows = vec![];
        for entry in entries.flatten() {
            let path = entry.path();
            let layout_file = path.join(SESSION_LAYOUT_FILE_NAME);
            let Ok(metadata) = std::fs::metadata(&layout_file) else {
                continue;
            };
            let Some(name) = path.file_name().map(|n| n.to_string_lossy().to_string()) else {
                continue;
            };
            let modified = metadata
                .modified()
                .ok()
                .and_then(|m| m.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let created = metadata
                .created()
                .ok()
                .and_then(|m| m.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(modified);
            let folder = std::fs::read_to_string(&layout_file)
                .ok()
                .and_then(|raw| layout_cwd(&raw));
            rows.push(SessionRow {
                name,
                context: SessionContext {
                    folder,
                    ..Default::default()
                },
                created_at: created,
                last_used_at: modified,
            });
        }
        let Ok(transaction) = self.conn.transaction() else {
            return;
        };
        for row in rows {
            let _ = transaction.execute(
                "INSERT OR IGNORE INTO sessions (name, folder, repo, worktree, branch, facts, created_at, last_used_at)
                 VALUES (?1, ?2, NULL, NULL, NULL, '{}', ?3, ?4)",
                params![
                    row.name,
                    row.context.folder.as_ref().map(|f| folder_key(f)),
                    row.created_at as i64,
                    row.last_used_at as i64
                ],
            );
        }
        let _ = transaction.commit();
    }

    fn row_from_sql(row: &rusqlite::Row) -> rusqlite::Result<SessionRow> {
        let name: String = row.get(0)?;
        let folder: Option<String> = row.get(1)?;
        let repo: Option<String> = row.get(2)?;
        let worktree: Option<String> = row.get(3)?;
        let branch: Option<String> = row.get(4)?;
        let facts: String = row.get(5)?;
        let created_at: i64 = row.get(6)?;
        let last_used_at: i64 = row.get(7)?;
        Ok(SessionRow {
            name,
            context: SessionContext {
                folder: folder.map(PathBuf::from),
                repo,
                worktree,
                branch,
                facts: serde_json::from_str(&facts).unwrap_or_default(),
            },
            created_at: created_at.max(0) as u64,
            last_used_at: last_used_at.max(0) as u64,
        })
    }

    const COLUMNS: &'static str =
        "name, folder, repo, worktree, branch, facts, created_at, last_used_at";

    pub fn get(&self, name: &str) -> Result<Option<SessionRow>> {
        let sql = format!("SELECT {} FROM sessions WHERE name = ?1", Self::COLUMNS);
        Ok(self
            .conn
            .query_row(&sql, params![name], Self::row_from_sql)
            .optional()?)
    }

    pub fn touch(&self, name: &str, now: u64) -> Result<bool> {
        let changed = self.conn.execute(
            "UPDATE sessions SET last_used_at = ?2 WHERE name = ?1 AND last_used_at <> ?2",
            params![name, now as i64],
        )?;
        Ok(changed > 0)
    }

    pub fn rename(&self, old_name: &str, new_name: &str) -> Result<bool> {
        match self.session_id(old_name)? {
            Some(id) => {
                self.rename_by_id(&id, new_name, now_secs())?;
                Ok(true)
            },
            None => Ok(false),
        }
    }

    /// Register a session that is about to start and return its id, which names its socket and
    /// its session-info cache folder. A session that already has an id (being resurrected) keeps
    /// it, and so its cache folder. A session from before ids, whose socket or cache folder is
    /// named after it, keeps its name as its id, unless a session renamed since goes by that id
    /// (the files are then that session's). Other sessions get a fresh id.
    pub fn register(&self, name: &str, now: u64) -> Result<String> {
        let transaction = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let registered_id: Option<Option<String>> = transaction
            .query_row(
                "SELECT id FROM sessions WHERE name = ?1",
                params![name],
                |row| row.get(0),
            )
            .optional()?;
        let id = match registered_id {
            Some(Some(id)) => id,
            _ => {
                let id = if self.files_named(name) && !id_taken_by_another(&transaction, name)? {
                    name.to_owned()
                } else {
                    self.unused_id(&transaction)?
                };
                transaction.execute(
                    "INSERT INTO sessions (name, id, facts, created_at, last_used_at)
                     VALUES (?1, ?2, '{}', ?3, ?3)
                     ON CONFLICT(name) DO UPDATE SET id = excluded.id",
                    params![name, id, now as i64],
                )?;
                id
            },
        };
        transaction.commit()?;
        Ok(id)
    }

    /// Give the session with this id a new name. Nothing on disk is renamed: the socket and the
    /// cache folder stay named by the id.
    pub fn rename_by_id(&self, id: &str, new_name: &str, now: u64) -> Result<()> {
        let transaction = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        // A row left under the new name by a session that no longer exists gives way.
        transaction.execute(
            "DELETE FROM sessions WHERE name = ?1 AND COALESCE(id, name) <> ?2",
            params![new_name, id],
        )?;
        // Pinning the id keeps a session from before ids existed (no id, named on disk by its old
        // name) reachable under its new name.
        let renamed = transaction.execute(
            "UPDATE sessions SET name = ?2, id = COALESCE(id, name) WHERE COALESCE(id, name) = ?1",
            params![id, new_name],
        )?;
        if renamed == 0 {
            // A session started without a row (by an older version, or while the index was
            // unavailable) gets one, so that its new name finds its socket.
            transaction.execute(
                "INSERT INTO sessions (name, id, facts, created_at, last_used_at)
                 VALUES (?1, ?2, '{}', ?3, ?3)",
                params![new_name, id, now as i64],
            )?;
        }
        transaction.commit()?;
        Ok(())
    }

    /// The id of the session with this name, if the index knows the session.
    pub fn session_id(&self, name: &str) -> Result<Option<String>> {
        query_session_id(&self.conn, name)
    }

    /// The name of the session with this id, if the index knows the session.
    pub fn session_name(&self, id: &str) -> Result<Option<String>> {
        query_session_name(&self.conn, id)
    }

    /// Session names keyed by the ids their sockets and cache folders are named by.
    pub fn names_by_id(&self) -> Result<HashMap<String, String>> {
        query_names_by_id(&self.conn)
    }

    fn files_named(&self, name: &str) -> bool {
        self.sock_dir.join(name).exists() || self.cache_dir.join(name).exists()
    }

    fn unused_id(&self, transaction: &Transaction) -> Result<String> {
        loop {
            let candidate = crate::sessions::generate_session_id();
            if query_session_name(transaction, &candidate)?.is_none()
                && !self.files_named(&candidate)
            {
                return Ok(candidate);
            }
        }
    }

    pub fn delete(&self, name: &str) -> Result<bool> {
        let changed = self
            .conn
            .execute("DELETE FROM sessions WHERE name = ?1", params![name])?;
        Ok(changed > 0)
    }

    pub fn session_state(&self, name: &str) -> Option<SessionState> {
        // The socket and the cache folder are named by the session's id.
        let id = self
            .session_id(name)
            .ok()
            .flatten()
            .unwrap_or_else(|| name.to_owned());
        if self.sock_dir.join(&id).exists() {
            Some(SessionState::Running)
        } else if self
            .cache_dir
            .join(&id)
            .join(SESSION_LAYOUT_FILE_NAME)
            .exists()
        {
            Some(SessionState::Resumable)
        } else {
            None
        }
    }

    pub fn data_version(&self) -> Option<i64> {
        self.conn
            .query_row("PRAGMA data_version", [], |row| row.get(0))
            .ok()
    }
}

// Sessions are named on disk (socket, cache folder) by an id. Indexes created before ids existed
// lack the column; their rows, like sessions started by older versions, have no id and use their
// name as their id, hence the `COALESCE(id, name)` lookups.
fn add_id_column(conn: &Connection) -> Result<()> {
    let has_id_column = conn
        .prepare("SELECT 1 FROM pragma_table_info('sessions') WHERE name = 'id'")?
        .exists([])?;
    if !has_id_column {
        if let Err(e) = conn.execute_batch("ALTER TABLE sessions ADD COLUMN id TEXT") {
            // Another process may have added it since we looked.
            if !e.to_string().contains("duplicate column name") {
                return Err(e.into());
            }
        }
    }
    conn.execute_batch("CREATE UNIQUE INDEX IF NOT EXISTS sessions_id ON sessions(id)")?;
    Ok(())
}

// Whether a session other than `name` goes by `name` as its id: a session from before ids that
// was renamed keeps its old name as its id.
fn id_taken_by_another(conn: &Connection, name: &str) -> Result<bool> {
    Ok(conn
        .prepare_cached("SELECT 1 FROM sessions WHERE id = ?1 AND name <> ?1")?
        .exists(params![name])?)
}

fn query_session_id(conn: &Connection, name: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT COALESCE(id, name) FROM sessions WHERE name = ?1",
            params![name],
            |row| row.get(0),
        )
        .optional()?)
}

fn query_session_name(conn: &Connection, id: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT name FROM sessions WHERE COALESCE(id, name) = ?1",
            params![id],
            |row| row.get(0),
        )
        .optional()?)
}

fn query_names_by_id(conn: &Connection) -> Result<HashMap<String, String>> {
    let mut statement = conn.prepare_cached("SELECT COALESCE(id, name), name FROM sessions")?;
    let names = statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .filter_map(|r| r.ok())
        .collect();
    Ok(names)
}

// Lookups for callers that only map between session names and ids (listings, attaching). They
// skip `open`'s setup and integrity check and never create the index: a missing, unreadable or
// pre-id index knows no session, which callers take to mean "the id is the name".
fn open_existing_default_index() -> Option<Connection> {
    let conn = Connection::open_with_flags(
        default_index_path(),
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    conn.busy_timeout(BUSY_TIMEOUT).ok()?;
    Some(conn)
}

pub fn session_id_for_name(name: &str) -> Option<String> {
    query_session_id(&open_existing_default_index()?, name)
        .ok()
        .flatten()
}

pub fn session_name_for_id(id: &str) -> Option<String> {
    query_session_name(&open_existing_default_index()?, id)
        .ok()
        .flatten()
}

pub fn session_names_by_id() -> HashMap<String, String> {
    open_existing_default_index()
        .and_then(|conn| query_names_by_id(&conn).ok())
        .unwrap_or_default()
}

/// Socket filenames are session ids; `names_by_id` maps them to session names (an id without an
/// entry is the name of a session that predates ids).
pub fn running_session_names_in(
    sock_dir: &Path,
    names_by_id: &HashMap<String, String>,
) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(sock_dir) else {
        return vec![];
    };
    entries
        .flatten()
        .filter(|entry| {
            entry
                .file_type()
                .map(|ft| crate::consts::is_ipc_socket(&ft) || ft.is_file())
                .unwrap_or(false)
        })
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| !name.ends_with("-reply") && !name.starts_with('.'))
        .map(|id| names_by_id.get(&id).cloned().unwrap_or(id))
        .collect()
}

pub fn layout_cwd(raw_layout: &str) -> Option<PathBuf> {
    let document: kdl::KdlDocument = raw_layout.parse().ok()?;
    let layout = document.get("layout")?;
    let cwd = layout
        .children()?
        .get("cwd")?
        .entries()
        .first()?
        .value()
        .as_string()?
        .to_owned();
    Some(PathBuf::from(cwd))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_overridden_socket_folder_gets_its_own_index_file() {
        let default_dir = Path::new("/run/user/1000/zellij/contract_version_1");
        let bench_dir = Path::new("/tmp/bench/s-1/contract_version_1");
        let other_bench_dir = Path::new("/tmp/bench/s-2/contract_version_1");
        assert_eq!(index_file_name(default_dir, false), SESSION_INDEX_FILE_NAME);
        assert_eq!(index_file_name(bench_dir, false), SESSION_INDEX_FILE_NAME);
        let bench = index_file_name(bench_dir, true);
        assert_ne!(bench, SESSION_INDEX_FILE_NAME);
        assert!(bench.starts_with("session_index-") && bench.ends_with(".sqlite"));
        assert_eq!(bench, index_file_name(bench_dir, true));
        assert_ne!(bench, index_file_name(other_bench_dir, true));
    }

    struct TestIndex {
        index: SessionIndex,
        root: tempfile::TempDir,
    }

    impl TestIndex {
        fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            let sock_dir = root.path().join("sock");
            let cache_dir = root.path().join("cache");
            std::fs::create_dir_all(&sock_dir).unwrap();
            std::fs::create_dir_all(&cache_dir).unwrap();
            let index =
                SessionIndex::open(&root.path().join("index.sqlite"), sock_dir, cache_dir).unwrap();
            TestIndex { index, root }
        }
        fn mark_running(&self, name: &str) {
            std::fs::write(self.root.path().join("sock").join(name), b"").unwrap();
        }
        fn mark_resumable(&self, name: &str) {
            let folder = self.root.path().join("cache").join(name);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join(SESSION_LAYOUT_FILE_NAME), b"layout {\n}\n").unwrap();
        }
        fn add(&self, name: &str, last_used_at: u64) {
            ensure_row(&self.index, name, 1000);
            self.index.touch(name, last_used_at).unwrap();
        }
    }

    // A row without an id, as written by the backfill or by an index from before ids.
    fn ensure_row(index: &SessionIndex, name: &str, now: u64) {
        index
            .conn
            .execute(
                "INSERT OR IGNORE INTO sessions (name, created_at, last_used_at) VALUES (?1, ?2, ?2)",
                params![name, now as i64],
            )
            .unwrap();
    }

    #[test]
    fn rename_and_delete_update_the_index() {
        let test = TestIndex::new();
        test.add("old", 1);
        assert!(test.index.rename("old", "new").unwrap());
        assert!(test.index.get("old").unwrap().is_none());
        assert!(test.index.get("new").unwrap().is_some());
        assert!(test.index.delete("new").unwrap());
        assert!(test.index.get("new").unwrap().is_none());
    }

    #[test]
    fn backfill_reads_existing_saved_sessions_once() {
        let root = tempfile::tempdir().unwrap();
        let cache_dir = root.path().join("cache");
        let saved = cache_dir.join("saved");
        std::fs::create_dir_all(&saved).unwrap();
        std::fs::write(
            saved.join(SESSION_LAYOUT_FILE_NAME),
            "layout {\n    cwd \"/home/me/project\"\n    tab {\n        pane\n    }\n}\n",
        )
        .unwrap();
        let index = SessionIndex::open(
            &root.path().join("index.sqlite"),
            root.path().join("sock"),
            cache_dir.clone(),
        )
        .unwrap();
        let row = index.get("saved").unwrap().unwrap();
        assert_eq!(row.context.folder, Some(PathBuf::from("/home/me/project/")));
        drop(index);
        let later = cache_dir.join("later");
        std::fs::create_dir_all(&later).unwrap();
        std::fs::write(later.join(SESSION_LAYOUT_FILE_NAME), "layout {\n}\n").unwrap();
        let index = SessionIndex::open(
            &root.path().join("index.sqlite"),
            root.path().join("sock"),
            cache_dir,
        )
        .unwrap();
        assert!(index.get("later").unwrap().is_none());
    }

    #[test]
    fn layout_cwd_is_read_from_the_layout_node() {
        assert_eq!(
            layout_cwd("layout {\n cwd \"/x/y\"\n}\n"),
            Some(PathBuf::from("/x/y"))
        );
        assert_eq!(layout_cwd("layout {\n}\n"), None);
        assert_eq!(layout_cwd("not kdl {"), None);
    }

    #[test]
    fn a_new_session_gets_an_id_that_maps_both_ways() {
        let test = TestIndex::new();
        let id = test.index.register("work", 10).unwrap();
        assert_eq!(id.len(), crate::consts::SESSION_ID_LENGTH);
        assert_ne!(id, "work");
        assert_eq!(test.index.session_id("work").unwrap(), Some(id.clone()));
        assert_eq!(
            test.index.session_name(&id).unwrap(),
            Some("work".to_owned())
        );
        assert_eq!(
            test.index.names_by_id().unwrap().get(&id),
            Some(&"work".to_owned())
        );
    }

    #[test]
    fn registering_a_known_session_again_keeps_its_id() {
        let test = TestIndex::new();
        let id = test.index.register("work", 10).unwrap();
        test.mark_resumable(&id);
        assert_eq!(test.index.register("work", 20).unwrap(), id);
    }

    #[test]
    fn sessions_from_before_ids_use_their_name_as_their_id() {
        let test = TestIndex::new();
        // A row written without an id, by the backfill or by an index from before ids, for a
        // session whose files are named after it.
        test.mark_resumable("old-row");
        ensure_row(&test.index, "old-row", 1);
        assert_eq!(
            test.index.session_id("old-row").unwrap(),
            Some("old-row".to_owned())
        );
        assert_eq!(test.index.register("old-row", 2).unwrap(), "old-row");
        // A session started by an older version: named on disk after itself, without a row.
        test.mark_resumable("old-files");
        assert_eq!(test.index.register("old-files", 3).unwrap(), "old-files");
        assert_eq!(
            test.index.session_name("old-files").unwrap(),
            Some("old-files".to_owned())
        );
    }

    #[test]
    fn registering_records_the_id_in_the_row() {
        let test = TestIndex::new();
        test.mark_resumable("old-row");
        ensure_row(&test.index, "old-row", 1);
        test.index.register("old-row", 2).unwrap();
        let stored: Option<String> = test
            .index
            .conn
            .query_row(
                "SELECT id FROM sessions WHERE name = 'old-row'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(stored, Some("old-row".to_owned()));
    }

    #[test]
    fn a_row_without_files_gets_a_fresh_id() {
        let test = TestIndex::new();
        // Only history: the session's files are gone.
        ensure_row(&test.index, "history", 1);
        let id = test.index.register("history", 2).unwrap();
        assert_ne!(id, "history");
        assert_eq!(test.index.session_id("history").unwrap(), Some(id));
    }

    #[test]
    fn renaming_keeps_the_id_and_frees_the_old_name() {
        let test = TestIndex::new();
        let id = test.index.register("before", 10).unwrap();
        test.index.rename_by_id(&id, "after", 20).unwrap();
        assert_eq!(test.index.session_id("after").unwrap(), Some(id.clone()));
        assert_eq!(test.index.session_id("before").unwrap(), None);
        assert_eq!(
            test.index.session_name(&id).unwrap(),
            Some("after".to_owned())
        );
    }

    #[test]
    fn renaming_a_session_from_before_ids_keeps_it_reachable_under_its_new_name() {
        let test = TestIndex::new();
        ensure_row(&test.index, "legacy-row", 1);
        test.index
            .rename_by_id("legacy-row", "renamed-row", 2)
            .unwrap();
        assert_eq!(
            test.index.session_id("renamed-row").unwrap(),
            Some("legacy-row".to_owned())
        );
        test.index
            .rename_by_id("legacy-no-row", "renamed-no-row", 3)
            .unwrap();
        assert_eq!(
            test.index.session_id("renamed-no-row").unwrap(),
            Some("legacy-no-row".to_owned())
        );
    }

    #[test]
    fn a_stale_rename_by_name_after_a_rename_by_id_changes_nothing() {
        let test = TestIndex::new();
        let id = test.index.register("before", 10).unwrap();
        test.index.rename_by_id(&id, "after", 20).unwrap();
        assert!(!test.index.rename("before", "after").unwrap());
        assert_eq!(test.index.session_id("after").unwrap(), Some(id));
    }

    #[test]
    fn session_state_finds_the_socket_and_layout_by_id() {
        let test = TestIndex::new();
        let id = test.index.register("work", 10).unwrap();
        assert_eq!(test.index.session_state("work"), None);
        test.mark_resumable(&id);
        assert_eq!(
            test.index.session_state("work"),
            Some(SessionState::Resumable)
        );
        test.mark_running(&id);
        assert_eq!(
            test.index.session_state("work"),
            Some(SessionState::Running)
        );
    }

    #[test]
    fn running_session_names_are_the_names_of_the_socket_ids() {
        let test = TestIndex::new();
        let id = test.index.register("work", 10).unwrap();
        test.mark_running(&id);
        test.mark_running("legacy");
        let mut names = running_session_names_in(
            &test.root.path().join("sock"),
            &test.index.names_by_id().unwrap(),
        );
        names.sort();
        assert_eq!(names, vec!["legacy".to_owned(), "work".to_owned()]);
    }

    #[test]
    fn an_index_from_before_ids_gains_the_id_column_and_keeps_its_rows() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("index.sqlite");
        let sock_dir = root.path().join("sock");
        let cache_dir = root.path().join("cache");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE sessions (
                    name TEXT PRIMARY KEY,
                    folder TEXT,
                    repo TEXT,
                    worktree TEXT,
                    branch TEXT,
                    facts TEXT NOT NULL DEFAULT '{}',
                    created_at INTEGER NOT NULL,
                    last_used_at INTEGER NOT NULL
                );
                INSERT INTO sessions (name, created_at, last_used_at) VALUES ('old', 1, 1);",
            )
            .unwrap();
        }
        let index = SessionIndex::open(&path, sock_dir.clone(), cache_dir.clone()).unwrap();
        assert_eq!(index.session_id("old").unwrap(), Some("old".to_owned()));
        let id = index.register("new", 2).unwrap();
        assert_eq!(index.session_name(&id).unwrap(), Some("new".to_owned()));
        drop(index);
        let reopened = SessionIndex::open(&path, sock_dir, cache_dir).unwrap();
        assert_eq!(reopened.session_id("new").unwrap(), Some(id));
    }

    #[test]
    fn a_new_session_named_like_a_renamed_old_session_gets_its_own_id() {
        let test = TestIndex::new();
        // A session from before ids, renamed since: its files keep its old name.
        test.mark_resumable("foo");
        ensure_row(&test.index, "foo", 1);
        test.index.rename_by_id("foo", "bar", 2).unwrap();
        let id = test.index.register("foo", 3).unwrap();
        assert_ne!(id, "foo", "the files named foo belong to bar");
        assert_eq!(
            test.index.session_id("bar").unwrap(),
            Some("foo".to_owned())
        );
    }
}
