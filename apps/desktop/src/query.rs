//! The Query view: runs the buffer (or a script) on the connection and shows what comes back.
//!
//! The rules that need no window — what to run, where an error lands, how an outcome reads, the
//! buffers — are in `state::query` and are unit tested there. This file starts the work on the
//! tokio runtime and applies its events on the UI thread.
//!
//! How a run is held, because a Run Script is a sequence and not one answer:
//! * The executor takes `conn.lane()` **once, for the whole run**, so no other statement of the
//!   connection slips in between the statements of a script. Stop does not take the lane: it calls
//!   `driver().cancel()`, which exists to interrupt whoever holds it.
//! * The executor sends [`Event`]s, each applied with `upgrade_in_event_loop`. `bridge::spawn`
//!   delivers one result; a result that fills in batch by batch needs many, so the same
//!   mechanism is used directly.
//! * Every event carries the run's generation. A run that is replaced, or whose buffer is closed,
//!   leaves events that find a newer generation (or nothing) and are dropped.
//! * `GridModel` holds one result, the one on show. A script also keeps the first
//!   [`SCRIPT_RESULT_ROWS`] rows of each of its last [`SCRIPT_RESULTS_KEPT`] result sets ([`Keeper`]),
//!   and choosing a Result tab or a Summary row rebuilds the model from those. A result that fell
//!   out of the keeper keeps its one-line summary and says its rows are not kept.
//!
//! Selection: the editor (`ui/editor.slint`) reads the `TextInput`'s byte offsets, `editor::UiEditor`
//! turns them into characters, and ⌘R runs `dbsql::target` of that selection: the selected text, or
//! the statement the caret is in.
//!
//! Phase 10 adds, on this path: the production-danger question before a run, Explain (the same run
//! with the dialect's prefix, whose rows are then read as a plan), and a history entry per statement.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use arrow::array::RecordBatch;
use arrow::datatypes::SchemaRef;
use dbengine::Connection;
use dbengine::ops::query;
use slint::{ComponentHandle, Model, ModelRc, VecModel};

use crate::app::{AppWindow, ContentState, GridColumn, OutcomeRow, QueryUi, Shell};
use crate::bridge::RunningTask;
use crate::connect_ui::with_shell;
use crate::content::{BATCH_ROWS, Generation};
use crate::editor::EditorHandle;
use crate::grid::format;
use crate::grid::model::GridModel;
use crate::state::plan::flatten;
use crate::state::query::{
    Ending, ending_text, error_spot, quote_statement, script_statements, slice_chars,
    statement_to_run, summary_line,
};
use crate::state::{TabId, ViewTab};
use crate::store::history::Origin;

const IDLE_HINT: &str =
    "Run the statement with ⌘R, or the whole buffer statement by statement with ⌥⌘R.";

// ---- the work ---------------------------------------------------------------------------------

/// What the executor tells the UI thread, in order.
enum Event {
    Begin(usize),
    /// The statement has result columns.
    Schema(SchemaRef),
    Batch(RecordBatch),
    Finished {
        index: usize,
        ending: Ending,
        millis: u128,
        /// The server's error position (1-based characters into the statement sent).
        position: Option<u32>,
    },
    /// Nothing more will come.
    End,
}

/// Runs `jobs` in order on the lane and stops at the first statement that does not succeed.
///
/// `holding` says whether this run has the lane. Tabs of one session share the connection, so
/// a run can be queued behind another tab's statement; `driver().cancel()` interrupts whoever holds
/// the connection, so Stop must only call it while it is this run that does (see `begin`).
async fn execute(
    conn: Arc<Connection>,
    jobs: Vec<String>,
    stop: Arc<AtomicBool>,
    holding: Arc<AtomicBool>,
    emit: impl Fn(Event),
) {
    let lane = conn.lane().await;
    holding.store(true, Ordering::SeqCst);
    run_jobs(&conn, &jobs, &stop, &emit).await;
    // Before the lane is let go: a Stop after this point must not cancel the next holder's work.
    holding.store(false, Ordering::SeqCst);
    drop(lane);
    emit(Event::End);
}

async fn run_jobs(conn: &Connection, jobs: &[String], stop: &AtomicBool, emit: &impl Fn(Event)) {
    for (index, sql) in jobs.iter().enumerate() {
        // A Stop pressed while this run waited for the lane, or between two statements.
        if stop.load(Ordering::SeqCst) {
            break;
        }
        emit(Event::Begin(index));
        let started = Instant::now();
        let failed = |e: dbconn::DbError| {
            let position = e.statement_position();
            let ending = if e.is_cancelled() {
                Ending::Stopped
            } else {
                Ending::Failed(e.to_string())
            };
            Event::Finished {
                index,
                ending,
                millis: started.elapsed().as_millis(),
                position,
            }
        };
        let mut stream = match query::run(conn, sql, BATCH_ROWS).await {
            Ok(stream) => stream,
            Err(e) => {
                emit(failed(e));
                break;
            }
        };
        let columns = !stream.schema().fields().is_empty();
        if columns {
            emit(Event::Schema(stream.schema()));
        }
        let mut rows = 0usize;
        let mut capped = false;
        let error = loop {
            match stream.next_batch().await {
                Ok(Some(batch)) => {
                    rows += batch.num_rows();
                    emit(Event::Batch(batch));
                    if rows >= MAX_ROWS {
                        capped = true;
                        break None;
                    }
                }
                Ok(None) => break None,
                Err(e) => break Some(e),
            }
        };
        if let Some(e) = error {
            emit(failed(e));
            break;
        }
        emit(Event::Finished {
            index,
            ending: Ending::Done {
                columns,
                rows,
                affected: stream.rows_affected(),
                capped,
            },
            millis: started.elapsed().as_millis(),
            position: None,
        });
    }
}

// ---- state ------------------------------------------------------------------------------------

/// The most rows of a result that are kept. A result is cut here and its outcome says so.
pub const MAX_ROWS: usize = 1_000_000;

/// How many of `incoming` rows fit under [`MAX_ROWS`] when `have` are already kept.
pub fn rows_to_keep(have: usize, incoming: usize) -> usize {
    incoming.min(MAX_ROWS.saturating_sub(have))
}

/// Rows of one result set that a script keeps for its Result tab. One page's worth: a script of
/// many SELECTs would otherwise hold every statement's full result (up to `MAX_ROWS` each) at once.
const SCRIPT_RESULT_ROWS: usize = 1000;
/// Result sets of one run that are kept; past this the oldest are dropped, which bounds what a
/// run of hundreds of SELECTs can pin in memory (20 x 1000 rows).
const SCRIPT_RESULTS_KEPT: usize = 20;

struct Kept {
    schema: SchemaRef,
    batches: Vec<RecordBatch>,
    rows: usize,
}

/// The result sets a script has produced so far, by statement index.
#[derive(Default)]
struct Keeper {
    sets: BTreeMap<usize, Kept>,
}

impl Keeper {
    /// Statement `index` announced columns. Beyond the limit the oldest set is dropped.
    fn begin(&mut self, index: usize, schema: SchemaRef) {
        self.sets.insert(
            index,
            Kept {
                schema,
                batches: Vec::new(),
                rows: 0,
            },
        );
        while self.sets.len() > SCRIPT_RESULTS_KEPT {
            self.sets.pop_first();
        }
    }

    fn add(&mut self, index: usize, batch: &RecordBatch) {
        let Some(k) = self.sets.get_mut(&index) else {
            return;
        };
        let take = batch.num_rows().min(SCRIPT_RESULT_ROWS - k.rows);
        if take > 0 {
            k.batches.push(batch.slice(0, take));
            k.rows += take;
        }
    }
}

struct Outcome {
    text: String,
    ending: Ending,
    millis: Option<u128>,
}

#[derive(Default)]
struct RunState {
    /// A run is in flight (from Run until its `End`).
    active: bool,
    stopping: bool,
    task: Option<RunningTask>,
    is_script: bool,
    outcomes: Vec<Outcome>,
    /// The outcome the user chose, once they have; before that, the latest with rows.
    chosen: Option<usize>,
    /// The outcome whose rows `model` holds.
    held: Option<usize>,
    pending_schema: Option<SchemaRef>,
    /// A single statement's result line (`2 rows affected · 12 ms`, or the error).
    message: String,
    message_is_error: bool,
    footer: String,
    footer_is_error: bool,
    started: Option<Instant>,
    /// The buffer as it was sent, and where each statement sat in it, so an error position can be
    /// mapped back. Compared with the editor before a caret is placed.
    snapshot: String,
    spans: Vec<dbsql::Span>,
    failed_at: Option<usize>,
    /// This run is an Explain: `Some(product)`. Its rows are read as a plan when it ends, and it
    /// is not put in the history.
    explain: Option<String>,
    /// A script's result sets, for the Result tabs.
    keeper: Keeper,
}

pub struct TabRun {
    model: Rc<GridModel>,
    column_rows: Rc<VecModel<GridColumn>>,
    generation: Generation,
    st: RefCell<RunState>,
}

impl TabRun {
    fn new() -> Self {
        TabRun {
            model: Rc::new(GridModel::new()),
            column_rows: Rc::new(VecModel::default()),
            generation: Generation::default(),
            st: RefCell::new(RunState::default()),
        }
    }

    /// Rows held, for tests and the probe.
    #[allow(dead_code)]
    pub fn rows(&self) -> usize {
        self.model.rows()
    }
}

pub(crate) type Key = (TabId, u64);

#[derive(Default)]
pub struct Controller {
    runs: RefCell<HashMap<Key, Rc<TabRun>>>,
    /// Whose grid `ContentState` holds. The Content tab clears this whenever it paints.
    installed: Cell<Option<Key>>,
    /// Whose text the editor holds.
    shown_buffer: Cell<Option<Key>>,
    outcomes: Rc<VecModel<OutcomeRow>>,
    select_serial: Cell<i32>,
    /// A run waiting for the danger dialog's answer: `script`.
    danger_pending: Cell<Option<bool>>,
}

impl Controller {
    /// The Content tab drew `ContentState`: the Query grid must be installed again next time.
    pub(crate) fn forget_installed(&self) {
        self.installed.set(None);
    }

    fn get(&self, key: Key) -> Option<Rc<TabRun>> {
        self.runs.borrow().get(&key).cloned()
    }

    fn get_or_create(&self, key: Key) -> Rc<TabRun> {
        self.runs
            .borrow_mut()
            .entry(key)
            .or_insert_with(|| Rc::new(TabRun::new()))
            .clone()
    }
}

/// The active tab's id, its active buffer's id, its connection and its view.
pub(crate) fn active(shell: &Rc<Shell>) -> (Key, Option<Arc<Connection>>, ViewTab) {
    let state = shell.state.borrow();
    let tab = state.tabs.active();
    (
        (tab.id, tab.query.active().id),
        state.active_session().conn.clone(),
        tab.view,
    )
}

/// The rows of the active Query buffer's grid, for copy, find and the value pane.
pub(crate) fn grid_model(shell: &Rc<Shell>) -> Option<Rc<GridModel>> {
    let (key, _, view) = active(shell);
    if view != ViewTab::Query {
        return None;
    }
    shell.query.get(key).map(|tr| tr.model.clone())
}

fn project_columns(tr: &TabRun) {
    tr.column_rows.set_vec(
        tr.model
            .schema()
            .fields()
            .iter()
            .map(|f| GridColumn {
                name: f.name().as_str().into(),
                type_label: format::column_type_label(f).into(),
                sort: 0,
            })
            .collect::<Vec<_>>(),
    );
}

/// Replaces a model's rows only when they differ: rebuilding would reset the list's scroll.
fn sync_vec<T: Clone + PartialEq + 'static>(model: &VecModel<T>, rows: Vec<T>) {
    let same = model.row_count() == rows.len()
        && rows
            .iter()
            .enumerate()
            .all(|(i, r)| model.row_data(i).as_ref() == Some(r));
    if !same {
        model.set_vec(rows);
    }
}

// ---- starting a run ---------------------------------------------------------------------------

fn start(shell: &Rc<Shell>, script: bool) {
    begin(shell, script, false, None);
}

/// Starts a run. `confirmed`: the danger question was answered yes. `explain`: `(prefix,
/// product)` to put before each statement, for Explain.
fn begin(shell: &Rc<Shell>, script: bool, confirmed: bool, explain: Option<(String, String)>) {
    let (key, conn, view) = active(shell);
    let Some(conn) = conn else { return };
    if view != ViewTab::Query {
        return;
    }
    let Some(ui) = shell.ui.upgrade() else { return };
    let editor = crate::editor::UiEditor {
        ui: shell.ui.clone(),
    };
    let text = editor.text();
    let dialect = dbsql::for_scheme(conn.scheme());
    // MongoDB and Redis have no SQL dialect here: one buffer is one statement for them.
    let splits = conn.dialect().is_some();
    let spans = if script {
        script_statements(&text, dialect, splits)
    } else {
        let (from, to) = editor.selection();
        statement_to_run(&text, Some(from..to), dialect, splits)
            .into_iter()
            .collect()
    };
    let tr = shell.query.get_or_create(key);
    if tr.st.borrow().active {
        return;
    }
    if spans.is_empty() {
        let mut st = tr.st.borrow_mut();
        *st = RunState {
            message: "Nothing to run.".into(),
            ..RunState::default()
        };
        drop(st);
        reset_result(&tr);
        push(shell);
        return;
    }
    let statements: Vec<String> = spans
        .iter()
        .map(|s| slice_chars(&text, s).to_owned())
        .collect();
    // A script opens on its Summary (one line per statement, errors included); a single
    // statement on its result.
    if let Some(ui) = shell.ui.upgrade() {
        let g = ui.global::<QueryUi>();
        g.set_showing_summary(script);
        g.set_results_collapsed(false);
    }

    // A read-only connection runs nothing that writes: the same refusal the grid's edits give.
    let safety = shell.state.borrow().active_session().safety;
    if safety.read_only && explain.is_none() {
        let worst = statements
            .iter()
            .map(|s| {
                if splits {
                    dbsql::danger(s, dialect)
                } else {
                    non_sql_danger(conn.scheme(), s)
                }
            })
            .max()
            .unwrap_or(dbsql::Danger::Safe);
        if worst >= dbsql::Danger::Modify
            && let Err(refusal) = crate::state::safety::guard_safety(&safety)
        {
            let message = format!("Not run: {refusal} (a {} statement)", worst.name());
            let mut st = tr.st.borrow_mut();
            // Drawn like a statement that failed: a refusal in the muted grey of an idle hint is
            // easy to take for "nothing happened". A script's Summary needs its row to say so.
            *st = RunState {
                message: message.clone(),
                message_is_error: true,
                is_script: script,
                outcomes: vec![Outcome {
                    text: quote_statement(&statements[0]),
                    ending: Ending::Failed(message),
                    millis: None,
                }],
                failed_at: Some(0),
                ..RunState::default()
            };
            drop(st);
            reset_result(&tr);
            push(shell);
            return;
        }
    }

    // A production tab asks before a statement that changes what a relation is.
    let production = shell.state.borrow().active_session().safety.production;
    let redis = conn.scheme() == "redis";
    if production && !confirmed && explain.is_none() && (splits || redis) {
        let worst = statements
            .iter()
            .map(|s| {
                if redis {
                    redis_danger(s)
                } else {
                    dbsql::danger(s, dialect)
                }
            })
            .max()
            .unwrap_or(dbsql::Danger::Safe);
        if worst >= dbsql::Danger::Dangerous {
            let g = ui.global::<QueryUi>();
            g.set_danger_title(
                format!(
                    "Run a {} statement on a production connection?",
                    worst.name()
                )
                .into(),
            );
            let what = if statements.len() == 1 {
                format!("“{}”", quote_statement(&statements[0]))
            } else {
                format!(
                    "{} statements, the worst of them classed {}",
                    statements.len(),
                    worst.name()
                )
            };
            g.set_danger_message(
                format!(
                    "{what}\n\nThis connection is marked production. It cannot always be undone."
                )
                .into(),
            );
            shell.query.danger_pending.set(Some(script));
            g.set_danger_open(true);
            return;
        }
    }

    let jobs: Vec<String> = match &explain {
        Some((prefix, _)) => statements.iter().map(|s| format!("{prefix} {s}")).collect(),
        None => statements,
    };
    shell.editor.clear_plan(key);
    let number = tr.generation.bump();
    let stop = Arc::new(AtomicBool::new(false));
    let holding = Arc::new(AtomicBool::new(false));
    {
        let (stop, holding, conn) = (stop.clone(), holding.clone(), conn.clone());
        let mut st = tr.st.borrow_mut();
        *st = RunState {
            active: true,
            is_script: script,
            started: Some(Instant::now()),
            snapshot: text,
            spans,
            explain: explain.map(|(_, product)| product),
            task: Some(RunningTask::new("Running", move || {
                stop.store(true, Ordering::SeqCst);
                // Queued behind another tab's statement: the flag is all it takes, and cancelling
                // the connection would stop that other tab's statement instead.
                if !holding.load(Ordering::SeqCst) {
                    return;
                }
                let driver = conn.driver().clone();
                dbengine::runtime().spawn(async move {
                    // A cancel that finds nothing running still succeeds.
                    let _ = driver.cancel().await;
                });
            })),
            ..RunState::default()
        };
    }
    reset_result(&tr);
    push(shell);

    let ui = shell.ui.clone();
    dbengine::runtime().spawn(execute(conn, jobs, stop, holding, move |event| {
        let _ = ui.upgrade_in_event_loop(move |_window| {
            with_shell(|shell| apply(shell, key, number, event))
        });
    }));
}

/// The danger dialog was answered.
pub(crate) fn danger_answer(shell: &Rc<Shell>, yes: bool) {
    if let Some(ui) = shell.ui.upgrade() {
        ui.global::<QueryUi>().set_danger_open(false);
        // Takes the keyboard back for the editor (a selection request focuses it).
        let editor = crate::editor::UiEditor {
            ui: shell.ui.clone(),
        };
        let (from, to) = editor.selection();
        editor.set_selection(from, to);
    }
    let pending = shell.query.danger_pending.take();
    if let (true, Some(script)) = (yes, pending) {
        begin(shell, script, true, None);
    }
}

/// ⌥⌘E: the target statement, asked of the server for its plan.
pub(crate) fn explain(shell: &Rc<Shell>) {
    let (key, conn, view) = active(shell);
    let Some(conn) = conn else { return };
    if view != ViewTab::Query {
        return;
    }
    let Some(dialect) = conn.dialect() else {
        return;
    };
    let Some(session) = shell.state.borrow().session_id(key.0) else {
        return;
    };
    if let Some(product) = shell.editor.cached_product(session, &conn) {
        explain_with(shell, dialect.explain_prefix, &product);
        return;
    }
    // Asked once per connection, then kept on its session.
    let asked = conn.clone();
    crate::bridge::spawn(
        &shell.ui,
        async move {
            let driver = asked.driver().clone();
            // Not on the lane: `server_info` is metadata and a run may hold the lane for minutes.
            driver.server_info().await.map(|i| i.product)
        },
        move |_ui: AppWindow, product| {
            with_shell(|shell| {
                let product = product.unwrap_or_default();
                shell
                    .editor
                    .cache_product(session, conn.clone(), product.clone());
                explain_with(shell, dialect.explain_prefix, &product);
            })
        },
    );
}

fn explain_with(shell: &Rc<Shell>, dialect_prefix: Option<&'static str>, product: &str) {
    // The machine-readable form where the product has one, else the dialect's prose EXPLAIN.
    let Some(prefix) = dbsql::plan::prefix(product).or(dialect_prefix) else {
        return;
    };
    begin(
        shell,
        false,
        true,
        Some((prefix.to_owned(), product.to_owned())),
    );
}

/// Puts the kept rows of statement `index` in the grid. False when that statement kept none (it
/// returned no rows, failed, or fell out of the keeper).
fn show_kept(tr: &TabRun, st: &mut RunState, index: usize) -> bool {
    let Some(k) = st.keeper.sets.get(&index) else {
        return false;
    };
    let (schema, batches) = (k.schema.clone(), k.batches.clone());
    tr.model.reset(schema);
    for batch in batches {
        tr.model.append(batch);
    }
    st.held = Some(index);
    project_columns(tr);
    true
}

fn reset_result(tr: &TabRun) {
    tr.model.reset(Arc::new(arrow::datatypes::Schema::empty()));
    tr.column_rows.set_vec(Vec::new());
}

/// ⌘. / the Stop button.
pub(crate) fn stop(shell: &Rc<Shell>) {
    let (key, _, _) = active(shell);
    let Some(tr) = shell.query.get(key) else {
        return;
    };
    let task = {
        let mut st = tr.st.borrow_mut();
        if !st.active {
            return;
        }
        st.stopping = true;
        st.task.take()
    };
    // Whatever was running ends with a "cancelled" error, which `execute` reports as stopped.
    if let Some(task) = task {
        task.stop();
    }
    push(shell);
}

// ---- applying events --------------------------------------------------------------------------

fn apply(shell: &Rc<Shell>, key: Key, number: u64, event: Event) {
    let Some(tr) = shell.query.get(key) else {
        return;
    };
    if !tr.generation.is_current(number) {
        return;
    }
    let mut caret = None;
    let mut failed_statement = false;
    let mut history_entry = None;
    let mut plan_rows: Option<(String, Vec<Vec<String>>)> = None;
    {
        let mut st = tr.st.borrow_mut();
        match event {
            Event::Begin(index) => {
                let text = st
                    .spans
                    .get(index)
                    .map(|s| quote_statement(slice_chars(&st.snapshot, s)))
                    .unwrap_or_default();
                st.outcomes.push(Outcome {
                    text,
                    ending: Ending::Running,
                    millis: None,
                });
            }
            Event::Schema(schema) => {
                if st.is_script {
                    // Replaces the held result only once a row arrives (or the statement ends
                    // with none and nothing is held): a later statement with no rows must not
                    // wipe the rows of an earlier one.
                    let index = st.outcomes.len().saturating_sub(1);
                    st.keeper.begin(index, schema.clone());
                    st.pending_schema = Some(schema);
                } else {
                    tr.model.reset(schema);
                    st.held = Some(0);
                    project_columns(&tr);
                }
            }
            Event::Batch(batch) => {
                if let Some(schema) = st.pending_schema.take() {
                    tr.model.reset(schema);
                    st.held = Some(st.outcomes.len().saturating_sub(1));
                    project_columns(&tr);
                }
                if st.is_script {
                    let index = st.outcomes.len().saturating_sub(1);
                    st.keeper.add(index, &batch);
                }
                let keep = rows_to_keep(tr.model.rows(), batch.num_rows());
                if keep > 0 {
                    tr.model.append(batch.slice(0, keep));
                }
            }
            Event::Finished {
                index,
                ending,
                millis,
                position,
            } => {
                if let Some(schema) = st.pending_schema.take()
                    && st.held.is_none()
                {
                    // Columns and no rows, and nothing else to show: show the empty result.
                    tr.model.reset(schema);
                    st.held = Some(index);
                    project_columns(&tr);
                }
                if let Some(o) = st.outcomes.get_mut(index) {
                    o.ending = ending.clone();
                    o.millis = Some(millis);
                }
                if st.explain.is_none()
                    && let Some(span) = st.spans.get(index)
                    && !matches!(ending, Ending::Stopped)
                {
                    history_entry = Some((
                        slice_chars(&st.snapshot, span).to_owned(),
                        millis as u64,
                        match &ending {
                            Ending::Done {
                                columns: true,
                                rows,
                                ..
                            } => Some(*rows as u64),
                            Ending::Done { affected, .. } => *affected,
                            _ => None,
                        },
                        match &ending {
                            Ending::Failed(m) => Some(m.clone()),
                            _ => None,
                        },
                    ));
                }
                if let Ending::Failed(_) = &ending {
                    failed_statement = true;
                    st.failed_at = Some(index);
                    if let Some(span) = st.spans.get(index).cloned() {
                        let spot = position.and_then(|p| error_spot(&st.snapshot, &span, p));
                        st.footer = match spot {
                            Some(s) => format!("error at line {}, column {}", s.line, s.column),
                            None => "error".into(),
                        };
                        st.footer_is_error = true;
                        caret = spot.map(|s| (s.byte, st.snapshot.clone()));
                    }
                }
                if !st.is_script {
                    match &ending {
                        Ending::Failed(message) => {
                            // A driver that fails on its first page (Elasticsearch) has already
                            // announced columns; an empty grid would hide the message below.
                            if st.held == Some(index) && tr.model.rows() == 0 {
                                st.held = None;
                                reset_result(&tr);
                            }
                            st.message = message.clone();
                            st.message_is_error = true;
                        }
                        Ending::Done { columns: true, .. } => {
                            st.footer = summary_line(&ending, millis);
                        }
                        _ => {
                            // No result columns: "N rows affected · 12 ms".
                            st.message = summary_line(&ending, millis);
                        }
                    }
                }
            }
            Event::End => {
                st.active = false;
                st.task = None;
                if st.is_script {
                    let ok = st
                        .outcomes
                        .iter()
                        .filter(|o| matches!(o.ending, Ending::Done { .. }))
                        .count();
                    let total = st.spans.len();
                    let ms = st.started.map(|t| t.elapsed().as_millis()).unwrap_or(0);
                    if st.failed_at.is_none() {
                        st.footer = format!(
                            "{ok} of {total} statement{} · {ms} ms{}",
                            if total == 1 { "" } else { "s" },
                            if st.stopping { " · stopped" } else { "" }
                        );
                        st.footer_is_error = false;
                    } else if let Some(at) = st.failed_at {
                        let footer = st.footer.clone();
                        st.footer = format!("statement {} failed — {footer} · {ms} ms", at + 1);
                    }
                }
                if st.stopping && !st.is_script && st.outcomes.is_empty() {
                    st.message = "stopped".into();
                }
                if let Some(product) = st.explain.clone()
                    && st.failed_at.is_none()
                    && !st.stopping
                {
                    let rows = (0..tr.model.rows())
                        .map(|r| {
                            (0..tr.model.schema().fields().len())
                                .map(|c| tr.model.cell_text(r, c).unwrap_or_default())
                                .collect()
                        })
                        .collect();
                    plan_rows = Some((product, rows));
                }
            }
        }
    }
    if let Some((statement, ms, rows, error)) = history_entry {
        crate::editor_ui::record(shell, key.0, &statement, Origin::Typed, ms, rows, error);
    }
    if let Some((product, rows)) = plan_rows
        && let Some(plans) = dbsql::plan::read(&product, &rows)
    {
        shell.editor.set_plan(key, flatten(&plans));
        if let Some(ui) = shell.ui.upgrade() {
            ui.global::<QueryUi>().set_showing_plan(true);
        }
    }
    push(shell);
    // A statement in manual-commit mode opens (or a failure leaves open) a transaction: the
    // Commit / Rollback buttons and the "transaction open" mark follow the session.
    crate::editing::push(shell);
    if failed_statement {
        // One immediate ping: a statement that failed because the connection is gone says so now.
        let session = shell.state.borrow().session_id(key.0);
        if let Some(session) = session {
            crate::health::statement_failed(shell, session);
        }
    }
    if let Some((byte, snapshot)) = caret {
        place_caret(shell, key, byte, &snapshot);
    }
}

/// Whether a Redis or MongoDB statement writes (`Modify`) or only reads (`Safe`), for the
/// read-only guard: SQL's classifier does not read either language. Redis is a deny list (its
/// command set is open-ended and most of it reads); MongoDB is an allow list, because a command
/// document that is not a known read is better refused than run on a connection that promised
/// not to write; Elasticsearch and etcd are classified by method / command. Other schemes are not
/// classified here.
fn non_sql_danger(scheme: &str, statement: &str) -> dbsql::Danger {
    const REDIS_WRITES: &[&str] = &[
        "SET",
        "SETNX",
        "SETEX",
        "PSETEX",
        "MSET",
        "MSETNX",
        "SETRANGE",
        "SETBIT",
        "APPEND",
        "GETSET",
        "GETDEL",
        "GETEX",
        "INCR",
        "INCRBY",
        "INCRBYFLOAT",
        "DECR",
        "DECRBY",
        "DEL",
        "UNLINK",
        "EXPIRE",
        "PEXPIRE",
        "EXPIREAT",
        "PEXPIREAT",
        "PERSIST",
        "RENAME",
        "RENAMENX",
        "MOVE",
        "COPY",
        "RESTORE",
        "SORT",
        "HSET",
        "HSETNX",
        "HMSET",
        "HDEL",
        "HINCRBY",
        "HINCRBYFLOAT",
        "LPUSH",
        "RPUSH",
        "LPUSHX",
        "RPUSHX",
        "LPOP",
        "RPOP",
        "LSET",
        "LINSERT",
        "LREM",
        "LTRIM",
        "LMOVE",
        "RPOPLPUSH",
        "BLPOP",
        "BRPOP",
        "BLMOVE",
        "BRPOPLPUSH",
        "LMPOP",
        "BLMPOP",
        "SADD",
        "SREM",
        "SPOP",
        "SMOVE",
        "SINTERSTORE",
        "SUNIONSTORE",
        "SDIFFSTORE",
        "ZADD",
        "ZREM",
        "ZINCRBY",
        "ZPOPMIN",
        "ZPOPMAX",
        "BZPOPMIN",
        "BZPOPMAX",
        "ZMPOP",
        "BZMPOP",
        "ZREMRANGEBYRANK",
        "ZREMRANGEBYSCORE",
        "ZREMRANGEBYLEX",
        "ZUNIONSTORE",
        "ZINTERSTORE",
        "ZDIFFSTORE",
        "ZRANGESTORE",
        "PFADD",
        "PFMERGE",
        "GEOADD",
        "GEOSEARCHSTORE",
        "BITOP",
        "BITFIELD",
        "XADD",
        "XDEL",
        "XTRIM",
        "XGROUP",
        "XACK",
        "XCLAIM",
        "XAUTOCLAIM",
        "XREADGROUP",
        "XSETID",
        "JSON.SET",
        "JSON.DEL",
        "FLUSHDB",
        "FLUSHALL",
        "SWAPDB",
        "EVAL",
        "EVALSHA",
        "EVAL_RO",
        "FCALL",
        "FUNCTION",
        "SCRIPT",
        "PUBLISH",
        "SPUBLISH",
        "CONFIG",
        "SHUTDOWN",
        "DEBUG",
        "REPLICAOF",
        "SLAVEOF",
        "MIGRATE",
        "ACL",
        "BGSAVE",
        "BGREWRITEAOF",
        "SAVE",
        "MODULE",
        "CLIENT",
    ];
    const MONGO_READS: &[&str] = &[
        "find",
        "aggregate",
        "count",
        "distinct",
        "explain",
        "listCollections",
        "listIndexes",
        "listDatabases",
        "getMore",
        "ping",
        "buildInfo",
        "hello",
        "isMaster",
        "dbStats",
        "collStats",
        "serverStatus",
        "connectionStatus",
        "hostInfo",
        "listSearchIndexes",
    ];
    // Elasticsearch: a request is `METHOD /path` (+ body), or SQL. GET and HEAD read; POST reads
    // only on the endpoints that take a body to ask a question (an allow list, as for MongoDB);
    // every other method writes. etcd: `put` and `del` write.
    const ES_READ_ENDPOINTS: &[&str] = &[
        "_search",
        "_count",
        "_msearch",
        "_mget",
        "_mtermvectors",
        "_termvectors",
        "_validate",
        "_explain",
        "_field_caps",
        "_analyze",
        "_sql",
        "_eql",
        "_async_search",
        "_knn_search",
        "_terms_enum",
        "_render",
        "_rank_eval",
    ];
    let write = if scheme.starts_with("elasticsearch") {
        let head = statement.trim_start();
        let mut words = head.split_whitespace();
        let method = words.next().unwrap_or_default().to_ascii_uppercase();
        let path = words.next().unwrap_or_default();
        match method.as_str() {
            "GET" | "HEAD" => false,
            "POST" => {
                let path = path.split('?').next().unwrap_or_default();
                !path.split('/').any(|seg| ES_READ_ENDPOINTS.contains(&seg))
            }
            // SQL (`SELECT`, `SHOW`, `DESCRIBE`) and anything the driver will not parse.
            "SELECT" | "SHOW" | "DESCRIBE" | "DESC" | "" => false,
            _ => true,
        }
    } else if scheme.starts_with("etcd") {
        statement
            .split_whitespace()
            .next()
            .is_some_and(|c| matches!(c.to_ascii_lowercase().as_str(), "put" | "del"))
    } else if scheme == "redis" {
        statement
            .split_whitespace()
            .next()
            .is_some_and(|c| REDIS_WRITES.contains(&c.to_ascii_uppercase().as_str()))
    } else if scheme.starts_with("mongodb") {
        match serde_json::from_str::<serde_json::Value>(statement.trim()) {
            Ok(serde_json::Value::Object(command)) => match command.keys().next() {
                // `$out` / `$merge` make an aggregate write a collection.
                Some(verb) if verb == "aggregate" => {
                    statement.contains("\"$out\"") || statement.contains("\"$merge\"")
                }
                Some(verb) => !MONGO_READS.contains(&verb.as_str()),
                None => false,
            },
            // Not a command document: the driver will say so; nothing is written.
            _ => false,
        }
    } else {
        false
    };
    if write {
        dbsql::Danger::Modify
    } else {
        dbsql::Danger::Safe
    }
}

/// What a Redis command can destroy. SQL's classifier does not read Redis, so a production
/// connection would run `FLUSHDB` without a word; only the commands that empty or stop a server
/// are named here (everything else is left as it was: not asked about).
fn redis_danger(command: &str) -> dbsql::Danger {
    match command
        .split_whitespace()
        .next()
        .map(str::to_ascii_uppercase)
        .as_deref()
    {
        Some("FLUSHDB" | "FLUSHALL") => dbsql::Danger::Fatal,
        Some("SHUTDOWN" | "DEBUG" | "REPLICAOF" | "SLAVEOF") => dbsql::Danger::Dangerous,
        _ => dbsql::Danger::Safe,
    }
}

/// Puts the caret at the error, if the buffer is still the text that was sent and is on show.
fn place_caret(shell: &Rc<Shell>, key: Key, byte: usize, snapshot: &str) {
    let (shown, _, view) = active(shell);
    let Some(ui) = shell.ui.upgrade() else { return };
    let g = ui.global::<QueryUi>();
    if shown != key || view != ViewTab::Query || g.get_editor_text() != snapshot {
        return;
    }
    let serial = shell.query.select_serial.get() + 1;
    shell.query.select_serial.set(serial);
    g.set_select_anchor(byte as i32);
    g.set_select_focus(byte as i32);
    g.set_select_serial(serial);
}

// ---- projection -------------------------------------------------------------------------------

fn outcome_message(o: &Outcome) -> (String, bool) {
    match &o.ending {
        Ending::Failed(m) => (m.clone(), true),
        Ending::Stopped => ("stopped".into(), false),
        Ending::Running => ("running…".into(), false),
        Ending::Done {
            columns: true,
            rows,
            ..
        } => (
            format!(
                "{} — the rows of this result are not kept; a script keeps its latest {SCRIPT_RESULTS_KEPT} result sets",
                ending_text(&Ending::Done {
                    columns: true,
                    rows: *rows,
                    affected: None,
                    capped: false
                })
            ),
            false,
        ),
        done => (ending_text(done), false),
    }
}

/// Whether a statement of Query tab `tab` is in flight: the picker cannot move it then (the run
/// holds its connection's lane, and its results would land under another connection's name).
pub(crate) fn tab_running(shell: &Rc<Shell>, tab: TabId) -> bool {
    let key = {
        let state = shell.state.borrow();
        let Some(t) = state.tabs.get(tab) else {
            return false;
        };
        (t.id, t.query.active().id)
    };
    shell.query.get(key).is_some_and(|tr| tr.st.borrow().active)
}

/// Pushes the active tab's Query state into the window. Cheap enough to call after any change.
pub(crate) fn push(shell: &Rc<Shell>) {
    push_query(shell);
    crate::transfer_ui::push(shell);
}

/// The statement whose rows the Query grid holds, as typed: what an export or a transfer runs
/// again through a fresh cursor. `None` while a run is in flight, for an Explain, or when no
/// statement has left rows behind.
pub(crate) fn held_statement(shell: &Rc<Shell>) -> Option<String> {
    let (key, _, _) = active(shell);
    let tr = shell.query.get(key)?;
    let st = tr.st.borrow();
    if st.active || st.explain.is_some() || tr.model.schema().fields().is_empty() {
        return None;
    }
    let span = st.spans.get(st.held?)?;
    Some(slice_chars(&st.snapshot, span).to_owned()).filter(|s| !s.trim().is_empty())
}

fn push_query(shell: &Rc<Shell>) {
    let Some(ui) = shell.ui.upgrade() else { return };
    let ctl = &shell.query;

    // Snapshot the state, then release it.
    let (key, view, has_conn, text, live) = {
        let state = shell.state.borrow();
        let tab = state.tabs.active();
        let q = &tab.query;
        let mut live: HashSet<Key> = HashSet::new();
        for t in state.tabs.iter() {
            live.insert((t.id, t.query.active().id));
        }
        (
            (tab.id, q.active().id),
            tab.view,
            state.active_session().conn.is_some(),
            q.active().text.clone(),
            live,
        )
    };

    // A closed tab or buffer takes its run with it: stop what is in flight, forget the rest.
    let gone: Vec<Key> = ctl
        .runs
        .borrow()
        .keys()
        .filter(|k| !live.contains(k))
        .copied()
        .collect();
    for k in gone {
        if let Some(tr) = ctl.runs.borrow_mut().remove(&k) {
            tr.generation.bump();
            let task = tr.st.borrow_mut().task.take();
            if let Some(task) = task {
                task.stop();
            }
        }
    }

    let g = ui.global::<QueryUi>();
    if ctl.shown_buffer.get() != Some(key) {
        ctl.shown_buffer.set(Some(key));
        g.set_editor_text(text.as_str().into());
    }
    g.set_can_run(has_conn && !text.trim().is_empty());
    crate::query_target::push(shell);
    crate::editor_ui::push(shell);

    let tr = if has_conn && view == ViewTab::Query {
        Some(ctl.get_or_create(key))
    } else {
        ctl.get(key)
    };
    let Some(tr) = tr else {
        g.set_running(false);
        g.set_has_result(false);
        sync_vec(&ctl.outcomes, Vec::new());
        g.set_outcomes(ModelRc::from(ctl.outcomes.clone()));
        g.set_message("".into());
        g.set_footer("".into());
        g.set_footer_sql("".into());
        return;
    };

    // A Result tab or Summary row other than the one on show: put its kept rows in the grid. Not
    // while the run is streaming, which still appends to the model it is filling.
    {
        let mut st = tr.st.borrow_mut();
        if st.is_script
            && !st.active
            && let Some(i) = st.chosen
            && st.held != Some(i)
        {
            show_kept(&tr, &mut st, i);
        }
    }
    let st = tr.st.borrow();
    let selected = st.chosen.or(st.held).or(st.outcomes.len().checked_sub(1));
    g.set_running(st.active);
    g.set_outcomes(ModelRc::from(ctl.outcomes.clone()));
    sync_vec(
        &ctl.outcomes,
        st.outcomes
            .iter()
            .enumerate()
            .map(|(i, o)| {
                let (returned, affected, has_rows) = match &o.ending {
                    Ending::Done {
                        columns: true,
                        rows,
                        ..
                    } => (crate::content::group_digits(*rows), "–".to_owned(), true),
                    Ending::Done { affected, .. } => (
                        "–".to_owned(),
                        affected.map_or("–".to_owned(), |n| {
                            crate::content::group_digits(n as usize)
                        }),
                        false,
                    ),
                    _ => ("–".to_owned(), "–".to_owned(), false),
                };
                OutcomeRow {
                    index: i as i32,
                    text: o.text.as_str().into(),
                    result: ending_text(&o.ending).as_str().into(),
                    millis: o
                        .millis
                        .map(|m| format!("{m} ms"))
                        .unwrap_or_default()
                        .as_str()
                        .into(),
                    failed: matches!(o.ending, Ending::Failed(_)),
                    selected: selected == Some(i),
                    status: match o.ending {
                        Ending::Failed(_) => "error",
                        Ending::Running => "running",
                        Ending::Stopped => "stopped",
                        Ending::Done { .. } => "ok",
                    }
                    .into(),
                    returned: returned.as_str().into(),
                    affected: affected.as_str().into(),
                    has_rows,
                }
            })
            .collect(),
    );
    let showing_rows = st.held.is_some()
        && (!st.is_script || selected == st.held)
        && !tr.model.schema().fields().is_empty();
    g.set_has_result(showing_rows);
    let (message, is_error) = if showing_rows {
        (String::new(), false)
    } else if st.is_script {
        match selected.and_then(|i| st.outcomes.get(i)) {
            Some(o) => outcome_message(o),
            None => (String::new(), false),
        }
    } else if st.active {
        (
            if st.stopping {
                "stopping…"
            } else {
                "running…"
            }
            .into(),
            false,
        )
    } else if st.message.is_empty() && st.outcomes.is_empty() {
        (IDLE_HINT.into(), false)
    } else {
        (st.message.clone(), st.message_is_error)
    };
    g.set_message(message.as_str().into());
    g.set_message_is_error(is_error);
    // A kept result is one page of what the statement returned: say so when there was more.
    let returned = match st.held.and_then(|h| st.outcomes.get(h)).map(|o| &o.ending) {
        Some(Ending::Done {
            columns: true,
            rows,
            ..
        }) => *rows,
        _ => 0,
    };
    let footer = if st.is_script && showing_rows && returned > tr.model.rows() {
        format!(
            "first {} of {} rows · {}",
            crate::content::group_digits(tr.model.rows()),
            crate::content::group_digits(returned),
            st.footer
        )
    } else {
        st.footer.clone()
    };
    g.set_footer(footer.as_str().into());
    g.set_footer_is_error(st.footer_is_error);
    // The Content footer's `rows · ms · SQL`: the statement that left these rows.
    let footer_sql = match st.held.and_then(|h| st.spans.get(h)) {
        Some(span) if showing_rows && !st.is_script && !st.footer_is_error => {
            crate::content::footer_sql(slice_chars(&st.snapshot, span))
        }
        _ => String::new(),
    };
    g.set_footer_sql(footer_sql.as_str().into());
    let running = st.active;
    drop(st);

    if view == ViewTab::Query {
        if ctl.installed.get() != Some(key) {
            ctl.installed.set(Some(key));
            let c = ui.global::<ContentState>();
            c.set_rows(ModelRc::from(tr.model.clone()));
            c.set_columns(ModelRc::from(tr.column_rows.clone()));
            c.set_widths(tr.model.widths());
            c.set_offsets(tr.model.offsets());
            c.set_sort_enabled(false);
            c.set_row_base(0);
            c.set_sel_row(-1);
            c.set_sel_col(-1);
        }
        ui.set_status_busy(running);
    }
}

/// A header drag in the Query grid. Returns whether the Query view was the one showing.
pub(crate) fn column_resized(shell: &Rc<Shell>, column: i32, width: f32) -> bool {
    let (key, _, view) = active(shell);
    if view != ViewTab::Query {
        return false;
    }
    if let (Some(tr), Ok(i)) = (shell.query.get(key), usize::try_from(column)) {
        tr.model.set_width(i, width);
    }
    true
}

// ---- wiring -----------------------------------------------------------------------------------

pub fn wire(ui: &AppWindow, shell: &Rc<Shell>) {
    let g = ui.global::<QueryUi>();
    g.set_outcomes(ModelRc::from(shell.query.outcomes.clone()));

    g.on_run({
        let shell = shell.clone();
        move || start(&shell, false)
    });
    g.on_run_script({
        let shell = shell.clone();
        move || start(&shell, true)
    });
    g.on_stop({
        let shell = shell.clone();
        move || stop(&shell)
    });
    ui.on_run_query({
        let shell = shell.clone();
        move || start(&shell, false)
    });
    ui.on_run_script({
        let shell = shell.clone();
        move || start(&shell, true)
    });
    ui.on_stop_query({
        let shell = shell.clone();
        move || stop(&shell)
    });

    g.on_line_numbers(|text| line_numbers(&text).into());
    g.on_text_edited({
        let shell = shell.clone();
        move |text| {
            let blank = text.trim().is_empty();
            let has_conn = {
                let mut state = shell.state.borrow_mut();
                state.tabs.active_mut().query.active_mut().text = text.to_string();
                state.active_session().conn.is_some()
            };
            if let Some(ui) = shell.ui.upgrade() {
                ui.global::<QueryUi>().set_can_run(has_conn && !blank);
            }
        }
    });
    g.on_outcome_selected({
        let shell = shell.clone();
        move |index| {
            let (key, _, _) = active(&shell);
            if let Some(tr) = shell.query.get(key) {
                tr.st.borrow_mut().chosen = usize::try_from(index).ok();
                push(&shell);
            }
        }
    });
}

/// One number per line of `text` (a trailing newline starts another, empty, line), joined by
/// newlines: the editor's gutter, which sits beside an input that does not wrap.
pub(crate) fn line_numbers(text: &str) -> String {
    let n = text.split('\n').count();
    (1..=n)
        .map(|i| i.to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_row_ceiling_cuts_the_last_batch() {
        assert_eq!(super::rows_to_keep(0, 8192), 8192);
        assert_eq!(super::rows_to_keep(super::MAX_ROWS - 100, 8192), 100);
        assert_eq!(super::rows_to_keep(super::MAX_ROWS, 8192), 0);
        assert_eq!(super::rows_to_keep(super::MAX_ROWS + 5, 1), 0);
    }

    #[test]
    fn the_gutter_has_one_number_per_line_and_one_more_after_a_trailing_newline() {
        assert_eq!(line_numbers(""), "1");
        assert_eq!(line_numbers("a\nb\nc"), "1\n2\n3");
        assert_eq!(line_numbers("a\n"), "1\n2");
        // CJK text is still one line each.
        assert_eq!(line_numbers("你好，世界\n東京"), "1\n2");
    }

    use super::*;
    use dbengine::ConnectRequest;

    #[test]
    fn a_read_only_connection_recognises_elasticsearch_and_etcd_writes() {
        use dbsql::Danger::{Modify, Safe};
        let es = |s: &str| non_sql_danger("elasticsearch", s);
        for write in [
            "DELETE /orders",
            "PUT /orders\n{}",
            "POST /orders/_doc\n{\"a\":1}",
            "post /orders/_delete_by_query\n{}",
            "POST /_bulk\n{}",
            "DELETE /_search/scroll",
        ] {
            assert_eq!(es(write), Modify, "{write}");
        }
        for read in [
            "GET /_cat/indices",
            "HEAD /orders",
            "POST /orders/_search?size=2\n{}",
            "POST /orders/_count",
            "SELECT * FROM orders",
            "show tables",
        ] {
            assert_eq!(es(read), Safe, "{read}");
        }
        let etcd = |s: &str| non_sql_danger("etcds", s);
        assert_eq!(etcd("put k v"), Modify);
        assert_eq!(etcd("DEL --prefix k"), Modify);
        assert_eq!(etcd("get --prefix k"), Safe);
    }

    use std::sync::Mutex;

    async fn sqlite() -> (tempfile::TempDir, Arc<Connection>) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("q.db");
        std::fs::File::create(&path).unwrap();
        let conn = Connection::open(ConnectRequest {
            url: format!("sqlite://{}", path.display()),
            bastion: None,
            timeout: None,
        })
        .await
        .unwrap();
        (dir, Arc::new(conn))
    }

    /// Runs `jobs` and returns what the UI would have been told, as short words.
    async fn run(conn: &Arc<Connection>, jobs: &[&str]) -> Vec<String> {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        execute(
            conn.clone(),
            jobs.iter().map(|s| s.to_string()).collect(),
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
            move |e| {
                log.lock().unwrap().push(match e {
                    Event::Begin(i) => format!("begin {i}"),
                    Event::Schema(s) => format!("schema {}", s.fields().len()),
                    Event::Batch(b) => format!("batch {}", b.num_rows()),
                    Event::Finished {
                        index,
                        ending,
                        position,
                        ..
                    } => format!("end {index}: {} pos={position:?}", ending_text(&ending)),
                    Event::End => "done".into(),
                })
            },
        )
        .await;
        seen.lock().unwrap().clone()
    }

    fn batch(rows: usize) -> RecordBatch {
        use arrow::array::Int64Array;
        use arrow::datatypes::{DataType, Field, Schema};
        let schema = Arc::new(Schema::new(vec![Field::new("a", DataType::Int64, false)]));
        RecordBatch::try_new(
            schema,
            vec![Arc::new(Int64Array::from_iter_values(0..rows as i64))],
        )
        .unwrap()
    }

    /// A SELECT of a million rows in a script must not pin a million rows per statement: a set
    /// is one page, and the page is the first rows, whatever the batches' sizes were.
    #[test]
    fn a_kept_result_is_one_page_of_its_first_rows() {
        let mut keeper = Keeper::default();
        let b = batch(700);
        keeper.begin(0, b.schema());
        keeper.add(0, &b);
        keeper.add(0, &b);
        keeper.add(0, &b);
        let k = &keeper.sets[&0];
        assert_eq!(k.rows, SCRIPT_RESULT_ROWS);
        assert_eq!(k.batches.iter().map(|b| b.num_rows()).sum::<usize>(), 1000);
    }

    /// The memory bound of a run: the oldest sets go first, the newest are always there.
    #[test]
    fn only_the_latest_results_of_a_run_are_kept() {
        let mut keeper = Keeper::default();
        let b = batch(1);
        for i in 0..SCRIPT_RESULTS_KEPT + 5 {
            keeper.begin(i, b.schema());
            keeper.add(i, &b);
        }
        assert_eq!(keeper.sets.len(), SCRIPT_RESULTS_KEPT);
        assert!(!keeper.sets.contains_key(&4), "an old one was dropped");
        assert!(keeper.sets.contains_key(&5));
        assert!(keeper.sets.contains_key(&(SCRIPT_RESULTS_KEPT + 4)));
    }

    #[tokio::test]
    async fn a_script_runs_in_order_and_lists_each_outcome() {
        let (_dir, conn) = sqlite().await;
        let log = run(
            &conn,
            &[
                "CREATE TABLE t(a)",
                "INSERT INTO t VALUES (1),(2)",
                "SELECT * FROM t",
            ],
        )
        .await;
        assert_eq!(
            log,
            [
                "begin 0",
                "end 0: 0 rows affected pos=None",
                "begin 1",
                "end 1: 2 rows affected pos=None",
                "begin 2",
                "schema 1",
                "batch 2",
                "end 2: 2 rows pos=None",
                "done",
            ]
        );
    }

    #[tokio::test]
    async fn a_script_stops_at_the_first_error_and_reports_where() {
        let (_dir, conn) = sqlite().await;
        let log = run(&conn, &["SELECT 1", "SELEC 2", "SELECT 3"]).await;
        assert_eq!(log.first().map(String::as_str), Some("begin 0"));
        assert!(
            log.iter().any(|l| l.starts_with("end 1: ")),
            "the failing statement is reported: {log:?}"
        );
        assert!(
            !log.iter().any(|l| l.starts_with("begin 2")),
            "nothing runs after the failure: {log:?}"
        );
        assert_eq!(log.last().map(String::as_str), Some("done"));
        eprintln!("{log:#?}");
    }

    /// Two Query tabs on one session queue on one lane. A run that is still waiting is not the
    /// one the connection is working for, so its Stop must not call `driver().cancel()`, which
    /// would interrupt the other tab's statement: `holding` is what Stop looks at.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_queued_run_does_not_hold_the_lane_until_it_gets_it() {
        let (_dir, conn) = sqlite().await;
        let first = conn.lane().await;
        let holding = Arc::new(AtomicBool::new(false));
        let run = tokio::spawn(execute(
            conn.clone(),
            vec!["SELECT 1".into()],
            Arc::new(AtomicBool::new(false)),
            holding.clone(),
            |_| {},
        ));
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(
            !holding.load(Ordering::SeqCst),
            "queued behind another run: not holding"
        );
        drop(first);
        run.await.unwrap();
        assert!(
            !holding.load(Ordering::SeqCst),
            "let go again before the lane is released"
        );
    }

    #[tokio::test]
    async fn a_stop_before_the_run_starts_runs_nothing() {
        let (_dir, conn) = sqlite().await;
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        execute(
            conn,
            vec!["SELECT 1".into()],
            Arc::new(AtomicBool::new(true)),
            Arc::new(AtomicBool::new(false)),
            move |e| {
                log.lock()
                    .unwrap()
                    .push(matches!(e, Event::End).then_some("done"))
            },
        )
        .await;
        assert_eq!(*seen.lock().unwrap(), vec![Some("done")]);
    }

    /// Explain on SQLite: the prefix the product asks for, run through `execute` like any
    /// statement, then read as a plan.
    #[tokio::test]
    async fn explain_on_sqlite_reads_as_a_plan() {
        let (_dir, conn) = sqlite().await;
        run(&conn, &["CREATE TABLE t(a INTEGER PRIMARY KEY, b)"]).await;
        let info = conn.driver().server_info().await.expect("server info");
        assert_eq!(info.product, "SQLite");
        let prefix = dbsql::plan::prefix(&info.product).expect("SQLite has a plan form");
        assert_eq!(prefix, "EXPLAIN QUERY PLAN");
        let mut stream = query::run(&conn, &format!("{prefix} SELECT * FROM t WHERE a = 1"), 100)
            .await
            .expect("starts");
        let mut rows: Vec<Vec<String>> = Vec::new();
        while let Some(batch) = stream.next_batch().await.expect("a batch") {
            for r in 0..batch.num_rows() {
                rows.push(
                    (0..batch.num_columns())
                        .map(|c| format::cell_text(batch.column(c).as_ref(), r).unwrap_or_default())
                        .collect(),
                );
            }
        }
        let plans = dbsql::plan::read(&info.product, &rows).expect("a plan");
        let flat = crate::state::plan::flatten(&plans);
        println!("plan: {flat:?}");
        assert!(!flat.is_empty());
        assert!(flat[0].label.contains("SEARCH t"), "{:?}", flat[0]);
    }
}
