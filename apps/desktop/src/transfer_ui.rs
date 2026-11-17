//! File ▸ Export Result as…, Import into Table…, Create Table from File…, Transfer Result to
//! Connection… (Phase 15).
//!
//! Every one of them is a background task with a live row count in the status bar and a Stop:
//! the work runs on `dbengine::runtime()` (exports on a thread of their own, because the core's
//! export drives cursor fetches with `block_on`), each batch reports its running total to the UI
//! thread, and the tab holds one [`RunningTask`] whose cancel reaches the cursor or the stopper
//! the core handed out. Only one task per tab. The rules live in `state::transfer` and are unit
//! tested there; the file formats and the stepping live in `dbengine::ops::transfer`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use dbconn::{CursorCancel, RelationKind};
use dbengine::Connection;
use dbengine::ops::browse;
use dbengine::ops::transfer::{self as core, Format, Step};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::app::{AppWindow, ImportRow, Shell, TransferUi};
use crate::bridge::{self, RunningTask};
use crate::connect_ui::with_shell;
use crate::content::BATCH_ROWS;
use crate::state::navigator::SelectedObject;
use crate::state::transfer::{
    CreateInput, CreateSheet, ExportFormat, ImportSheet, Kind, TransferSheet, default_file_name,
    running_line, table_name_from_file,
};
use crate::state::{TabId, ViewTab, safety};

// ---- what is held -----------------------------------------------------------------------------

/// The one sheet that may be open.
enum Sheet {
    /// The SQL format asks which table the INSERTs name.
    SqlName(SqlExport),
    Import(ImportSheet),
    Create(CreateSheet),
    Transfer(TransferSheet),
}

struct SqlExport {
    tab: TabId,
    conn: Arc<Connection>,
    statement: String,
    name: String,
}

struct Task {
    serial: u64,
    kind: Kind,
    rows: u64,
    stopping: bool,
    /// A transfer writes into another connection: closing the last tab on it must end it too.
    target_session: Option<crate::state::SessionId>,
    running: Option<RunningTask>,
}

#[derive(Default)]
pub struct Controller {
    tasks: RefCell<HashMap<TabId, Task>>,
    next_serial: std::cell::Cell<u64>,
    sheet: RefCell<Option<Sheet>>,
    /// The last failure of each tab's task: the status bar shows it until the banner is dismissed.
    last_error: RefCell<HashMap<TabId, String>>,
    rows: Rc<VecModel<ImportRow>>,
    choices: Rc<VecModel<SharedString>>,
}

type StopHook = Box<dyn Fn() + Send + Sync>;

/// What a worker shares with its Stop: a flag, and the hook that reaches the core's own stop once
/// the cursor or the import exists.
#[derive(Clone, Default)]
struct Handle {
    stop: Arc<AtomicBool>,
    hook: Arc<Mutex<Option<StopHook>>>,
}

impl Handle {
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    fn set_hook(&self, hook: impl Fn() + Send + Sync + 'static) {
        *self.hook.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(hook));
    }

    fn press(&self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(hook) = self.hook.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            hook();
        }
    }
}

fn spawn_cancel(cancel: Arc<dyn CursorCancel>) {
    dbengine::runtime().spawn(async move {
        // A cancel that finds nothing running still succeeds; one that fails has nobody to tell.
        let _ = cancel.cancel().await;
    });
}

/// How a task ended.
enum Ending {
    Done,
    Stopped,
    Failed(String),
}

struct Finished {
    rows: u64,
    ending: Ending,
}

// ---- small rules ------------------------------------------------------------------------------

/// `schema.name`, each part written the way the connection's dialect quotes it.
fn spelled(dialect: &dbsql::Dialect, schema: &str, name: &str) -> String {
    if schema.is_empty() {
        dialect.quote(name)
    } else {
        format!("{}.{}", dialect.quote(schema), dialect.quote(name))
    }
}

fn is_table(kind: RelationKind) -> bool {
    matches!(kind, RelationKind::Table | RelationKind::PartitionedTable)
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Where an export, or a transfer, reads from: the active tab's current result, run again.
struct Source {
    tab: TabId,
    conn: Arc<Connection>,
    statement: String,
    /// The relation's name, or "result" for a query.
    base: String,
}

fn source(shell: &Rc<Shell>) -> Option<Source> {
    let (tab, conn, view) = {
        let state = shell.state.borrow();
        let t = state.tabs.active();
        (t.id, state.active_session().conn.clone()?, t.view)
    };
    match view {
        ViewTab::Content => {
            let tc = shell.content.get(tab)?;
            let (_, relation) = tc.target()?;
            let statement = tc.statement();
            (!statement.trim().is_empty()).then_some(Source {
                tab,
                conn,
                statement,
                base: relation,
            })
        }
        ViewTab::Query => Some(Source {
            tab,
            conn,
            statement: crate::query::held_statement(shell)?,
            base: "result".into(),
        }),
        ViewTab::Structure => None,
    }
}

fn selected_table(shell: &Rc<Shell>) -> Option<(String, String)> {
    let state = shell.state.borrow();
    match &state.tabs.active().selected {
        Some(SelectedObject::Relation { schema, name, kind }) if is_table(*kind) => {
            Some((schema.clone(), name.clone()))
        }
        _ => None,
    }
}

/// The other open connections a transfer can write into, each with the first of its tabs (the
/// handle the sheet and `write_context` work by).
fn other_connected_tabs(shell: &Rc<Shell>, this: TabId) -> Vec<(TabId, String)> {
    let state = shell.state.borrow();
    let own = state.session_id(this);
    let mut seen = std::collections::HashSet::new();
    state
        .tabs_with_sessions()
        .filter(|(t, s)| Some(t.session) != own && s.conn.is_some() && seen.insert(s.id))
        .map(|(t, s)| (t.id, s.title.clone()))
        .collect()
}

fn fail(shell: &Rc<Shell>, message: impl Into<String>) {
    crate::editing::say(shell, message, true);
}

// ---- tasks ------------------------------------------------------------------------------------

/// Registers the tab's one task, or says why there cannot be another.
fn register(shell: &Rc<Shell>, tab: TabId, kind: Kind) -> Option<(u64, Handle)> {
    if shell.transfer.tasks.borrow().contains_key(&tab) {
        fail(
            shell,
            "A transfer is already running in this tab; stop it first.",
        );
        return None;
    }
    let handle = Handle::default();
    let serial = shell.transfer.next_serial.get() + 1;
    shell.transfer.next_serial.set(serial);
    let stop = handle.clone();
    shell.transfer.tasks.borrow_mut().insert(
        tab,
        Task {
            serial,
            kind,
            rows: 0,
            stopping: false,
            target_session: None,
            running: Some(RunningTask::new(kind.label(), move || stop.press())),
        },
    );
    shell.transfer.last_error.borrow_mut().remove(&tab);
    push(shell);
    Some((serial, handle))
}

/// Status bar Stop: ends this tab's task, if it has one. Returns whether there was one.
pub(crate) fn stop_active(shell: &Rc<Shell>) -> bool {
    let tab = shell.state.borrow().tabs.active().id;
    let running = {
        let mut tasks = shell.transfer.tasks.borrow_mut();
        let Some(task) = tasks.get_mut(&tab) else {
            return false;
        };
        task.stopping = true;
        task.running.take()
    };
    if let Some(running) = running {
        running.stop();
    }
    push(shell);
    true
}

fn plural_rows(n: u64) -> String {
    crate::state::query::plural(n, "row", "rows")
}

/// A worker's running total, applied on the UI thread.
fn progress(shell: &Rc<Shell>, tab: TabId, serial: u64, rows: u64) {
    if let Some(task) = shell.transfer.tasks.borrow_mut().get_mut(&tab)
        && task.serial == serial
    {
        task.rows = rows;
    }
    push(shell);
}

/// A reporter the worker may call from any thread.
fn reporter(
    ui: slint::Weak<AppWindow>,
    tab: TabId,
    serial: u64,
) -> impl Fn(u64) + Send + Sync + 'static {
    move |rows| {
        let _ = ui.upgrade_in_event_loop(move |_| {
            with_shell(|shell| progress(shell, tab, serial, rows));
        });
    }
}

/// The task is over: forgets it, then says what happened. `what` is the past-tense sentence for
/// success ("Exported 1,000 rows to x.csv").
fn finish(
    shell: &Rc<Shell>,
    tab: TabId,
    serial: u64,
    done: Finished,
    what: impl FnOnce(u64) -> String,
    verb: &str,
) {
    {
        let mut tasks = shell.transfer.tasks.borrow_mut();
        if tasks.get(&tab).is_none_or(|t| t.serial != serial) {
            return;
        }
        tasks.remove(&tab);
    }
    match done.ending {
        Ending::Done => crate::editing::say(shell, what(done.rows), false),
        Ending::Stopped => crate::editing::say(
            shell,
            format!("{verb} stopped after {}.", plural_rows(done.rows)),
            false,
        ),
        Ending::Failed(message) => {
            let message = format!("{verb} failed after {}: {message}", plural_rows(done.rows));
            shell
                .transfer
                .last_error
                .borrow_mut()
                .insert(tab, message.clone());
            fail(shell, message);
        }
    }
    push(shell);
}

// ---- export -----------------------------------------------------------------------------------

fn export(shell: &Rc<Shell>, index: i32) {
    let Some(format) = ExportFormat::from_index(index) else {
        return;
    };
    let Some(src) = source(shell) else {
        fail(shell, "There is no result to export.");
        return;
    };
    if shell.transfer.tasks.borrow().contains_key(&src.tab) {
        fail(
            shell,
            "A transfer is already running in this tab; stop it first.",
        );
        return;
    }
    if format == ExportFormat::Sql {
        if src.conn.dialect().is_none() {
            fail(
                shell,
                "This connection has no SQL dialect to write INSERT statements in.",
            );
            return;
        }
        *shell.transfer.sheet.borrow_mut() = Some(Sheet::SqlName(SqlExport {
            tab: src.tab,
            conn: src.conn,
            statement: src.statement,
            name: src.base,
        }));
        shell.render();
        return;
    }
    let Some(path) = save_dialog(&src.base, format) else {
        return;
    };
    start_export(shell, src.tab, src.conn, src.statement, format, None, path);
}

/// Test seam: the OS file picker cannot be driven headlessly, so a debug build (and only a debug
/// build) takes the path from `DBCLIENT_TEST_FILE` when it is set. Release builds never read it.
#[cfg(debug_assertions)]
fn forced_path() -> Option<PathBuf> {
    std::env::var_os("DBCLIENT_TEST_FILE").map(PathBuf::from)
}

#[cfg(not(debug_assertions))]
fn forced_path() -> Option<PathBuf> {
    None
}

fn save_dialog(base: &str, format: ExportFormat) -> Option<PathBuf> {
    if let Some(path) = forced_path() {
        return Some(path);
    }
    rfd::FileDialog::new()
        .set_title(format!("Export Result as {}", format.label()))
        .set_file_name(default_file_name(base, format))
        .add_filter(format.label(), &[format.extension()])
        .save_file()
}

fn start_export(
    shell: &Rc<Shell>,
    tab: TabId,
    conn: Arc<Connection>,
    statement: String,
    format: ExportFormat,
    sql_table: Option<String>,
    path: PathBuf,
) {
    let Some((serial, handle)) = register(shell, tab, Kind::Export) else {
        return;
    };
    let report = reporter(shell.ui.clone(), tab, serial);
    let shown = file_name(&path);
    let verb = format.label();
    let ui = shell.ui.clone();
    bridge::spawn(
        &ui,
        run_export(conn, statement, format, sql_table, path, handle, report),
        move |_ui, done: Finished| {
            with_shell(|shell| {
                finish(
                    shell,
                    tab,
                    serial,
                    done,
                    |rows| format!("Exported {} to {shown}.", plural_rows(rows)),
                    &format!("Export as {verb}"),
                )
            })
        },
    );
}

async fn run_export(
    conn: Arc<Connection>,
    statement: String,
    format: ExportFormat,
    sql_table: Option<String>,
    path: PathBuf,
    handle: Handle,
    report: impl Fn(u64) + Send + Sync + 'static,
) -> Finished {
    // A fresh cursor over the same statement: the rows the grid holds are not the result.
    let (mut cursor, cancel) =
        match browse::cursor_and_canceller(&conn, &statement, BATCH_ROWS).await {
            Ok(pair) => pair,
            Err(e) => {
                return Finished {
                    rows: 0,
                    ending: Ending::Failed(e.to_string()),
                };
            }
        };
    let cancel: Arc<dyn CursorCancel> = Arc::from(cancel);
    handle.set_hook(move || spawn_cancel(cancel.clone()));
    if handle.stopped() {
        let _ = cursor.close().await;
        return Finished {
            rows: 0,
            ending: Ending::Stopped,
        };
    }
    let dialect = conn.dialect();
    let flag = handle.stop.clone();
    let (tx, rx) = tokio::sync::oneshot::channel();
    // Its own thread, not a runtime worker: the core's export drives each fetch with `block_on`.
    std::thread::spawn(move || {
        let mut on_batch = |rows: u64| {
            report(rows);
            !flag.load(Ordering::SeqCst)
        };
        let result = match (format.core(), sql_table) {
            (Some(f), _) => core::export(cursor.as_mut(), f, &path, None, &mut on_batch),
            (None, table) => core::export_sql(
                cursor.as_mut(),
                dialect,
                table.as_deref().unwrap_or("result"),
                &path,
                None,
                &mut on_batch,
            ),
        };
        let _ = tx.send(result);
    });
    match rx.await {
        Ok(Ok(rows)) => Finished {
            rows,
            ending: Ending::Done,
        },
        // A stopped export removes its partial file, so no row count is worth reporting.
        Ok(Err(e)) if e.is_cancelled() => Finished {
            rows: 0,
            ending: Ending::Stopped,
        },
        Ok(Err(e)) => Finished {
            rows: 0,
            ending: Ending::Failed(e.to_string()),
        },
        Err(_) => Finished {
            rows: 0,
            ending: Ending::Failed("the export thread ended unexpectedly".into()),
        },
    }
}

// ---- import -----------------------------------------------------------------------------------

fn format_of(path: &Path) -> Result<Format, String> {
    path.extension()
        .and_then(|e| e.to_str())
        .and_then(Format::from_extension)
        .ok_or_else(|| {
            format!(
                "“{}” is not a CSV, TSV, JSON Lines or Parquet file (by its extension).",
                file_name(path)
            )
        })
}

fn open_dialog(title: &str) -> Option<PathBuf> {
    if let Some(path) = forced_path() {
        return Some(path);
    }
    rfd::FileDialog::new()
        .set_title(title)
        .add_filter("Data files", &["csv", "tsv", "jsonl", "ndjson", "parquet"])
        .pick_file()
}

/// The refusals every write shares: a dialect to write in, and the tab's own write guard.
fn write_context(shell: &Rc<Shell>, tab: TabId) -> Result<Arc<Connection>, String> {
    let state = shell.state.borrow();
    let t = state.session_of(tab).ok_or("This tab is gone.")?;
    let conn = t.conn.clone().ok_or("This tab has no connection.")?;
    if conn.dialect().is_none() || !conn.surface().writes_statements {
        return Err("This connection has no SQL dialect to write INSERT statements in.".into());
    }
    safety::guard_write(t)?;
    Ok(conn)
}

fn import_menu(shell: &Rc<Shell>) {
    let tab = shell.state.borrow().tabs.active().id;
    let Some((schema, name)) = selected_table(shell) else {
        fail(shell, "Select a table in the navigator to import into.");
        return;
    };
    if let Err(m) = write_context(shell, tab) {
        fail(shell, m);
        return;
    }
    let Some(path) = open_dialog("Import into Table") else {
        return;
    };
    open_import(shell, tab, path, schema, name);
}

/// Reads the file's columns and the table's, then opens the mapping sheet.
fn open_import(shell: &Rc<Shell>, tab: TabId, path: PathBuf, schema: String, name: String) {
    let format = match format_of(&path) {
        Ok(f) => f,
        Err(m) => return fail(shell, m),
    };
    let conn = match write_context(shell, tab) {
        Ok(c) => c,
        Err(m) => return fail(shell, m),
    };
    let Some(dialect) = conn.dialect() else {
        return;
    };
    let target = spelled(dialect, &schema, &name);
    let (file, rel) = (path.clone(), (schema.clone(), name.clone()));
    bridge::spawn(
        &shell.ui,
        async move {
            let columns = tokio::task::spawn_blocking(move || core::file_columns(&file, format))
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| e.to_string())?;
            let table: Vec<String> = conn
                .driver()
                .columns(&rel.0, &rel.1)
                .await
                .map_err(|e| e.to_string())?
                .into_iter()
                .map(|c| c.name)
                .collect();
            Ok::<_, String>((columns, table, rel))
        },
        move |_ui, read| {
            with_shell(|shell| match read {
                Err(m) => fail(shell, m),
                Ok((file_columns, table_columns, relation)) => {
                    *shell.transfer.sheet.borrow_mut() = Some(Sheet::Import(ImportSheet::new(
                        tab,
                        path,
                        format,
                        target,
                        relation,
                        file_columns,
                        table_columns,
                    )));
                    shell.render();
                }
            })
        },
    );
}

fn start_import(shell: &Rc<Shell>, sheet: ImportSheet) {
    let tab = sheet.tab;
    let conn = match write_context(shell, tab) {
        Ok(c) => c,
        Err(m) => return fail(shell, m),
    };
    let Some((serial, handle)) = register(shell, tab, Kind::Import) else {
        return;
    };
    let report = reporter(shell.ui.clone(), tab, serial);
    let relation = sheet.relation.clone();
    let shown = file_name(&sheet.path);
    let into = sheet.relation.1.clone();
    bridge::spawn(
        &shell.ui,
        run_import(conn, sheet, handle, report),
        move |_ui, done: Finished| {
            with_shell(|shell| {
                finish(
                    shell,
                    tab,
                    serial,
                    done,
                    |rows| format!("Imported {} from {shown} into {into}.", plural_rows(rows)),
                    "Import",
                );
                // Rows already written stay written, so the grid refreshes whatever the ending.
                if shell.content.get(tab).and_then(|tc| tc.target()) == Some(relation) {
                    crate::content::rebrowse(shell, tab);
                }
            })
        },
    );
}

async fn run_import(
    conn: Arc<Connection>,
    sheet: ImportSheet,
    handle: Handle,
    report: impl Fn(u64) + Send + Sync + 'static,
) -> Finished {
    let failed = |rows: u64, m: String| Finished {
        rows,
        ending: Ending::Failed(m),
    };
    let (mut import, stopper) = match core::import_start(
        &conn,
        sheet.format,
        &sheet.path,
        &sheet.target,
        Some(sheet.mapping()),
    )
    .await
    {
        Ok(pair) => pair,
        Err(e) => return failed(0, e.to_string()),
    };
    handle.set_hook(move || {
        let stopper = stopper.clone();
        dbengine::runtime().spawn(async move {
            let _ = stopper.stop().await;
        });
    });
    // In manual-commit mode the import joins the open transaction, as a Save does.
    {
        let _lane = conn.lane().await;
        if let Err(e) = conn
            .session()
            .before_statement(conn.driver().as_ref())
            .await
        {
            return failed(0, e.to_string());
        }
    }
    loop {
        if handle.stopped() {
            return Finished {
                rows: import.loaded(),
                ending: Ending::Stopped,
            };
        }
        let step = {
            let _lane = conn.lane().await;
            import.step().await
        };
        match step {
            Ok(Step::Moved(n)) => report(n),
            Ok(Step::Done(n)) => {
                return Finished {
                    rows: n,
                    ending: Ending::Done,
                };
            }
            Ok(Step::Stopped(n)) => {
                return Finished {
                    rows: n,
                    ending: Ending::Stopped,
                };
            }
            Err(e) if e.is_cancelled() => {
                return Finished {
                    rows: import.loaded(),
                    ending: Ending::Stopped,
                };
            }
            Err(e) => return failed(import.loaded(), e.to_string()),
        }
    }
}

// ---- create table from file -------------------------------------------------------------------

fn create_menu(shell: &Rc<Shell>) {
    let tab = shell.state.borrow().tabs.active().id;
    let conn = match write_context(shell, tab) {
        Ok(c) => c,
        Err(m) => return fail(shell, m),
    };
    let Some(path) = open_dialog("Create Table from File") else {
        return;
    };
    let format = match format_of(&path) {
        Ok(f) => f,
        Err(m) => return fail(shell, m),
    };
    let schema = crate::ddl_ui::default_schema(shell);
    let name = table_name_from_file(&path);
    let file = path.clone();
    let _ = conn;
    bridge::spawn(
        &shell.ui,
        async move {
            // The first 1,000 records, read once; the sheet re-renders from this on every edit.
            tokio::task::spawn_blocking(move || core::infer_schema(&file, format))
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| e.to_string())
        },
        move |_ui, inferred| {
            with_shell(|shell| match inferred {
                Err(m) => fail(shell, m),
                Ok(inferred) => {
                    let mut sheet = CreateSheet {
                        tab,
                        path,
                        format,
                        inferred,
                        input: CreateInput { schema, name },
                        written: None,
                        failure: None,
                        applying: false,
                    };
                    rewrite(shell, &mut sheet);
                    *shell.transfer.sheet.borrow_mut() = Some(Sheet::Create(sheet));
                    shell.render();
                }
            })
        },
    );
}

/// Writes the statement for the sheet's current schema and name, and keeps the input with it.
fn rewrite(shell: &Rc<Shell>, sheet: &mut CreateSheet) {
    let conn = shell
        .state
        .borrow()
        .session_of(sheet.tab)
        .and_then(|t| t.conn.clone());
    let (Some(conn), false) = (conn, sheet.input.name.trim().is_empty()) else {
        sheet.written = None;
        return;
    };
    let Some(dialect) = conn.dialect() else {
        sheet.written = None;
        return;
    };
    let asked = sheet.input.clone();
    let table = spelled(dialect, asked.schema.trim(), asked.name.trim());
    match core::render_create_table(&conn, &table, &sheet.inferred) {
        Ok(sql) => {
            sheet.written = Some(crate::state::ddl::Written::new(asked, sql));
            sheet.failure = None;
        }
        Err(e) => {
            sheet.written = None;
            sheet.failure = Some(e.to_string());
        }
    }
}

fn apply_create(shell: &Rc<Shell>) {
    let (tab, sql, input, path, format) = {
        let mut slot = shell.transfer.sheet.borrow_mut();
        let Some(Sheet::Create(sheet)) = slot.as_mut() else {
            return;
        };
        let Some(sql) = sheet.apply_sql().map(str::to_owned) else {
            return;
        };
        sheet.applying = true;
        sheet.failure = None;
        (
            sheet.tab,
            sql,
            sheet.input.clone(),
            sheet.path.clone(),
            sheet.format,
        )
    };
    let conn = match write_context(shell, tab) {
        Ok(c) => c,
        Err(m) => {
            set_create_failure(shell, m);
            return;
        }
    };
    shell.render();
    bridge::spawn(
        &shell.ui,
        async move {
            dbengine::ops::ddl::apply(&conn, &sql, true)
                .await
                .map_err(|e| e.to_string())?;
            conn.names().forget().await;
            Ok::<(), String>(())
        },
        move |_ui, result| {
            with_shell(|shell| match result {
                Err(m) => set_create_failure(shell, m),
                Ok(()) => created(shell, tab, input, path, format),
            })
        },
    );
}

fn set_create_failure(shell: &Rc<Shell>, message: String) {
    if let Some(Sheet::Create(sheet)) = shell.transfer.sheet.borrow_mut().as_mut() {
        sheet.applying = false;
        sheet.failure = Some(message);
    }
    shell.render();
}

/// The table exists: the navigator reads the schema again with it selected, and the mapping
/// sheet opens on it.
fn created(shell: &Rc<Shell>, tab: TabId, input: CreateInput, path: PathBuf, _format: Format) {
    *shell.transfer.sheet.borrow_mut() = None;
    let (schema, name) = (input.schema.trim().to_owned(), input.name.trim().to_owned());
    shell.update(|s| {
        if let Some((t, session)) = s.tab_and_session_mut(tab) {
            if !schema.is_empty() {
                session.nav.expand_schema(&schema);
            }
            t.selected = Some(SelectedObject::Relation {
                schema: schema.clone(),
                name: name.clone(),
                kind: RelationKind::Table,
            });
        }
    });
    let session = shell.state.borrow().session_id(tab);
    if let Some(session) = session {
        if !schema.is_empty() {
            crate::navigator::load_schema(shell, session, &schema);
        } else {
            crate::navigator::load_roots(shell, session, true);
        }
    }
    open_import(shell, tab, path, schema, name);
}

// ---- transfer ---------------------------------------------------------------------------------

fn transfer_menu(shell: &Rc<Shell>) {
    let Some(src) = source(shell) else {
        fail(shell, "There is no result to transfer.");
        return;
    };
    let targets = other_connected_tabs(shell, src.tab);
    if targets.is_empty() {
        fail(shell, "Open another connection in a tab to transfer into.");
        return;
    }
    *shell.transfer.sheet.borrow_mut() = Some(Sheet::Transfer(TransferSheet {
        tab: src.tab,
        statement: src.statement,
        targets,
        picked: 0,
        table: src.base,
        failure: None,
    }));
    shell.render();
}

fn start_transfer(shell: &Rc<Shell>, sheet: TransferSheet) {
    let Some(target_tab) = sheet.target_tab() else {
        return;
    };
    let target = match write_context(shell, target_tab) {
        Ok(c) => c,
        Err(m) => return fail(shell, format!("The target connection refuses: {m}")),
    };
    let Some(src_conn) = shell
        .state
        .borrow()
        .session_of(sheet.tab)
        .and_then(|t| t.conn.clone())
    else {
        return;
    };
    let tab = sheet.tab;
    let Some((serial, handle)) = register(shell, tab, Kind::Transfer) else {
        return;
    };
    if let Some(task) = shell.transfer.tasks.borrow_mut().get_mut(&tab) {
        task.target_session = shell.state.borrow().session_id(target_tab);
    }
    let report = reporter(shell.ui.clone(), tab, serial);
    let table = sheet.table.trim().to_owned();
    let into = table.clone();
    bridge::spawn(
        &shell.ui,
        run_transfer(src_conn, target, sheet.statement, table, handle, report),
        move |_ui, done: Finished| {
            with_shell(|shell| {
                finish(
                    shell,
                    tab,
                    serial,
                    done,
                    |rows| format!("Transferred {} into {into}.", plural_rows(rows)),
                    "Transfer",
                )
            })
        },
    );
}

async fn run_transfer(
    source: Arc<Connection>,
    target: Arc<Connection>,
    statement: String,
    table: String,
    handle: Handle,
    report: impl Fn(u64) + Send + Sync + 'static,
) -> Finished {
    let failed = |rows: u64, m: String| Finished {
        rows,
        ending: Ending::Failed(m),
    };
    let (mut cursor, cancel) =
        match browse::cursor_and_canceller(&source, &statement, BATCH_ROWS).await {
            Ok(pair) => pair,
            Err(e) => return failed(0, e.to_string()),
        };
    let cancel: Arc<dyn CursorCancel> = Arc::from(cancel);
    let (mut moving, stopper) = match core::transfer_start(&target, &table, cancel) {
        Ok(pair) => pair,
        Err(e) => {
            let _ = cursor.close().await;
            return failed(0, e.to_string());
        }
    };
    // Stopper::stop reaches both ends: the source fetch and the write in flight on the target.
    handle.set_hook(move || {
        let stopper = stopper.clone();
        dbengine::runtime().spawn(async move {
            let _ = stopper.stop().await;
        });
    });
    {
        let _lane = target.lane().await;
        if let Err(e) = target
            .session()
            .before_statement(target.driver().as_ref())
            .await
        {
            let _ = cursor.close().await;
            return failed(0, e.to_string());
        }
    }
    let finished = loop {
        if handle.stopped() {
            break Finished {
                rows: moving.moved(),
                ending: Ending::Stopped,
            };
        }
        let step = {
            // Only the target's lane: one lane at a time, so two transfers in opposite
            // directions cannot wait on each other.
            let _lane = target.lane().await;
            moving.step(cursor.as_mut()).await
        };
        match step {
            Ok(Step::Moved(n)) => report(n),
            Ok(Step::Done(n)) => {
                break Finished {
                    rows: n,
                    ending: Ending::Done,
                };
            }
            Ok(Step::Stopped(n)) => {
                break Finished {
                    rows: n,
                    ending: Ending::Stopped,
                };
            }
            Err(e) if e.is_cancelled() => {
                break Finished {
                    rows: moving.moved(),
                    ending: Ending::Stopped,
                };
            }
            Err(e) => break failed(moving.moved(), e.to_string()),
        }
    };
    let _ = cursor.close().await;
    finished
}

// ---- sheet callbacks --------------------------------------------------------------------------

fn apply(shell: &Rc<Shell>) {
    let sheet = shell.transfer.sheet.borrow_mut().take();
    match sheet {
        None => {}
        Some(Sheet::SqlName(sql)) => {
            if sql.name.trim().is_empty() {
                *shell.transfer.sheet.borrow_mut() = Some(Sheet::SqlName(sql));
                return;
            }
            shell.render();
            let Some(path) = save_dialog(&sql.name, ExportFormat::Sql) else {
                return;
            };
            let table = sql.name.trim().to_owned();
            start_export(
                shell,
                sql.tab,
                sql.conn,
                sql.statement,
                ExportFormat::Sql,
                Some(table),
                path,
            );
        }
        Some(Sheet::Import(s)) => {
            if s.obstacle().is_some() {
                *shell.transfer.sheet.borrow_mut() = Some(Sheet::Import(s));
                return;
            }
            shell.render();
            start_import(shell, s);
        }
        Some(Sheet::Create(s)) => {
            *shell.transfer.sheet.borrow_mut() = Some(Sheet::Create(s));
            apply_create(shell);
        }
        Some(Sheet::Transfer(s)) => {
            if s.obstacle().is_some() {
                *shell.transfer.sheet.borrow_mut() = Some(Sheet::Transfer(s));
                return;
            }
            shell.render();
            start_transfer(shell, s);
        }
    }
}

fn cancel(shell: &Rc<Shell>) {
    // A Create sheet mid-Apply stays: cancelling would not stop the statement.
    if matches!(
        shell.transfer.sheet.borrow().as_ref(),
        Some(Sheet::Create(c)) if c.applying
    ) {
        return;
    }
    *shell.transfer.sheet.borrow_mut() = None;
    shell.render();
}

fn edit_name(shell: &Rc<Shell>, text: String) {
    let mut slot = shell.transfer.sheet.borrow_mut();
    match slot.as_mut() {
        Some(Sheet::SqlName(s)) => s.name = text,
        Some(Sheet::Transfer(s)) => {
            s.table = text;
            s.failure = None;
        }
        Some(Sheet::Create(s)) => {
            s.input.name = text;
            let mut owned = std::mem::replace(
                s,
                CreateSheet {
                    tab: s.tab,
                    path: PathBuf::new(),
                    format: s.format,
                    inferred: s.inferred.clone(),
                    input: s.input.clone(),
                    written: None,
                    failure: None,
                    applying: false,
                },
            );
            drop(slot);
            rewrite(shell, &mut owned);
            if let Some(Sheet::Create(s)) = shell.transfer.sheet.borrow_mut().as_mut() {
                *s = owned;
            }
            push(shell);
            return;
        }
        _ => return,
    }
    drop(slot);
    push(shell);
}

fn edit_schema(shell: &Rc<Shell>, text: String) {
    let mut owned = {
        let mut slot = shell.transfer.sheet.borrow_mut();
        let Some(Sheet::Create(s)) = slot.as_mut() else {
            return;
        };
        s.input.schema = text;
        CreateSheet {
            tab: s.tab,
            path: s.path.clone(),
            format: s.format,
            inferred: s.inferred.clone(),
            input: s.input.clone(),
            written: None,
            failure: None,
            applying: s.applying,
        }
    };
    rewrite(shell, &mut owned);
    if let Some(Sheet::Create(s)) = shell.transfer.sheet.borrow_mut().as_mut() {
        s.written = owned.written;
        s.failure = owned.failure;
    }
    push(shell);
}

// ---- projection -------------------------------------------------------------------------------

/// Pushes menu availability, the open sheet and the running task's line into the window.
pub(crate) fn push(shell: &Rc<Shell>) {
    let Some(ui) = shell.ui.upgrade() else { return };
    stop_orphans(shell);
    let g = ui.global::<TransferUi>();
    let (tab, has_conn, dialect, writes) = {
        let state = shell.state.borrow();
        let t = state.active_session();
        (
            state.tabs.active().id,
            t.conn.is_some(),
            t.conn.as_ref().and_then(|c| c.dialect()),
            t.conn
                .as_ref()
                .is_some_and(|c| c.surface().writes_statements),
        )
    };
    let idle = !shell.transfer.tasks.borrow().contains_key(&tab);
    let src = if has_conn && idle {
        source(shell)
    } else {
        None
    };
    g.set_can_export(src.is_some());
    g.set_can_export_sql(src.is_some() && dialect.is_some());
    g.set_can_import(idle && dialect.is_some() && writes && selected_table(shell).is_some());
    g.set_can_create_table(idle && dialect.is_some() && writes);
    g.set_can_transfer(
        src.as_ref()
            .is_some_and(|s| !other_connected_tabs(shell, s.tab).is_empty()),
    );

    // The status bar: a running task's count, else the last failure.
    if let Some(task) = shell.transfer.tasks.borrow().get(&tab) {
        ui.set_status_left(running_line(task.kind, task.rows, task.stopping).into());
        ui.set_status_busy(true);
    } else if let Some(message) = shell.transfer.last_error.borrow().get(&tab) {
        ui.set_status_left(message.as_str().into());
    }

    project_sheet(shell, &g);
}

/// What the orange dot in the mapping means. The rows themselves are not parsed at this point
/// (only the header is), so the sheet cannot preview them; the legend is all it can add.
fn unmatched_legend(n: usize) -> String {
    match n {
        0 => String::new(),
        1 => "1 file column is not mapped to a table column and is skipped.".into(),
        n => format!("{n} file columns are not mapped to a table column and are skipped."),
    }
}

fn project_sheet(shell: &Rc<Shell>, g: &TransferUi<'_>) {
    let slot = shell.transfer.sheet.borrow();
    let Some(sheet) = slot.as_ref() else {
        g.set_sheet(0);
        return;
    };
    let t = &shell.transfer;
    let set_text = |old: SharedString, new: &str, set: &dyn Fn(SharedString)| {
        // Not rewritten while equal: the field's caret would jump on every keystroke.
        if old.as_str() != new {
            set(new.into());
        }
    };
    match sheet {
        Sheet::SqlName(s) => {
            g.set_sheet(1);
            g.set_title("Export Result as SQL".into());
            g.set_subtitle("Name the table the INSERT statements write into.".into());
            set_text(g.get_name(), &s.name, &|v| g.set_name(v));
            g.set_failure("".into());
            g.set_can_apply(!s.name.trim().is_empty());
            g.set_apply_label("Choose File…".into());
        }
        Sheet::Import(s) => {
            g.set_sheet(2);
            g.set_title(format!("Import into {}", s.relation.1).into());
            g.set_subtitle(file_name(&s.path).into());
            t.choices.set_vec(
                s.targets()
                    .into_iter()
                    .map(SharedString::from)
                    .collect::<Vec<_>>(),
            );
            g.set_choices(ModelRc::from(t.choices.clone()));
            t.rows.set_vec(
                s.file_columns
                    .iter()
                    .zip(&s.choice)
                    .map(|(file, c)| ImportRow {
                        file: file.as_str().into(),
                        pick: c.map_or(0, |i| i as i32 + 1),
                        matched: c.is_some(),
                    })
                    .collect::<Vec<_>>(),
            );
            g.set_rows(ModelRc::from(t.rows.clone()));
            g.set_legend(unmatched_legend(s.choice.iter().filter(|c| c.is_none()).count()).into());
            let obstacle = s.obstacle();
            g.set_failure(
                s.failure
                    .clone()
                    .or_else(|| obstacle.clone())
                    .unwrap_or_default()
                    .into(),
            );
            g.set_can_apply(obstacle.is_none());
            g.set_apply_label("Import".into());
        }
        Sheet::Create(s) => {
            g.set_sheet(3);
            g.set_title("Create Table from File".into());
            g.set_subtitle(file_name(&s.path).into());
            set_text(g.get_name(), &s.input.name, &|v| g.set_name(v));
            set_text(g.get_schema(), &s.input.schema, &|v| g.set_schema(v));
            g.set_sql(s.sql_text().into());
            g.set_failure(s.failure.clone().unwrap_or_default().into());
            g.set_can_apply(s.can_apply());
            g.set_apply_label(
                if s.applying {
                    "Creating…"
                } else {
                    "Create and Import…"
                }
                .into(),
            );
        }
        Sheet::Transfer(s) => {
            g.set_sheet(4);
            g.set_title("Transfer Result to Connection".into());
            g.set_subtitle("The rows are copied by INSERT; the table must already exist.".into());
            t.choices.set_vec(
                s.targets
                    .iter()
                    .map(|(_, title)| SharedString::from(title.as_str()))
                    .collect::<Vec<_>>(),
            );
            g.set_choices(ModelRc::from(t.choices.clone()));
            g.set_picked(s.picked as i32);
            set_text(g.get_name(), &s.table, &|v| g.set_name(v));
            let obstacle = s.obstacle();
            g.set_failure(
                s.failure
                    .clone()
                    .or_else(|| obstacle.clone())
                    .unwrap_or_default()
                    .into(),
            );
            g.set_can_apply(obstacle.is_none());
            g.set_apply_label("Transfer".into());
        }
    }
}

/// A task holds its own connections, so nothing else would end it when its tab closes: stop it.
/// That is its own tab, or, for a transfer, the connection it writes into.
fn stop_orphans(shell: &Rc<Shell>) {
    let gone: Vec<TabId> = {
        let state = shell.state.borrow();
        let open = |id: TabId| state.tabs.iter().any(|t| t.id == id);
        let session_open = |id: crate::state::SessionId| state.sessions.get(id).is_some();
        shell
            .transfer
            .tasks
            .borrow()
            .iter()
            .filter(|(id, task)| {
                !open(**id) || task.target_session.is_some_and(|s| !session_open(s))
            })
            .map(|(id, _)| *id)
            .collect()
    };
    for id in gone {
        let task = shell.transfer.tasks.borrow_mut().remove(&id);
        if let Some(running) = task.and_then(|t| t.running) {
            running.stop();
        }
    }
}

/// The banner was dismissed: the status bar stops repeating the failure.
pub(crate) fn clear_note(shell: &Rc<Shell>) {
    shell.transfer.last_error.borrow_mut().clear();
}

/// Tabs that closed leave no task or sheet behind. Called from `push` of a closed tab's state is
/// not needed: a task holds its own connection and finishes into a tab that is gone.
pub fn wire(ui: &AppWindow, shell: &Rc<Shell>) {
    let g = ui.global::<TransferUi>();
    g.on_export({
        let shell = shell.clone();
        move |i| export(&shell, i)
    });
    g.on_import({
        let shell = shell.clone();
        move || import_menu(&shell)
    });
    g.on_create_table({
        let shell = shell.clone();
        move || create_menu(&shell)
    });
    g.on_transfer({
        let shell = shell.clone();
        move || transfer_menu(&shell)
    });
    g.on_name_edited({
        let shell = shell.clone();
        move |t| edit_name(&shell, t.to_string())
    });
    g.on_schema_edited({
        let shell = shell.clone();
        move |t| edit_schema(&shell, t.to_string())
    });
    g.on_picked_changed({
        let shell = shell.clone();
        move |i| {
            if let Some(Sheet::Transfer(s)) = shell.transfer.sheet.borrow_mut().as_mut() {
                s.picked = usize::try_from(i).unwrap_or(0);
            }
            push(&shell);
        }
    });
    g.on_row_picked({
        let shell = shell.clone();
        move |row, pick| {
            if let Some(Sheet::Import(s)) = shell.transfer.sheet.borrow_mut().as_mut()
                && let Ok(row) = usize::try_from(row)
            {
                s.set_choice(row, pick);
            }
            push(&shell);
        }
    });
    g.on_apply({
        let shell = shell.clone();
        move || apply(&shell)
    });
    g.on_cancel({
        let shell = shell.clone();
        move || cancel(&shell)
    });
}
