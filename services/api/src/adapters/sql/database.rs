//! The database file: SQLite in a file only its owner can read, opened once and used by one
//! operation at a time on a blocking thread, its schema brought up to date at startup.
//!
//! The Python api's v0.2 file was encrypted whole with `SQLCipher`, which needs C and OpenSSL. It
//! cannot be read here: it is moved aside (`<file>.sqlcipher-v0.2`) and a new database is made,
//! so the settings saved in the UI must be entered again.

use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::Read;
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError};
use std::time::Duration;

use rusqlite::{Connection, ToSql, Transaction};
use vt_contracts::validate::python_strip;

use super::migrations::migrations;
use crate::adapters::secret_box::{SecretBox, derive_key};
use crate::adapters::secret_key::MasterKey;
use crate::config::python_path;
use crate::ports::StorageError;

/// Added to a v0.2 `SQLCipher` file's name when it is moved aside (then `.1`, `.2`… if taken).
pub const LEGACY_SUFFIX: &str = ".sqlcipher-v0.2";

/// The first 16 bytes of every SQLite database.
const SQLITE_HEADER: &[u8; 16] = b"SQLite format 3\0";

/// How long a write waits for another connection's transaction, as Python's sqlite3 waited.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// A v0.2 file another program holds (an antivirus scanning it, a backup, the old app still
/// closing) is tried again this often, for up to [`HELD_RETRY_FOR`].
const HELD_RETRY_EVERY: Duration = Duration::from_millis(250);
const HELD_RETRY_FOR: Duration = Duration::from_secs(5);

/// The database cannot be opened. The message says which file and why.
#[derive(Debug, thiserror::Error)]
pub enum DatabaseError {
    /// `VT_DATABASE_URL` is not a SQLite file.
    #[error("{0}")]
    Url(String),
    /// The folder or the file cannot be made, made private, or moved aside.
    #[error("{path}: {error}")]
    File { path: String, error: std::io::Error },
    /// SQLite refuses the file.
    #[error("cannot open the database {path}: {error}")]
    Open {
        path: String,
        error: rusqlite::Error,
    },
    /// The schema cannot be brought up to date.
    #[error("cannot bring the database {path} up to date: {error}")]
    Migrate {
        path: String,
        error: rusqlite_migration::Error,
    },
}

impl From<rusqlite::Error> for StorageError {
    fn from(error: rusqlite::Error) -> Self {
        StorageError::Database(Box::new(error))
    }
}

/// The open database and the box that seals its secret columns.
pub struct Database {
    connection: Mutex<Option<Connection>>,
    /// Set by the first close: the operation in progress, if any, closes the connection.
    closing: AtomicBool,
    secrets: SecretBox,
}

impl std::fmt::Debug for Database {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Database { .. }")
    }
}

impl Database {
    /// Seals secret columns (API keys).
    #[must_use]
    pub fn secrets(&self) -> &SecretBox {
        &self.secrets
    }

    /// Runs `operation` on a blocking thread, one operation at a time.
    ///
    /// # Errors
    /// The database's error, [`StorageError::Closed`] after [`Database::close`], or
    /// [`StorageError::Interrupted`] if the operation panicked.
    pub async fn run<T: Send + 'static>(
        self: &Arc<Self>,
        operation: impl FnOnce(&mut Connection) -> rusqlite::Result<T> + Send + 'static,
    ) -> Result<T, StorageError> {
        let database = Arc::clone(self);
        let joined = tokio::task::spawn_blocking(move || {
            let mut guard = database
                .connection
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if database.closing.load(Ordering::SeqCst) {
                close_in(&mut guard);
            }
            let connection = guard.as_mut().ok_or(StorageError::Closed)?;
            let outcome = panic::catch_unwind(AssertUnwindSafe(|| operation(&mut *connection)));
            // A transaction the operation left open (begun by hand, then an error or a panic) is
            // rolled back, as Python's pool did when a session gave its connection back: it
            // would hold the write lock and refuse the next transaction.
            if !connection.is_autocommit() {
                let _ = connection.execute_batch("ROLLBACK");
            }
            // Closed while it ran: the close did not wait for it, so it closes the connection.
            if database.closing.load(Ordering::SeqCst) {
                close_in(&mut guard);
            }
            match outcome {
                Ok(result) => result.map_err(StorageError::from),
                Err(payload) => Err(StorageError::Interrupted(panic_message(&*payload))),
            }
        })
        .await;
        joined.unwrap_or_else(|error| Err(StorageError::Interrupted(error.to_string())))
    }

    /// Closes the connection once the operation in progress, if any, ends. Later operations
    /// fail with [`StorageError::Closed`]. After [`Database::close_by`] gave up waiting, it does
    /// not wait either: that operation closes the connection when it ends.
    pub fn close(&self) {
        if self.closing.swap(true, Ordering::SeqCst) {
            self.try_close();
        } else {
            close_in(
                &mut self
                    .connection
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner),
            );
        }
    }

    /// [`Database::close`], waiting for the operation in progress no later than `deadline` (one
    /// waiting out another program's lock takes up to the 5 s busy timeout). Past it, that
    /// operation closes the connection when it ends; a process that exits first loses only
    /// that operation, since what was committed is in the file or its write-ahead log.
    pub async fn close_by(&self, deadline: tokio::time::Instant) {
        self.closing.store(true, Ordering::SeqCst);
        while !self.try_close() && tokio::time::Instant::now() < deadline {
            let next = tokio::time::Instant::now() + Duration::from_millis(10);
            tokio::time::sleep_until(next.min(deadline)).await;
        }
    }

    /// Closes the connection now, or, while an operation holds it, as soon as that operation
    /// ends: never waits (a forced quit's drop, which must not wait out a busy timeout).
    pub fn close_soon(&self) {
        self.closing.store(true, Ordering::SeqCst);
        self.try_close();
    }

    /// Closes the connection if no operation holds it; whether it is closed now.
    fn try_close(&self) -> bool {
        match self.connection.try_lock() {
            Ok(mut guard) => close_in(&mut guard),
            Err(TryLockError::Poisoned(poisoned)) => close_in(&mut poisoned.into_inner()),
            Err(TryLockError::WouldBlock) => return false,
        }
        true
    }
}

/// Closes the connection in `guard`, if it is still open.
fn close_in(guard: &mut MutexGuard<'_, Option<Connection>>) {
    if let Some(connection) = guard.take() {
        // A connection that will not close cleanly is dropped all the same.
        let _ = connection.close();
    }
}

/// What a panic said, for [`StorageError::Interrupted`].
fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    let said = payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("no message");
    format!("the operation panicked: {said}")
}

/// The file behind a `sqlite:///` URL, read as `SQLAlchemy`'s `make_url` reads it. Only SQLite is
/// supported.
///
/// # Errors
/// The message the Python api gives: `VT_DATABASE_URL must point to a SQLite file, …`, or
/// `SQLAlchemy`'s for a URL it cannot parse.
pub fn sqlite_path(url: &str) -> Result<PathBuf, String> {
    let parsed = DatabaseUrl::parse(url)?;
    let backend = parsed
        .drivername
        .split('+')
        .next()
        .unwrap_or(&parsed.drivername);
    match parsed.database.as_deref() {
        Some(database) if backend == "sqlite" && !database.is_empty() && database != ":memory:" => {
            Ok(python_path(database))
        }
        _ => Err(format!(
            "VT_DATABASE_URL must point to a SQLite file, e.g. sqlite:///data/voice-tutor.db \
             (got {})",
            parsed.render()
        )),
    }
}

/// Opens (or creates) the database and brings its schema up to date. Blocking.
///
/// # Errors
/// A bad URL, a file that cannot be made private or moved aside, or SQLite refusing it.
pub fn open_database(url: &str, master: &MasterKey) -> Result<Arc<Database>, DatabaseError> {
    let path = sqlite_path(url).map_err(DatabaseError::Url)?;
    let shown = path.display().to_string();
    let file_error = |path: &Path| {
        let path = path.display().to_string();
        move |error| DatabaseError::File { path, error }
    };
    if let Some(folder) = path
        .parent()
        .filter(|folder| !folder.as_os_str().is_empty())
    {
        private_folder(folder).map_err(file_error(folder))?;
    }
    let mut held = Held::new(&path, std::thread::sleep);
    if held
        .retried(|| is_legacy(&path))
        .map_err(file_error(&path))?
    {
        let aside = move_aside_held(&path, |from, to| fs::rename(from, to), &mut held)
            .map_err(file_error(&path))?;
        tracing::warn!(
            "The settings database {shown} is from voice-tutor 0.2 (SQLCipher), which this \
             version cannot read. It was moved to {}, and a new one created: enter the \
             settings saved in the app (providers, API keys, voices) again.",
            aside.display()
        );
    }
    private_file(&path).map_err(file_error(&path))?;

    let open_error = |error| DatabaseError::Open {
        path: shown.clone(),
        error,
    };
    let mut connection = Connection::open(&path).map_err(open_error)?;
    configure(&connection).map_err(open_error)?;
    migrations()
        .to_latest(&mut connection)
        .map_err(|error| DatabaseError::Migrate {
            path: shown.clone(),
            error,
        })?;
    Ok(Arc::new(Database {
        connection: Mutex::new(Some(connection)),
        closing: AtomicBool::new(false),
        secrets: SecretBox::new(derive_key(&master.value, "columns")),
    }))
}

/// Saves the single row (`id = 1`) of a settings table: UPDATE (with `updated_at`), then INSERT
/// if there was no row. `table` and the column names are the code's own, never the user's.
///
/// # Errors
/// The database's error.
pub fn write_single_row(
    transaction: &Transaction,
    table: &str,
    values: &[(&str, &dyn ToSql)],
) -> rusqlite::Result<()> {
    let parameters: Vec<&dyn ToSql> = values.iter().map(|(_, value)| *value).collect();
    let assignments: Vec<String> = values
        .iter()
        .map(|(column, _)| format!("{column} = ?"))
        .collect();
    let updated = transaction.execute(
        &format!(
            "UPDATE {table} SET {}, updated_at = CURRENT_TIMESTAMP WHERE id = 1",
            assignments.join(", ")
        ),
        parameters.as_slice(),
    )?;
    if updated == 0 {
        let columns: Vec<&str> = values.iter().map(|(column, _)| *column).collect();
        let marks = vec!["?"; values.len()].join(", ");
        transaction.execute(
            &format!(
                "INSERT INTO {table} (id, {}) VALUES (1, {marks})",
                columns.join(", ")
            ),
            parameters.as_slice(),
        )?;
    }
    Ok(())
}

/// Foreign keys enforced, deleted data (an old API key) overwritten rather than left in free
/// pages, a write-ahead log, and writes that wait for another connection's.
fn configure(connection: &Connection) -> rusqlite::Result<()> {
    connection.busy_timeout(BUSY_TIMEOUT)?;
    connection.pragma_update(None, "foreign_keys", "ON")?;
    connection.pragma_update(None, "secure_delete", "ON")?;
    connection.query_row("PRAGMA journal_mode = WAL", [], |_| Ok(()))?;
    Ok(())
}

/// The folder, and any missing parent, made only its owner can use (0700).
fn private_folder(folder: &Path) -> std::io::Result<()> {
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(folder)
}

/// The file created 0600 if missing, and made 0600 if older and readable by others. SQLite
/// gives its `-wal` and `-shm` files the database's mode.
fn private_file(path: &Path) -> std::io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(false);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    drop(options.open(path)?);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

/// A file that holds something and is not SQLite: the v0.2 `SQLCipher` database. A missing or
/// empty file is not.
fn is_legacy(path: &Path) -> std::io::Result<bool> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    let mut start = Vec::with_capacity(SQLITE_HEADER.len());
    file.take(SQLITE_HEADER.len() as u64)
        .read_to_end(&mut start)?;
    Ok(!start.is_empty() && start != SQLITE_HEADER)
}

/// `path` with `suffix` added to its name.
fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = OsString::from(path.as_os_str());
    name.push(suffix);
    PathBuf::from(name)
}

/// Moves the file and its `-wal` (which holds its latest commits) to the first free name of
/// `<file>.sqlcipher-v0.2`, `.1`, `.2`…, through `rename`, then its `-shm` when it can (an index
/// SQLite rebuilds: a refusal is only told). A rename refused because another program holds the
/// file is tried again every 250 ms for up to 5 s, sleeping with `sleep`, with one WARN on the
/// first refusal. Both data files move or neither does: a `-wal` that cannot follow brings the
/// file back, so the next start finds v0.2's files as they were and moves them again.
///
/// # Errors
/// The file or its `-wal` cannot be moved: the last refusal once 5 s have gone, or any other
/// error at once.
pub fn move_aside_with(
    path: &Path,
    rename: impl FnMut(&Path, &Path) -> std::io::Result<()>,
    sleep: impl FnMut(Duration),
) -> std::io::Result<PathBuf> {
    move_aside_held(path, rename, &mut Held::new(path, sleep))
}

/// [`move_aside_with`], its retries counted in `held`, which the read before it shares.
fn move_aside_held<S: FnMut(Duration)>(
    path: &Path,
    mut rename: impl FnMut(&Path, &Path) -> std::io::Result<()>,
    held: &mut Held<'_, S>,
) -> std::io::Result<PathBuf> {
    let mut aside = with_suffix(path, LEGACY_SUFFIX);
    let mut attempt = 0_u32;
    while fs::symlink_metadata(&aside).is_ok() {
        attempt += 1;
        aside = with_suffix(path, &format!("{LEGACY_SUFFIX}.{attempt}"));
    }
    held.retried(|| rename(path, &aside))?;
    let wal = with_suffix(path, "-wal");
    if fs::symlink_metadata(&wal).is_ok()
        && let Err(error) = held.retried(|| rename(&wal, &with_suffix(&aside, "-wal")))
    {
        if let Err(back) = held.retried(|| rename(&aside, path)) {
            tracing::warn!(
                "{} could not be moved back to {} ({back}): restore it by hand before starting \
                 voice-tutor again.",
                aside.display(),
                path.display()
            );
        }
        return Err(error);
    }
    let shm = with_suffix(path, "-shm");
    if fs::symlink_metadata(&shm).is_ok()
        && let Err(error) = held.retried(|| rename(&shm, &with_suffix(&aside, "-shm")))
    {
        tracing::warn!(
            "{} was left in place ({error}): SQLite rebuilds it, nothing of the settings is in it.",
            shm.display()
        );
    }
    Ok(aside)
}

/// The retries of one start's look at a v0.2 file: one budget of [`HELD_RETRY_FOR`] and one
/// WARN, shared by its read and its renames.
struct Held<'a, S> {
    path: &'a Path,
    sleep: S,
    waited: Duration,
    warned: bool,
}

impl<'a, S: FnMut(Duration)> Held<'a, S> {
    fn new(path: &'a Path, sleep: S) -> Self {
        Self {
            path,
            sleep,
            waited: Duration::ZERO,
            warned: false,
        }
    }

    /// `operation`'s result, tried again while another program holds the file and the budget
    /// lasts.
    fn retried<T>(
        &mut self,
        mut operation: impl FnMut() -> std::io::Result<T>,
    ) -> std::io::Result<T> {
        loop {
            match operation() {
                Err(error) if held_by_another(&error) && self.waited < HELD_RETRY_FOR => {
                    if !self.warned {
                        self.warned = true;
                        tracing::warn!(
                            "The settings database {} is in use by another program ({error}); \
                             trying again for up to 5 s.",
                            self.path.display()
                        );
                    }
                    (self.sleep)(HELD_RETRY_EVERY);
                    self.waited += HELD_RETRY_EVERY;
                }
                outcome => return outcome,
            }
        }
    }
}

/// Windows' refusals of a file another program has open: `ERROR_SHARING_VIOLATION` (32),
/// `ERROR_LOCK_VIOLATION` (33) and `ERROR_ACCESS_DENIED` (5), which a pending delete or an
/// antivirus' handle gives. Checked by number on every platform, where rename(2) gives none of
/// them but EIO (5), a failing disk, which is then tried again for 5 s before it is told.
fn held_by_another(error: &std::io::Error) -> bool {
    matches!(error.raw_os_error(), Some(32 | 33 | 5))
}

// ---------------------------------------------------------------- SQLAlchemy's URLs

/// A database URL as `SQLAlchemy`'s `make_url` reads it.
struct DatabaseUrl {
    drivername: String,
    username: Option<String>,
    password: Option<String>,
    host: Option<String>,
    /// As Python's `str(int(port))`: any size, so kept as its digits.
    port: Option<String>,
    database: Option<String>,
    /// In first-seen order; a repeated key collects its values.
    query: Vec<(String, Vec<String>)>,
}

impl DatabaseUrl {
    /// `name://[user[:password]@][host|[ipv6]][:port][/database][?query]`, matched from the start
    /// as `SQLAlchemy`'s pattern is (what follows the match is ignored).
    fn parse(url: &str) -> Result<DatabaseUrl, String> {
        const UNPARSABLE: &str = "Could not parse SQLAlchemy URL from given URL string";
        let chars: Vec<char> = url.chars().collect();
        let text = |from: usize, to: usize| -> String { chars[from..to].iter().collect() };
        let span = |from: usize, keep: &dyn Fn(char) -> bool| {
            from + chars[from..].iter().take_while(|&&c| keep(c)).count()
        };

        let name_end = span(0, &|c| c.is_alphanumeric() || c == '_' || c == '+');
        if name_end == 0 || !chars[name_end..].starts_with(&[':', '/', '/']) {
            return Err(UNPARSABLE.to_owned());
        }
        let drivername = text(0, name_end);
        let mut at = name_end + 3;

        // `(?P<username>[^:/]*)(?::(?P<password>[^@]*))?@`, tried longest username first.
        let mut username = None;
        let mut password = None;
        let user_end = span(at, &|c| c != ':' && c != '/');
        if chars.get(user_end) == Some(&':')
            && let Some(offset) = chars[user_end + 1..].iter().position(|&c| c == '@')
        {
            let sign = user_end + 1 + offset;
            username = Some(text(at, user_end));
            password = Some(text(user_end + 1, sign));
            at = sign + 1;
        }
        if username.is_none()
            && let Some(sign) = (at..user_end).rev().find(|&index| chars[index] == '@')
        {
            username = Some(text(at, sign));
            at = sign + 1;
        }

        // `\[(?P<ipv6host>[^/?]+)\]` or `(?P<ipv4host>[^/:?]+)`, then `:port`.
        let mut host = None;
        if chars.get(at) == Some(&'[') {
            let limit = span(at + 1, &|c| c != '/' && c != '?');
            if let Some(close) = (at + 2..limit).rev().find(|&index| chars[index] == ']') {
                host = Some(text(at + 1, close));
                at = close + 1;
            }
        }
        if host.is_none() {
            let end = span(at, &|c| c != '/' && c != ':' && c != '?');
            if end > at {
                host = Some(text(at, end));
                at = end;
            }
        }
        let mut port = None;
        if chars.get(at) == Some(&':') {
            let end = span(at + 1, &|c| c != '/' && c != '?');
            let written = text(at + 1, end);
            // `URL.create` calls `int()` on any port the pattern found, an empty one too.
            port =
                Some(python_int(&written).ok_or_else(|| {
                    format!("invalid literal for int() with base 10: '{written}'")
                })?);
            at = end;
        }
        let mut database = None;
        if chars.get(at) == Some(&'/') {
            let end = span(at + 1, &|c| c != '?');
            database = Some(unquote(&text(at + 1, end)));
            at = end;
        }
        let mut query: Vec<(String, Vec<String>)> = Vec::new();
        if chars.get(at) == Some(&'?') {
            let end = span(at + 1, &|c| c != '\n');
            for (key, value) in parse_qsl(&text(at + 1, end)) {
                match query.iter_mut().find(|(known, _)| *known == key) {
                    Some((_, values)) => values.push(value),
                    None => query.push((key, vec![value])),
                }
            }
        }
        Ok(DatabaseUrl {
            drivername,
            username: username.map(|name| unquote(&name)),
            password: password.map(|secret| unquote(&secret)),
            host,
            port,
            database,
            query,
        })
    }

    /// `URL.render_as_string()`: the password hidden, the rest quoted as `SQLAlchemy` quotes it.
    fn render(&self) -> String {
        let mut shown = format!("{}://", self.drivername);
        if let Some(username) = &self.username {
            shown.push_str(&quote(username, " +"));
            if self.password.is_some() {
                shown.push_str(":***");
            }
            shown.push('@');
        }
        if let Some(host) = &self.host {
            if host.contains(':') {
                let _ = write!(shown, "[{host}]");
            } else {
                shown.push_str(host);
            }
        }
        if let Some(port) = &self.port {
            let _ = write!(shown, ":{port}");
        }
        if let Some(database) = &self.database {
            shown.push('/');
            shown.push_str(&quote(database, " +/"));
        }
        if !self.query.is_empty() {
            let mut keys: Vec<&(String, Vec<String>)> = self.query.iter().collect();
            keys.sort_by(|left, right| left.0.cmp(&right.0));
            let pairs: Vec<String> = keys
                .iter()
                .flat_map(|(key, values)| {
                    values
                        .iter()
                        .map(move |value| format!("{}={}", quote_plus(key), quote_plus(value)))
                })
                .collect();
            shown.push('?');
            shown.push_str(&pairs.join("&"));
        }
        shown
    }
}

/// Python's `urllib.parse.quote`: UTF-8, letters, digits, `_.-~` and `safe` kept.
fn quote(text: &str, safe: &str) -> String {
    let mut quoted = String::with_capacity(text.len());
    for byte in text.bytes() {
        let kept = byte.is_ascii_alphanumeric()
            || b"_.-~".contains(&byte)
            || (byte.is_ascii() && safe.contains(char::from(byte)));
        if kept {
            quoted.push(char::from(byte));
        } else {
            let _ = write!(quoted, "%{byte:02X}");
        }
    }
    quoted
}

/// Python's `str(int(text))` for a base-10 integer of any size: spaces around, a sign, digits
/// with single underscores between them. `None` where `int()` raises.
fn python_int(text: &str) -> Option<String> {
    let text = python_strip(text);
    let (negative, digits) = match text.strip_prefix('-') {
        Some(digits) => (true, digits),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    let grouped = !digits.is_empty()
        && !digits.starts_with('_')
        && !digits.ends_with('_')
        && !digits.contains("__")
        && digits.chars().all(|c| c.is_ascii_digit() || c == '_');
    if !grouped {
        return None;
    }
    let digits: String = digits.chars().filter(char::is_ascii_digit).collect();
    let significant = digits.trim_start_matches('0');
    Some(match (negative, significant) {
        (_, "") => "0".to_owned(),
        (true, significant) => format!("-{significant}"),
        (false, significant) => significant.to_owned(),
    })
}

/// Python's `quote_plus`: spaces as `+`, nothing else kept.
fn quote_plus(text: &str) -> String {
    quote(text, " ").replace(' ', "+")
}

/// Python's `unquote`: `%XX` decoded, other `%` kept, the bytes read as UTF-8 (bad ones as U+FFFD).
fn unquote(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let escape = (bytes[index] == b'%')
            .then(|| bytes.get(index + 1..index + 3))
            .flatten()
            .filter(|hex| hex.iter().all(u8::is_ascii_hexdigit))
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        if let Some(byte) = escape {
            decoded.push(byte);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

/// Python's `parse_qsl`: `&`-separated `key=value` pairs, `+` as space, blank values dropped.
fn parse_qsl(query: &str) -> Vec<(String, String)> {
    query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .filter(|(_, value)| !value.is_empty())
        .map(|(key, value)| {
            (
                unquote(&key.replace('+', " ")),
                unquote(&value.replace('+', " ")),
            )
        })
        .collect()
}
