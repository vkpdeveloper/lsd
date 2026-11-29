//! The database, on threads of its own: the UI thread never runs a query.
//!
//! One worker per explorer answers requests in order on a read-only
//! connection. Writes (a statement that changes something, or committing
//! edits) open a read-write connection just for that, so a database is only
//! ever opened for writing when the user asked to write. A second thread
//! counts each table's rows, so a slow count never holds up the grid.

use std::borrow::Cow;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rusqlite::types::{ToSqlOutput, ValueRef};
use rusqlite::{Connection, ErrorCode, InterruptHandle, OpenFlags, Statement, ToSql};

use super::sql;
use crate::tui::work::Msg;

/// Rows fetched at a time.
pub const PAGE: usize = 200;
/// Rows kept from a statement that cannot be paged, like a PRAGMA.
const MAX_ROWS: usize = 100_000;
/// How long to wait for another app to let go of the database.
const BUSY: Duration = Duration::from_secs(2);

#[derive(Clone, Debug)]
pub enum Val {
    Null,
    Int(i64),
    Real(f64),
    Text(String),
    /// A BLOB, by its size: grids show the size, never the bytes.
    Blob(usize),
}

impl PartialEq for Val {
    fn eq(&self, other: &Val) -> bool {
        match (self, other) {
            (Val::Null, Val::Null) => true,
            (Val::Int(a), Val::Int(b)) => a == b,
            (Val::Real(a), Val::Real(b)) => a.to_bits() == b.to_bits(),
            (Val::Text(a), Val::Text(b)) => a == b,
            (Val::Blob(a), Val::Blob(b)) => a == b,
            _ => false,
        }
    }
}

impl Eq for Val {}

impl Hash for Val {
    fn hash<H: Hasher>(&self, h: &mut H) {
        std::mem::discriminant(self).hash(h);
        match self {
            Val::Null => {}
            Val::Int(i) => i.hash(h),
            Val::Real(r) => r.to_bits().hash(h),
            Val::Text(s) => s.hash(h),
            Val::Blob(n) => n.hash(h),
        }
    }
}

impl Val {
    fn from_ref(v: ValueRef) -> Val {
        match v {
            ValueRef::Null => Val::Null,
            ValueRef::Integer(i) => Val::Int(i),
            ValueRef::Real(r) => Val::Real(r),
            ValueRef::Text(t) => Val::Text(String::from_utf8_lossy(t).into_owned()),
            ValueRef::Blob(b) => Val::Blob(b.len()),
        }
    }

    /// As SQLite prints it. NULL and BLOBs are drawn apart by the grid.
    pub fn text(&self) -> Cow<'_, str> {
        match self {
            Val::Null => "NULL".into(),
            Val::Int(i) => i.to_string().into(),
            Val::Real(r) if r.fract() == 0.0 && r.abs() < 1e15 => format!("{r:.1}").into(),
            Val::Real(r) => r.to_string().into(),
            Val::Text(s) => s.into(),
            Val::Blob(n) => format!("BLOB {}", crate::fmt::size(*n as u64)).into(),
        }
    }

    pub fn is_number(&self) -> bool {
        matches!(self, Val::Int(_) | Val::Real(_))
    }

    /// Smart case, like the table viewer: a lowercase query ignores case.
    pub fn matches(&self, query: &str) -> bool {
        let text = match self {
            Val::Null | Val::Blob(_) => return false,
            v => v.text(),
        };
        if query.chars().any(char::is_uppercase) {
            text.contains(query)
        } else {
            text.to_lowercase().contains(query)
        }
    }
}

impl ToSql for Val {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(match self {
            Val::Null => ToSqlOutput::Borrowed(ValueRef::Null),
            Val::Int(i) => ToSqlOutput::Borrowed(ValueRef::Integer(*i)),
            Val::Real(r) => ToSqlOutput::Borrowed(ValueRef::Real(*r)),
            Val::Text(s) => ToSqlOutput::Borrowed(ValueRef::Text(s.as_bytes())),
            // Never bound: BLOB cells cannot be edited.
            Val::Blob(_) => return Err(rusqlite::Error::InvalidQuery),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Col {
    pub name: String,
    /// The declared type, or "" when there is none.
    pub kind: String,
}

/// How a table's rows are told apart, for changing them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Key {
    /// The rowid, by a name no column hides: rowid, _rowid_ or oid.
    Rowid(String),
    /// A WITHOUT ROWID table's primary key, by column positions.
    Pk(Vec<usize>),
}

pub struct Object {
    pub name: String,
    pub view: bool,
    pub cols: Vec<Col>,
    pub key: Option<Key>,
    /// Why its rows cannot be changed.
    pub fixed: Option<&'static str>,
}

pub struct Schema {
    pub objects: Vec<Object>,
    pub functions: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct Row {
    /// The values of the table's key, empty when it has none.
    pub key: Vec<Val>,
    pub cells: Vec<Val>,
}

/// What a grid shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    Table {
        name: String,
        key: Option<Key>,
    },
    /// A read-only SELECT, paged by wrapping it.
    Query(String),
}

/// New values for a row's cells, by column.
pub type Cells = Vec<(usize, Val)>;

/// Pending changes to one table.
pub struct Changes {
    pub table: String,
    /// The key's column names: the rowid's, or the primary key's.
    pub key: Vec<String>,
    pub cols: Vec<String>,
    pub deletes: Vec<Vec<Val>>,
    /// Each row's key, and its new values.
    pub updates: Vec<(Vec<Val>, Cells)>,
    pub inserts: Vec<Cells>,
}

pub enum Request {
    Page {
        view: u64,
        source: Source,
        sort: Option<(usize, bool)>,
        page: usize,
    },
    Count {
        view: u64,
        source: Source,
    },
    Find {
        view: u64,
        source: Source,
        sort: Option<(usize, bool)>,
        from: (usize, usize),
        query: String,
        back: bool,
    },
    Run(String),
    Commit {
        changes: Vec<Changes>,
        leave: bool,
    },
}

impl Request {
    fn view(&self) -> Option<u64> {
        match self {
            Request::Page { view, .. }
            | Request::Count { view, .. }
            | Request::Find { view, .. } => Some(*view),
            _ => None,
        }
    }
}

/// What a statement run from the editor did.
pub struct Ran {
    pub cols: Vec<Col>,
    pub rows: Vec<Row>,
    /// The statement can be paged and sorted: `rows` is its first page.
    pub paged: bool,
    /// Rows a write changed, and the table it wrote to.
    pub changed: Option<(usize, Option<String>)>,
    pub took: Duration,
}

pub struct Failure {
    pub msg: String,
    /// Where in the statement SQLite saw the error, in bytes.
    pub offset: Option<usize>,
}

pub enum Reply {
    Opened(Result<Schema, String>),
    Counted(String, u64),
    Page {
        view: u64,
        page: usize,
        rows: Result<(Vec<Col>, Vec<Row>), String>,
    },
    Count {
        view: u64,
        rows: Result<usize, String>,
    },
    Found {
        view: u64,
        at: Result<Option<(usize, usize)>, String>,
    },
    Ran(Result<Ran, Failure>),
    Committed {
        result: Result<usize, String>,
        leave: bool,
    },
}

/// Interrupt handles of the running statements. The UI stops a long query
/// with `interrupt`, and closing the explorer stops everything.
#[derive(Default)]
pub struct Handles {
    closed: AtomicBool,
    work: Mutex<Option<InterruptHandle>>,
    count: Mutex<Option<InterruptHandle>>,
}

impl Handles {
    pub fn interrupt(&self) {
        if let Ok(h) = self.work.lock()
            && let Some(h) = h.as_ref()
        {
            h.interrupt();
        }
    }

    pub fn close(&self) {
        self.closed.store(true, Ordering::Release);
        self.interrupt();
        if let Ok(h) = self.count.lock()
            && let Some(h) = h.as_ref()
        {
            h.interrupt();
        }
    }

    fn set(slot: &Mutex<Option<InterruptHandle>>, c: &Connection) {
        if let Ok(mut h) = slot.lock() {
            *h = Some(c.get_interrupt_handle());
        }
    }
}

/// Starts the worker for the database at `path`. It reads the schema first.
/// Replies go out as `Msg::Db(id, reply)`.
pub fn spawn(path: PathBuf, id: u64, tx: Sender<Msg>) -> (Sender<Request>, Arc<Handles>) {
    let (req_tx, req_rx) = mpsc::channel();
    let handles = Arc::new(Handles::default());
    let h = handles.clone();
    std::thread::spawn(move || {
        let send = |reply| tx.send(Msg::Db(id, reply)).is_ok();
        let ro = match open(&path, false) {
            Ok(c) => c,
            Err(err) => {
                send(Reply::Opened(Err(plain(&err))));
                return;
            }
        };
        Handles::set(&h.work, &ro);
        let mut w = Worker {
            path,
            id,
            ro,
            handles: h,
            tx: tx.clone(),
        };
        w.reload();
        w.serve(req_rx);
    });
    (req_tx, handles)
}

struct Worker {
    path: PathBuf,
    id: u64,
    ro: Connection,
    handles: Arc<Handles>,
    tx: Sender<Msg>,
}

impl Worker {
    fn send(&self, reply: Reply) {
        let _ = self.tx.send(Msg::Db(self.id, reply));
    }

    fn serve(&mut self, rx: Receiver<Request>) {
        while let Ok(first) = rx.recv() {
            let mut batch = vec![first];
            batch.extend(rx.try_iter());
            // Requests for a grid that has since been replaced are dropped.
            let newest = batch.iter().filter_map(Request::view).max();
            for req in batch {
                if self.handles.closed.load(Ordering::Acquire) {
                    return;
                }
                if req.view().is_some_and(|v| Some(v) < newest) {
                    continue;
                }
                self.handle(req);
            }
        }
    }

    fn handle(&mut self, req: Request) {
        match req {
            Request::Page {
                view,
                source,
                sort,
                page,
            } => {
                let rows = fetch(&self.ro, &source, sort, page * PAGE, PAGE).map_err(|e| plain(&e));
                self.send(Reply::Page { view, page, rows });
            }
            Request::Count { view, source } => {
                let rows = count(&self.ro, &source).map_err(|e| plain(&e));
                self.send(Reply::Count { view, rows });
            }
            Request::Find {
                view,
                source,
                sort,
                from,
                query,
                back,
            } => {
                let at = find(&self.ro, &source, sort, from, &query, back).map_err(|e| plain(&e));
                self.send(Reply::Found { view, at });
            }
            Request::Run(sql) => {
                let started = Instant::now();
                let result = self.run(&sql).map(|mut ran| {
                    ran.took = started.elapsed();
                    ran
                });
                let wrote = matches!(
                    &result,
                    Ok(Ran {
                        changed: Some(_),
                        ..
                    })
                );
                self.send(Reply::Ran(result));
                if wrote {
                    self.reload();
                }
            }
            Request::Commit { changes, leave } => {
                let result = self.write(|c| commit(c, &changes));
                let ok = result.is_ok();
                self.send(Reply::Committed { result, leave });
                if ok && !leave {
                    self.reload();
                }
            }
        }
    }

    /// Sends the schema, then counts every table's rows on another thread.
    fn reload(&self) {
        let schema = schema(&self.ro).map_err(|e| plain(&e));
        let names: Vec<String> = match &schema {
            // Not views: counting one runs all of it.
            Ok(s) => s
                .objects
                .iter()
                .filter(|o| !o.view)
                .map(|o| o.name.clone())
                .collect(),
            Err(_) => Vec::new(),
        };
        self.send(Reply::Opened(schema));
        let (path, id, tx, handles) = (
            self.path.clone(),
            self.id,
            self.tx.clone(),
            self.handles.clone(),
        );
        std::thread::spawn(move || {
            let Ok(c) = open(&path, false) else { return };
            Handles::set(&handles.count, &c);
            for name in names {
                if handles.closed.load(Ordering::Acquire) {
                    return;
                }
                let n = c.query_row(
                    &format!("SELECT count(*) FROM {}", sql::quote(&name)),
                    [],
                    |r| r.get::<_, i64>(0),
                );
                if let Ok(n) = n
                    && tx
                        .send(Msg::Db(id, Reply::Counted(name, n.max(0) as u64)))
                        .is_err()
                {
                    return;
                }
            }
        });
    }

    /// Runs `f` on a read-write connection opened just for it.
    fn write<T>(
        &self,
        f: impl FnOnce(&mut Connection) -> rusqlite::Result<T>,
    ) -> Result<T, String> {
        let mut c = open(&self.path, true).map_err(|e| plain(&e))?;
        Handles::set(&self.handles.work, &c);
        let result = f(&mut c).map_err(|e| plain(&e));
        Handles::set(&self.handles.work, &self.ro);
        result
    }

    fn run(&mut self, src: &str) -> Result<Ran, Failure> {
        let failure = |e: rusqlite::Error| {
            let offset = match &e {
                rusqlite::Error::SqlInputError { offset, .. } => usize::try_from(*offset).ok(),
                _ => None,
            };
            Failure {
                msg: plain(&e),
                offset,
            }
        };
        let mut stmt = self.ro.prepare(src).map_err(failure)?;
        let cols = columns(&stmt);
        let mut ran = Ran {
            cols,
            rows: Vec::new(),
            paged: false,
            changed: None,
            took: Duration::ZERO,
        };
        if stmt.readonly() {
            if ran.cols.is_empty() {
                stmt.raw_execute().map_err(failure)?;
                return Ok(ran);
            }
            drop(stmt);
            // A SELECT pages and sorts when wrapped; a PRAGMA cannot be.
            let source = Source::Query(src.to_string());
            if self.ro.prepare(&select(&source, None, 0, 0)).is_ok() {
                ran.rows = fetch(&self.ro, &source, None, 0, PAGE).map_err(failure)?.1;
                ran.paged = true;
            } else {
                let mut stmt = self.ro.prepare(src).map_err(failure)?;
                ran.rows = collect(&mut stmt, None, MAX_ROWS).map_err(failure)?;
            }
            return Ok(ran);
        }
        drop(stmt);
        let (rows, n) = self
            .write(|c| {
                let mut stmt = c.prepare(src)?;
                let rows = if stmt.column_count() == 0 {
                    stmt.raw_execute()?;
                    Vec::new()
                } else {
                    // INSERT ... RETURNING
                    collect(&mut stmt, None, MAX_ROWS)?
                };
                drop(stmt);
                Ok((rows, c.changes() as usize))
            })
            .map_err(|msg| Failure { msg, offset: None })?;
        ran.rows = rows;
        ran.changed = Some((n, sql::written_table(src)));
        Ok(ran)
    }
}

fn open(path: &Path, write: bool) -> rusqlite::Result<Connection> {
    let mode = if write {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    };
    let c = Connection::open_with_flags(path, mode | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    c.busy_timeout(BUSY)?;
    Ok(c)
}

/// An error in plain words.
pub fn plain(e: &rusqlite::Error) -> String {
    let code = e.sqlite_error_code();
    let msg = match code {
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => {
            "The database is busy: another app is using it. Try again in a moment".to_string()
        }
        Some(ErrorCode::OperationInterrupted) => "Stopped".to_string(),
        Some(ErrorCode::NotADatabase) => "Not a database, or it is encrypted".to_string(),
        Some(ErrorCode::DatabaseCorrupt) => "The database is damaged".to_string(),
        Some(ErrorCode::ReadOnly) => "The database is read only".to_string(),
        Some(ErrorCode::CannotOpen) => "Could not open the database".to_string(),
        _ => match e {
            rusqlite::Error::SqliteFailure(_, Some(msg)) => msg.clone(),
            rusqlite::Error::SqlInputError { msg, .. } => msg.clone(),
            e => e.to_string(),
        },
    };
    let mut chars = msg.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().chain(chars).collect(),
        None => msg,
    }
}

fn columns(stmt: &Statement) -> Vec<Col> {
    stmt.columns()
        .map(|c| Col {
            name: c.name().to_string(),
            kind: c.decl_type().unwrap_or("").to_string(),
        })
        .collect()
}

/// Tables and views, their columns, and SQLite's functions.
fn schema(c: &Connection) -> rusqlite::Result<Schema> {
    let mut stmt = c.prepare(
        "SELECT name, type, sql FROM sqlite_schema
         WHERE type IN ('table', 'view') AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\'
         ORDER BY type = 'view', name COLLATE NOCASE",
    )?;
    let list: Vec<(String, String, String)> = stmt
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get::<_, Option<String>>(2)?.unwrap_or_default(),
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut objects = Vec::with_capacity(list.len());
    for (name, kind, src) in list {
        let view = kind == "view";
        // Hidden columns of virtual tables are left out, as `SELECT *` does.
        let info: Vec<(Col, i64)> = c
            .prepare("SELECT name, type, pk FROM pragma_table_xinfo(?1) WHERE hidden <> 1")
            .and_then(|mut s| {
                s.query_map([&name], |r| {
                    Ok((
                        Col {
                            name: r.get(0)?,
                            kind: r.get(1)?,
                        },
                        r.get(2)?,
                    ))
                })?
                .collect()
            })
            .unwrap_or_default();
        let virt = src
            .trim_start()
            .get(..14)
            .is_some_and(|s| s.eq_ignore_ascii_case("create virtual"));
        let (key, fixed) = if view {
            (None, Some("Views are read only"))
        } else if virt {
            (None, Some("Virtual tables are read only here"))
        } else if without_rowid(&src) {
            let pk: Vec<usize> = info
                .iter()
                .enumerate()
                .filter(|(_, (_, pk))| *pk > 0)
                .map(|(i, _)| i)
                .collect();
            (Some(Key::Pk(pk)), None)
        } else {
            match ["rowid", "_rowid_", "oid"].into_iter().find(|alias| {
                !info
                    .iter()
                    .any(|(col, _)| col.name.eq_ignore_ascii_case(alias))
            }) {
                Some(alias) => (Some(Key::Rowid(alias.to_string())), None),
                None => (None, Some("No way to tell its rows apart, read only")),
            }
        };
        objects.push(Object {
            name,
            view,
            cols: info.into_iter().map(|(col, _)| col).collect(),
            key,
            fixed,
        });
    }
    let functions = c
        .prepare("SELECT DISTINCT name FROM pragma_function_list ORDER BY name")
        .and_then(|mut s| s.query_map([], |r| r.get(0))?.collect())
        .unwrap_or_default();
    Ok(Schema { objects, functions })
}

/// Whether a CREATE TABLE statement ends in WITHOUT ROWID.
fn without_rowid(src: &str) -> bool {
    let toks = sql::tokens(src);
    toks.windows(2).any(|w| {
        w[0].text(src).eq_ignore_ascii_case("without")
            && w[1].text(src).eq_ignore_ascii_case("rowid")
    })
}

/// The SELECT for rows `offset..offset + limit` of `source`, sorted by a
/// column. Sorting by position keeps it right for any column name.
fn select(source: &Source, sort: Option<(usize, bool)>, offset: usize, limit: usize) -> String {
    let (from, skip) = match source {
        Source::Table {
            name,
            key: Some(Key::Rowid(alias)),
        } => (format!("SELECT {alias}, * FROM {}", sql::quote(name)), 1),
        Source::Table { name, .. } => (format!("SELECT * FROM {}", sql::quote(name)), 0),
        // On their own lines, so a comment at the end of the query cannot
        // swallow the closing parenthesis.
        Source::Query(q) => (format!("SELECT * FROM (\n{q}\n)"), 0),
    };
    let order = match (sort, source) {
        (None, _) => String::new(),
        (
            Some((c, desc)),
            Source::Table {
                key: Some(Key::Rowid(alias)),
                ..
            },
        ) => {
            // Ties in rowid order, so pages never overlap.
            let dir = if desc { "DESC" } else { "ASC" };
            format!(" ORDER BY {} {dir}, {alias}", c + 1 + skip)
        }
        (Some((c, desc)), _) => {
            let dir = if desc { "DESC" } else { "ASC" };
            format!(" ORDER BY {} {dir}", c + 1 + skip)
        }
    };
    format!("{from}{order} LIMIT {limit} OFFSET {offset}")
}

/// Rows `offset..offset + limit` of `source`, and its columns.
fn fetch(
    c: &Connection,
    source: &Source,
    sort: Option<(usize, bool)>,
    offset: usize,
    limit: usize,
) -> rusqlite::Result<(Vec<Col>, Vec<Row>)> {
    let mut stmt = c.prepare(&select(source, sort, offset, limit))?;
    let key = match source {
        Source::Table { key, .. } => key.as_ref(),
        Source::Query(_) => None,
    };
    let mut cols = columns(&stmt);
    if matches!(key, Some(Key::Rowid(_))) {
        cols.remove(0);
    }
    let rows = collect(&mut stmt, key, limit)?;
    Ok((cols, rows))
}

/// Up to `limit` rows of a statement, with their keys.
fn collect(stmt: &mut Statement, key: Option<&Key>, limit: usize) -> rusqlite::Result<Vec<Row>> {
    let n = stmt.column_count();
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while out.len() < limit
        && let Some(r) = rows.next()?
    {
        let mut cells: Vec<Val> = (0..n)
            .map(|i| r.get_ref(i).map(Val::from_ref))
            .collect::<rusqlite::Result<_>>()?;
        let key = match key {
            Some(Key::Rowid(_)) => vec![cells.remove(0)],
            Some(Key::Pk(cols)) => cols.iter().map(|&i| cells[i].clone()).collect(),
            None => Vec::new(),
        };
        out.push(Row { key, cells });
    }
    Ok(out)
}

fn count(c: &Connection, source: &Source) -> rusqlite::Result<usize> {
    let from = match source {
        Source::Table { name, .. } => sql::quote(name),
        Source::Query(q) => format!("(\n{q}\n)"),
    };
    let n: i64 = c.query_row(&format!("SELECT count(*) FROM {from}"), [], |r| r.get(0))?;
    Ok(n.max(0) as usize)
}

/// The next cell matching `query` after `from` (row, column), or before it
/// with `back`, wrapping around. Reads the rows in order, without keeping them.
fn find(
    c: &Connection,
    source: &Source,
    sort: Option<(usize, bool)>,
    from: (usize, usize),
    query: &str,
    back: bool,
) -> rusqlite::Result<Option<(usize, usize)>> {
    let key = match source {
        Source::Table {
            key: Some(Key::Rowid(_)),
            ..
        } => 1,
        _ => 0,
    };
    // Matches in rows `offset..offset + limit`, in order, until `stop` says so.
    let scan = |offset: usize,
                limit: Option<usize>,
                stop: &mut dyn FnMut((usize, usize)) -> bool| {
        let limit = limit.map_or(-1, |l| l as i64);
        let sql = select(source, sort, offset, 0).replace(" LIMIT 0 ", &format!(" LIMIT {limit} "));
        let mut stmt = c.prepare(&sql)?;
        let n = stmt.column_count();
        let mut rows = stmt.query([])?;
        let mut pos = offset;
        let mut buf = String::new();
        while let Some(r) = rows.next()? {
            for col in key..n {
                if matches(r.get_ref(col)?, query, &mut buf) && stop((pos, col - key)) {
                    return Ok(true);
                }
            }
            pos += 1;
        }
        Ok::<_, rusqlite::Error>(false)
    };
    let mut found = None;
    if back {
        // The last match before the cursor, else the last one after it.
        scan(0, Some(from.0 + 1), &mut |at| {
            if at < from {
                found = Some(at);
            }
            false
        })?;
        if found.is_none() {
            scan(from.0, None, &mut |at| {
                found = Some(at);
                false
            })?;
        }
    } else {
        scan(from.0, None, &mut |at| {
            if at > from {
                found = Some(at);
            }
            found.is_some()
        })?;
        if found.is_none() {
            scan(0, Some(from.0 + 1), &mut |at| {
                found = Some(at);
                true
            })?;
        }
    }
    Ok(found)
}

/// `Val::matches` without making a String of every cell, which keeps a
/// search through millions of rows quick.
fn matches(v: ValueRef, query: &str, buf: &mut String) -> bool {
    use std::fmt::Write;
    let text = match v {
        ValueRef::Null | ValueRef::Blob(_) => return false,
        ValueRef::Text(t) => match std::str::from_utf8(t) {
            Ok(t) => t,
            Err(_) => return Val::from_ref(v).matches(query),
        },
        ValueRef::Integer(i) => {
            buf.clear();
            let _ = write!(buf, "{i}");
            buf
        }
        ValueRef::Real(_) => return Val::from_ref(v).matches(query),
    };
    if query.chars().any(char::is_uppercase) {
        text.contains(query)
    } else if text.is_ascii() {
        let q = query.as_bytes();
        q.is_empty()
            || text
                .as_bytes()
                .windows(q.len())
                .any(|w| w.eq_ignore_ascii_case(q))
    } else {
        text.to_lowercase().contains(query)
    }
}

/// Applies every change in one transaction: all of it lands, or none.
fn commit(c: &mut Connection, changes: &[Changes]) -> rusqlite::Result<usize> {
    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let mut n = 0;
    for ch in changes {
        let table = sql::quote(&ch.table);
        let col = |i: usize| sql::quote(&ch.cols[i]);
        // `WHERE k1 = ?{from} AND k2 = ?{from + 1}`
        let by_key = |from: usize| {
            ch.key
                .iter()
                .enumerate()
                .map(|(i, k)| format!("{} = ?{}", sql::quote(k), from + i))
                .collect::<Vec<_>>()
                .join(" AND ")
        };
        for key in &ch.deletes {
            n += tx.execute(
                &format!("DELETE FROM {table} WHERE {}", by_key(1)),
                rusqlite::params_from_iter(key),
            )?;
        }
        for (key, sets) in &ch.updates {
            let set = sets
                .iter()
                .enumerate()
                .map(|(i, (c, _))| format!("{} = ?{}", col(*c), i + 1))
                .collect::<Vec<_>>()
                .join(", ");
            let params = sets.iter().map(|(_, v)| v).chain(key);
            n += tx.execute(
                &format!("UPDATE {table} SET {set} WHERE {}", by_key(sets.len() + 1)),
                rusqlite::params_from_iter(params),
            )?;
        }
        for values in &ch.inserts {
            let sql = if values.is_empty() {
                format!("INSERT INTO {table} DEFAULT VALUES")
            } else {
                let names: Vec<String> = values.iter().map(|(c, _)| col(*c)).collect();
                let marks: Vec<String> = (1..=values.len()).map(|i| format!("?{i}")).collect();
                format!(
                    "INSERT INTO {table} ({}) VALUES ({})",
                    names.join(", "),
                    marks.join(", ")
                )
            };
            n += tx.execute(
                &sql,
                rusqlite::params_from_iter(values.iter().map(|(_, v)| v)),
            )?;
        }
    }
    tx.commit()?;
    Ok(n)
}

/// A table or view in the preview pane.
pub struct Brief {
    pub name: String,
    pub view: bool,
    pub rows: Option<u64>,
    pub cols: Vec<String>,
}

/// Tables and views of the database at `path`, with their columns and row
/// counts, for the preview pane. Counting stops after a second, so a huge
/// database still previews quickly.
pub fn brief(path: &Path) -> Result<Vec<Brief>, String> {
    let c = open(path, false).map_err(|e| plain(&e))?;
    c.busy_timeout(Duration::from_millis(300))
        .map_err(|e| plain(&e))?;
    let schema = schema(&c).map_err(|e| plain(&e))?;
    let started = Instant::now();
    Ok(schema
        .objects
        .into_iter()
        .take(100)
        .map(|o| {
            let rows = (!o.view && started.elapsed() < Duration::from_secs(1))
                .then(|| {
                    c.query_row(
                        &format!("SELECT count(*) FROM {}", sql::quote(&o.name)),
                        [],
                        |r| r.get::<_, i64>(0),
                    )
                    .ok()
                })
                .flatten()
                .map(|n| n.max(0) as u64);
            Brief {
                name: o.name,
                view: o.view,
                rows,
                cols: o.cols.into_iter().map(|c| c.name).collect(),
            }
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db(setup: &str) -> (tempdir::Dir, PathBuf) {
        let dir = tempdir::Dir::new();
        let path = dir.0.join("t.db");
        Connection::open(&path)
            .unwrap()
            .execute_batch(setup)
            .unwrap();
        (dir, path)
    }

    mod tempdir {
        pub struct Dir(pub std::path::PathBuf);
        impl Dir {
            pub fn new() -> Dir {
                use std::sync::atomic::{AtomicUsize, Ordering};
                static N: AtomicUsize = AtomicUsize::new(0);
                let p = std::env::temp_dir().join(format!(
                    "lsd-db-test-{}-{}",
                    std::process::id(),
                    N.fetch_add(1, Ordering::Relaxed)
                ));
                std::fs::create_dir_all(&p).unwrap();
                Dir(p)
            }
        }
        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }

    fn table(c: &Connection, name: &str) -> Source {
        let s = schema(c).unwrap();
        let o = s.objects.iter().find(|o| o.name == name).unwrap();
        Source::Table {
            name: name.into(),
            key: o.key.clone(),
        }
    }

    #[test]
    fn keeps_null_apart_from_empty_text_and_blobs_as_sizes() {
        let (_d, path) =
            db("CREATE TABLE t (a, b); INSERT INTO t VALUES (NULL, ''), (x'0102', 1.0);");
        let c = open(&path, false).unwrap();
        let (_, rows) = fetch(&c, &table(&c, "t"), None, 0, PAGE).unwrap();
        assert_eq!(rows[0].cells, [Val::Null, Val::Text(String::new())]);
        assert_eq!(rows[1].cells, [Val::Blob(2), Val::Real(1.0)]);
        assert_eq!(rows[1].cells[1].text(), "1.0");
        assert_eq!(rows[0].key, [Val::Int(1)]);
        assert!(!Val::Null.matches("null"));
        // The search's fast path agrees with `Val::matches`.
        let mut buf = String::new();
        for (v, q, hit) in [
            (ValueRef::Text(b"Hello"), "ell", true),
            (ValueRef::Text(b"Hello"), "hel", true),
            (ValueRef::Text(b"Hello"), "HEL", false),
            (ValueRef::Text("Ünïcode".as_bytes()), "ünï", true),
            (ValueRef::Integer(1234), "23", true),
            (ValueRef::Real(1.0), "1.0", true),
            (ValueRef::Null, "", false),
        ] {
            assert_eq!(matches(v, q, &mut buf), hit, "{q}");
            assert_eq!(Val::from_ref(v).matches(q), hit, "{q}");
        }
    }

    #[test]
    fn views_and_shadowed_rowids_are_read_only() {
        let (_d, path) = db("CREATE TABLE t (id INTEGER PRIMARY KEY, x);
             CREATE TABLE odd (rowid, _rowid_, oid);
             CREATE TABLE pk (a TEXT, b INT, c, PRIMARY KEY (a, b)) WITHOUT ROWID;
             CREATE VIEW v AS SELECT x FROM t;");
        let c = open(&path, false).unwrap();
        let s = schema(&c).unwrap();
        let get = |n: &str| s.objects.iter().find(|o| o.name == n).unwrap();
        assert_eq!(get("t").key, Some(Key::Rowid("rowid".into())));
        assert_eq!(get("pk").key, Some(Key::Pk(vec![0, 1])));
        assert_eq!(get("odd").key, None);
        assert!(get("v").view);
        assert_eq!(get("v").key, None);
        assert_eq!(get("v").fixed, Some("Views are read only"));
    }

    #[test]
    fn pages_sort_and_count() {
        let (_d, path) = db("CREATE TABLE t (n INTEGER, s TEXT);
             WITH RECURSIVE i(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM i WHERE x < 450)
             INSERT INTO t SELECT x, 'r' || x FROM i;");
        let c = open(&path, false).unwrap();
        let t = table(&c, "t");
        assert_eq!(count(&c, &t).unwrap(), 450);
        let (cols, rows) = fetch(&c, &t, Some((0, true)), 400, PAGE).unwrap();
        assert_eq!(
            cols[0],
            Col {
                name: "n".into(),
                kind: "INTEGER".into()
            }
        );
        assert_eq!(rows.len(), 50);
        assert_eq!(rows[0].cells[0], Val::Int(50));
        // A query pages and sorts the same way.
        let q = Source::Query("SELECT s FROM t WHERE n > 440 -- note".into());
        assert_eq!(count(&c, &q).unwrap(), 10);
        let (_, rows) = fetch(&c, &q, Some((0, false)), 0, 3).unwrap();
        assert_eq!(rows[0].cells[0], Val::Text("r441".into()));
        // Finding wraps around.
        assert_eq!(
            find(&c, &t, None, (5, 1), "r3", false).unwrap(),
            Some((29, 1))
        );
        assert_eq!(
            find(&c, &t, None, (440, 0), "r3", false).unwrap(),
            Some((2, 1))
        );
        assert_eq!(
            find(&c, &t, None, (5, 0), "r3", true).unwrap(),
            Some((2, 1))
        );
    }

    #[test]
    fn commits_all_edits_in_one_transaction_or_none() {
        let (_d, path) = db(
            "CREATE TABLE t (id INTEGER PRIMARY KEY, n INTEGER NOT NULL, s TEXT);
             INSERT INTO t VALUES (1, 10, 'a'), (2, 20, 'b'), (3, 30, 'c');",
        );
        let changes = |n: Val| Changes {
            table: "t".into(),
            key: vec!["rowid".into()],
            cols: vec!["id".into(), "n".into(), "s".into()],
            deletes: vec![vec![Val::Int(3)]],
            updates: vec![
                (vec![Val::Int(1)], vec![(2, Val::Null)]),
                (vec![Val::Int(2)], vec![(1, n)]),
            ],
            inserts: vec![vec![(1, Val::Int(40)), (2, Val::Text(String::new()))]],
        };
        let mut c = open(&path, true).unwrap();
        let all = || {
            let c = open(&path, false).unwrap();
            let t = table(&c, "t");
            fetch(&c, &t, None, 0, PAGE).unwrap().1
        };
        let before: Vec<_> = all().into_iter().map(|r| r.cells).collect();
        // The second update breaks NOT NULL: the delete and first update roll back.
        assert!(commit(&mut c, &[changes(Val::Null)]).is_err());
        let after: Vec<_> = all().into_iter().map(|r| r.cells).collect();
        assert_eq!(before, after);
        assert_eq!(commit(&mut c, &[changes(Val::Int(21))]).unwrap(), 4);
        let rows: Vec<_> = all().into_iter().map(|r| r.cells).collect();
        assert_eq!(
            rows,
            [
                vec![Val::Int(1), Val::Int(10), Val::Null],
                vec![Val::Int(2), Val::Int(21), Val::Text("b".into())],
                // Without AUTOINCREMENT the deleted rowid is free again.
                vec![Val::Int(3), Val::Int(40), Val::Text(String::new())],
            ]
        );
    }

    #[test]
    fn browsing_never_writes() {
        let (_d, path) = db("CREATE TABLE t (x); INSERT INTO t VALUES (1);");
        let before = std::fs::read(&path).unwrap();
        let c = open(&path, false).unwrap();
        let t = table(&c, "t");
        fetch(&c, &t, Some((0, true)), 0, PAGE).unwrap();
        count(&c, &t).unwrap();
        let err = c.execute("INSERT INTO t VALUES (2)", []).unwrap_err();
        assert_eq!(plain(&err), "The database is read only");
        drop(c);
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
}
