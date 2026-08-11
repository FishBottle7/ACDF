use anyhow::Result;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

pub const TRIGGER_NAME: &str = "acdf_drop_logs_before_insert";

const CREATE_TRIGGER_SQL: &str = r#"
CREATE TRIGGER acdf_drop_logs_before_insert
BEFORE INSERT ON logs
BEGIN
  SELECT RAISE(IGNORE);
END
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnsureOutcome {
    Verified,
    Installed,
    MissingTable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DatabaseFingerprint {
    created: Option<SystemTime>,
    schema_cookie: [u8; 4],
    wal_len: u64,
    wal_modified: Option<SystemTime>,
}

pub fn latest_logs_database(codex_home: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(codex_home).ok()?;
    entries
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            let version = logs_database_version(&entry.file_name().to_string_lossy())?;
            entry
                .file_type()
                .ok()?
                .is_file()
                .then_some((version, entry.path()))
        })
        .max_by_key(|(version, _)| *version)
        .map(|(_, path)| path)
}

fn logs_database_version(name: &str) -> Option<u64> {
    let version = name.strip_prefix("logs_")?.strip_suffix(".sqlite")?;
    (!version.is_empty() && version.bytes().all(|b| b.is_ascii_digit()))
        .then(|| version.parse().ok())
        .flatten()
}

pub fn fingerprint(path: &Path) -> std::io::Result<DatabaseFingerprint> {
    let metadata = fs::metadata(path)?;
    let mut file = fs::File::open(path)?;
    let mut schema_cookie = [0; 4];
    if metadata.len() >= 44 {
        file.seek(SeekFrom::Start(40))?;
        file.read_exact(&mut schema_cookie)?;
    }

    let wal_path = PathBuf::from(format!("{}-wal", path.display()));
    let (wal_len, wal_modified) = fs::metadata(wal_path)
        .map(|wal| (wal.len(), wal.modified().ok()))
        .unwrap_or((0, None));

    Ok(DatabaseFingerprint {
        created: metadata.created().ok(),
        schema_cookie,
        wal_len,
        wal_modified,
    })
}

#[cfg(windows)]
pub fn ensure_trigger(path: &Path) -> Result<EnsureOutcome> {
    windows_sqlite::ensure_trigger(path)
}

#[cfg(not(windows))]
pub fn ensure_trigger(_path: &Path) -> Result<EnsureOutcome> {
    anyhow::bail!("ACDF SQLite trigger installation is Windows-only")
}

#[cfg(windows)]
mod windows_sqlite {
    use super::{EnsureOutcome, CREATE_TRIGGER_SQL, TRIGGER_NAME};
    use anyhow::{bail, Context, Result};
    use std::ffi::{c_char, c_int, c_void, CStr, CString};
    use std::path::Path;
    use std::ptr;

    const SQLITE_OK: c_int = 0;
    const SQLITE_OPEN_READWRITE: c_int = 0x0000_0002;
    const SQLITE_OPEN_FULLMUTEX: c_int = 0x0001_0000;

    #[repr(C)]
    struct Sqlite3 {
        _private: [u8; 0],
    }

    type ExecCallback = unsafe extern "C" fn(
        context: *mut c_void,
        columns: c_int,
        values: *mut *mut c_char,
        names: *mut *mut c_char,
    ) -> c_int;

    #[link(name = "winsqlite3")]
    extern "C" {
        fn sqlite3_open_v2(
            filename: *const c_char,
            database: *mut *mut Sqlite3,
            flags: c_int,
            vfs: *const c_char,
        ) -> c_int;
        fn sqlite3_close_v2(database: *mut Sqlite3) -> c_int;
        fn sqlite3_busy_timeout(database: *mut Sqlite3, milliseconds: c_int) -> c_int;
        fn sqlite3_exec(
            database: *mut Sqlite3,
            sql: *const c_char,
            callback: Option<ExecCallback>,
            context: *mut c_void,
            error: *mut *mut c_char,
        ) -> c_int;
        fn sqlite3_errmsg(database: *mut Sqlite3) -> *const c_char;
        fn sqlite3_free(value: *mut c_void);
    }

    struct Database(*mut Sqlite3);

    impl Database {
        fn open(path: &Path) -> Result<Self> {
            let path = CString::new(path.to_string_lossy().as_bytes())
                .context("SQLite path contains a NUL byte")?;
            let mut database = ptr::null_mut();
            let result = unsafe {
                sqlite3_open_v2(
                    path.as_ptr(),
                    &mut database,
                    SQLITE_OPEN_READWRITE | SQLITE_OPEN_FULLMUTEX,
                    ptr::null(),
                )
            };
            if result != SQLITE_OK {
                let message = sqlite_message(database, "open SQLite database");
                if !database.is_null() {
                    unsafe { sqlite3_close_v2(database) };
                }
                bail!("{message}");
            }
            let result = unsafe { sqlite3_busy_timeout(database, 1_500) };
            if result != SQLITE_OK {
                let message = sqlite_message(database, "set SQLite busy timeout");
                unsafe { sqlite3_close_v2(database) };
                bail!("{message}");
            }
            Ok(Self(database))
        }

        fn query_first_column(&self, sql: &str) -> Result<Vec<String>> {
            let sql = CString::new(sql).context("SQL contains a NUL byte")?;
            let mut rows = Vec::<String>::new();
            let mut error = ptr::null_mut();
            let result = unsafe {
                sqlite3_exec(
                    self.0,
                    sql.as_ptr(),
                    Some(collect_first_column),
                    (&mut rows as *mut Vec<String>).cast(),
                    &mut error,
                )
            };
            if result != SQLITE_OK {
                let message = if error.is_null() {
                    sqlite_message(self.0, "execute SQLite statement")
                } else {
                    let message = unsafe { CStr::from_ptr(error) }
                        .to_string_lossy()
                        .into_owned();
                    unsafe { sqlite3_free(error.cast()) };
                    message
                };
                bail!("{message}");
            }
            Ok(rows)
        }

        fn execute(&self, sql: &str) -> Result<()> {
            self.query_first_column(sql).map(|_| ())
        }
    }

    impl Drop for Database {
        fn drop(&mut self) {
            unsafe { sqlite3_close_v2(self.0) };
        }
    }

    unsafe extern "C" fn collect_first_column(
        context: *mut c_void,
        columns: c_int,
        values: *mut *mut c_char,
        _names: *mut *mut c_char,
    ) -> c_int {
        if context.is_null() || columns < 1 || values.is_null() {
            return 0;
        }
        let value = unsafe { *values };
        if !value.is_null() {
            let rows = unsafe { &mut *context.cast::<Vec<String>>() };
            rows.push(
                unsafe { CStr::from_ptr(value) }
                    .to_string_lossy()
                    .into_owned(),
            );
        }
        0
    }

    fn sqlite_message(database: *mut Sqlite3, fallback: &str) -> String {
        if database.is_null() {
            return fallback.to_string();
        }
        let message = unsafe { sqlite3_errmsg(database) };
        if message.is_null() {
            fallback.to_string()
        } else {
            unsafe { CStr::from_ptr(message) }
                .to_string_lossy()
                .into_owned()
        }
    }

    pub(super) fn ensure_trigger(path: &Path) -> Result<EnsureOutcome> {
        let database = Database::open(path)
            .with_context(|| format!("open logs database {}", path.display()))?;
        let tables = database.query_first_column(
            "SELECT name FROM sqlite_master WHERE type='table' AND name='logs' LIMIT 1",
        )?;
        if tables.is_empty() {
            return Ok(EnsureOutcome::MissingTable);
        }

        let trigger_query = format!(
            "SELECT sql FROM sqlite_master WHERE type='trigger' AND name='{TRIGGER_NAME}' LIMIT 1"
        );
        let triggers = database.query_first_column(&trigger_query)?;
        if triggers.first().is_some_and(|sql| is_expected_trigger(sql)) {
            return Ok(EnsureOutcome::Verified);
        }

        if !triggers.is_empty() {
            database.execute(&format!("DROP TRIGGER {TRIGGER_NAME}"))?;
        }
        database.execute(CREATE_TRIGGER_SQL)?;

        let installed = database.query_first_column(&trigger_query)?;
        if !installed
            .first()
            .is_some_and(|sql| is_expected_trigger(sql))
        {
            bail!("SQLite accepted the ACDF trigger but did not retain its expected definition");
        }
        Ok(EnsureOutcome::Installed)
    }

    fn is_expected_trigger(sql: &str) -> bool {
        let normalized: String = sql
            .chars()
            .filter(|c| !c.is_ascii_whitespace() && *c != ';' && *c != '"' && *c != '`')
            .flat_map(char::to_lowercase)
            .collect();
        normalized
            == "createtriggeracdf_drop_logs_before_insertbeforeinsertonlogsbeginselectraise(ignore)end"
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::fs;
        use std::path::{Path, PathBuf};
        use std::time::{SystemTime, UNIX_EPOCH};

        struct TempDatabase {
            root: PathBuf,
            path: PathBuf,
        }

        impl TempDatabase {
            fn new() -> Self {
                let root = std::env::temp_dir().join(format!(
                    "acdf-trigger-test-{}-{}",
                    std::process::id(),
                    SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap()
                        .as_nanos()
                ));
                fs::create_dir_all(&root).unwrap();
                let path = root.join("logs_2.sqlite");
                fs::File::create(&path).unwrap();
                Self { root, path }
            }

            fn path(&self) -> &Path {
                &self.path
            }
        }

        impl Drop for TempDatabase {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.root);
            }
        }

        #[test]
        fn trigger_accepts_insert_but_retains_no_log_row() {
            let temp = TempDatabase::new();
            {
                let database = Database::open(temp.path()).unwrap();
                database
                    .execute(
                        "CREATE TABLE logs (id INTEGER PRIMARY KEY, estimated_bytes INTEGER NOT NULL)",
                    )
                    .unwrap();
            }

            assert_eq!(
                ensure_trigger(temp.path()).unwrap(),
                EnsureOutcome::Installed
            );

            let database = Database::open(temp.path()).unwrap();
            database
                .execute("INSERT INTO logs (estimated_bytes) VALUES (4096)")
                .unwrap();
            assert_eq!(
                database
                    .query_first_column("SELECT COUNT(*) FROM logs")
                    .unwrap(),
                vec!["0"]
            );
            let trigger_sql = database
                .query_first_column(&format!(
                    "SELECT sql FROM sqlite_master WHERE type='trigger' AND name='{TRIGGER_NAME}'"
                ))
                .unwrap();
            assert!(trigger_sql
                .first()
                .is_some_and(|sql| is_expected_trigger(sql)));
            drop(database);

            assert_eq!(
                ensure_trigger(temp.path()).unwrap(),
                EnsureOutcome::Verified
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_highest_numeric_logs_database() {
        let root = std::env::temp_dir().join(format!(
            "acdf-guardian-candidates-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("logs_2.sqlite"), []).unwrap();
        fs::write(root.join("logs_10.sqlite"), []).unwrap();
        fs::write(root.join("logs_bad.sqlite"), []).unwrap();
        fs::write(root.join("state_99.sqlite"), []).unwrap();

        assert_eq!(
            latest_logs_database(&root).unwrap().file_name().unwrap(),
            "logs_10.sqlite"
        );
        fs::remove_dir_all(root).unwrap();
    }
}
