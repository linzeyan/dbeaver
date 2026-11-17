//! The Content tab: shows one relation's rows in the result grid.
//!
//! Selecting a relation (navigator) while Content is the active view opens a server-side
//! cursor over the driver's own browse statement and fetches it a page at a time as the
//! grid scrolls. The rules that need no window — the sort cycle, the ORDER BY text, which
//! answers are stale, when to ask for the next page, the status line, the filter rows turned
//! into rules — are plain functions at the top and are unit tested. The controller below
//! them starts the work on the tokio runtime and applies its answers on the UI thread.
//!
//! How the pieces are held, because the brief's wording invites a different reading:
//! * One `TabContent` per tab: a tab keeps its rows when another tab is shown.
//! * The cursor sits in a `tokio::sync::Mutex<Option<Box<dyn Cursor>>>` owned by that
//!   `TabContent`. Opening, closing and every fetch take `conn.lane()` **for their own
//!   duration only**. Holding the lane between fetches would keep the connection away from
//!   every other statement for as long as a table stays open.
//! * Stop calls the `CursorCancel` taken out when the cursor opened. It does not take the lane.
//! * A `Generation` is bumped by anything that makes older answers wrong (new selection, sort,
//!   filter, Stop-while-opening, tab closed). A task checks it after it gets the lane and
//!   before it touches the cursor, and the UI side checks it again before applying.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use arrow::array::RecordBatch;
use arrow::datatypes::SchemaRef;
use dbconn::{Cursor, CursorCancel, DbResult};
use dbedit::{FilterColumn, FilterOp, FilterRule, RowFilter};
use dbengine::Connection;
use dbengine::ops::browse::{self, BrowseRequest};
use dbsql::Dialect;
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::app::{AppWindow, ContentState, FilterRowData, GridColumn, Shell};
use crate::bridge::{self, RunningTask};
use crate::connect_ui::with_shell;
use crate::grid::format;
use crate::grid::model::GridModel;
use crate::state::history_nav::{NamedRule, NavHistory, ViewState};
use crate::state::navigator::SelectedObject;
use crate::state::{TabId, ViewTab};

/// Rows a fetch asks the cursor for. The Swift app's `batchRows` (AppModel.swift:843).
pub const BATCH_ROWS: usize = 8192;
/// The most rows kept. A result is cut here and the status bar says so.
pub const MAX_ROWS: usize = 1_000_000;
/// A page is requested when the end is within this many screens of the viewport.
pub const PREFETCH_SCREENS: f32 = 2.0;
/// Shown in place of the sort arrow when the connection has no SQL dialect to write ORDER BY in.
pub const SORT_DISABLED_TIP: &str = "This connection sorts in its own query language";

// ---- sort -------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortDir {
    Asc,
    Desc,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sort {
    pub column: String,
    pub dir: SortDir,
}

/// What a header click does: none → ascending → descending → none. A click on a different
/// column starts that column at ascending.
pub fn next_sort(current: Option<&Sort>, clicked: &str) -> Option<Sort> {
    match current {
        Some(s) if s.column == clicked => match s.dir {
            SortDir::Asc => Some(Sort {
                column: clicked.to_owned(),
                dir: SortDir::Desc,
            }),
            SortDir::Desc => None,
        },
        _ => Some(Sort {
            column: clicked.to_owned(),
            dir: SortDir::Asc,
        }),
    }
}

/// The text for `Browse.order`: the quoted column and the direction, without `ORDER BY`.
pub fn order_by(dialect: &Dialect, sort: &Sort) -> String {
    format!(
        "{} {}",
        dialect.quote(&sort.column),
        match sort.dir {
            SortDir::Asc => "ASC",
            SortDir::Desc => "DESC",
        }
    )
}

/// The ORDER BY field as the query takes it: trimmed, and without a leading `ORDER BY` the user
/// may have typed out of habit.
pub fn clean_order(text: &str) -> String {
    let t = text.trim();
    let lower = t.to_ascii_lowercase();
    if let Some(r) = lower.strip_prefix("order")
        && r.starts_with(char::is_whitespace)
        && let Some(r) = r.trim_start().strip_prefix("by")
        && r.starts_with(char::is_whitespace)
    {
        // `to_ascii_lowercase` keeps byte lengths, so the tail of `t` is the same text.
        return t[t.len() - r.len()..].trim().to_owned();
    }
    t.to_owned()
}

/// 0 none, 1 ascending, 2 descending: what the header draws for column `name`.
pub fn sort_code(sort: Option<&Sort>, name: &str) -> i32 {
    match sort {
        Some(s) if s.column == name => match s.dir {
            SortDir::Asc => 1,
            SortDir::Desc => 2,
        },
        _ => 0,
    }
}

// ---- generations and paging -------------------------------------------------------------------

/// Counts how many times the result has been replaced. A task carries the number it started
/// under; if the counter has moved, its answer belongs to a result nobody is looking at.
#[derive(Clone, Default)]
pub struct Generation(Arc<AtomicU64>);

impl Generation {
    pub fn current(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
    /// Starts a new generation and returns its number.
    pub fn bump(&self) -> u64 {
        self.0.fetch_add(1, Ordering::SeqCst) + 1
    }
    pub fn is_current(&self, number: u64) -> bool {
        self.current() == number
    }
}

/// How many of `incoming` rows fit under [`MAX_ROWS`] when `have` are already kept.
pub fn rows_to_keep(have: usize, incoming: usize) -> usize {
    incoming.min(MAX_ROWS.saturating_sub(have))
}

/// Whether the viewport is within [`PREFETCH_SCREENS`] screens of the last row.
/// `content_y` is the ListView's (negative or zero when scrolled down).
pub fn near_end(content_y: f32, visible: f32, content: f32) -> bool {
    visible > 0.0 && content + content_y - visible < PREFETCH_SCREENS * visible
}

/// What the pager knows when it decides whether to fetch.
#[derive(Debug, Clone, Copy, Default)]
pub struct PageState {
    pub exhausted: bool,
    pub capped: bool,
    pub stopped: bool,
    pub failed: bool,
    /// An open or a fetch is running: never two at once.
    pub busy: bool,
    pub near_end: bool,
}

pub fn wants_next_page(s: PageState) -> bool {
    s.near_end && !s.busy && !s.exhausted && !s.capped && !s.stopped && !s.failed
}

// ---- status line ------------------------------------------------------------------------------

/// `12345` → `12,345`.
pub fn group_digits(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

#[derive(Debug, Clone, Default)]
pub struct StatusInfo {
    pub rows: usize,
    pub exhausted: bool,
    pub capped: bool,
    pub millis: Option<u128>,
    pub loading_more: bool,
    pub stopped: bool,
}

/// The grid footer's first part: `12,345 rows · 87 ms` and the trailing notes.
pub fn counts_line(s: &StatusInfo) -> String {
    // `+` while the cursor has more: the number is what has been fetched, not a total.
    let plus = if s.exhausted || s.capped { "" } else { "+" };
    let mut out = if plus.is_empty() {
        crate::state::query::plural(s.rows as u64, "row", "rows")
    } else {
        format!("{}{plus} rows", group_digits(s.rows))
    };
    if s.capped {
        out.push_str(&format!(
            " · first {}",
            crate::state::query::plural(MAX_ROWS as u64, "row", "rows")
        ));
    }
    if let Some(ms) = s.millis {
        out.push_str(&format!(" · {ms} ms"));
    }
    if s.loading_more {
        out.push_str(" · loading more…");
    }
    if s.stopped {
        out.push_str(" · stopped");
    }
    out
}

/// The statement that produced the page, on one line and cut in the middle (its head says what it
/// reads, its tail says how it is ordered and limited).
pub fn footer_sql(statement: &str) -> String {
    let one_line = statement.split_whitespace().collect::<Vec<_>>().join(" ");
    crate::state::navigator::middle_truncate(&one_line, 110)
}

// ---- filter rows ------------------------------------------------------------------------------

/// What the filter bar's operator list shows.
pub fn op_label(op: FilterOp) -> &'static str {
    match op {
        FilterOp::Equals => "=",
        FilterOp::NotEquals => "≠",
        FilterOp::IsNull => "is NULL",
        FilterOp::IsNotNull => "is not NULL",
        FilterOp::LessThan => "<",
        FilterOp::LessOrEqual => "≤",
        FilterOp::GreaterThan => ">",
        FilterOp::GreaterOrEqual => "≥",
        FilterOp::Between => "between",
        FilterOp::Contains => "contains",
        FilterOp::StartsWith => "starts with",
        FilterOp::EndsWith => "ends with",
    }
}

pub fn op_needs_value(op: FilterOp) -> bool {
    !matches!(op, FilterOp::IsNull | FilterOp::IsNotNull)
}

pub fn op_needs_second(op: FilterOp) -> bool {
    op == FilterOp::Between
}

/// One row of the filter bar as the user has it: indexes into the column list and into that
/// column's operator list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FilterRowState {
    pub column: usize,
    pub op: usize,
    pub value: String,
    pub second: String,
}

/// The rules `dbedit::filter_clause` takes. A row whose indexes point at nothing (the column
/// list changed under it) is an error and not a skipped row: skipping it would return rows the
/// filter on screen does not describe.
pub fn rules_of(
    rows: &[FilterRowState],
    columns: &[FilterColumn],
) -> Result<Vec<FilterRule>, String> {
    rows.iter()
        .enumerate()
        .map(|(i, row)| {
            let column = columns
                .get(row.column)
                .ok_or_else(|| format!("filter row {} names a column that is not there", i + 1))?;
            let op = *column.operators.get(row.op).ok_or_else(|| {
                format!(
                    "filter row {} has an operator {} cannot take",
                    i + 1,
                    column.name
                )
            })?;
            Ok(FilterRule {
                column: column.name.clone(),
                op,
                value: op_needs_value(op).then(|| row.value.clone()),
                second: op_needs_second(op).then(|| row.second.clone()),
            })
        })
        .collect()
}

/// Filter rules spelt by column name, turned into the bar's index form. A name or operator the
/// column list does not have is an error and not a skipped rule, for the reason `rules_of` gives.
pub fn rows_from_named(
    rules: &[NamedRule],
    columns: &[FilterColumn],
) -> Result<Vec<FilterRowState>, String> {
    rules
        .iter()
        .map(|r| {
            let (column, c) = columns
                .iter()
                .enumerate()
                .find(|(_, c)| c.name == r.column)
                .ok_or_else(|| format!("{} is not a column of this relation", r.column))?;
            let op = c
                .operators
                .iter()
                .position(|o| *o == r.op)
                .ok_or_else(|| format!("{} cannot be filtered that way", c.name))?;
            Ok(FilterRowState {
                column,
                op,
                value: r.value.clone(),
                second: r.second.clone(),
            })
        })
        .collect()
}

/// The bar's rows spelt by column name, for a history entry. A row that points at nothing is
/// left out: it could not have been applied either.
pub fn named_of_rows(rows: &[FilterRowState], columns: &[FilterColumn]) -> Vec<NamedRule> {
    rows.iter()
        .filter_map(|r| {
            let c = columns.get(r.column)?;
            Some(NamedRule {
                column: c.name.clone(),
                op: *c.operators.get(r.op)?,
                value: r.value.clone(),
                second: r.second.clone(),
            })
        })
        .collect()
}

/// Named rules as the rules a browse takes, with values only where the operator takes them.
fn rules_of_named(rules: &[NamedRule]) -> Vec<FilterRule> {
    rules
        .iter()
        .map(|r| FilterRule {
            column: r.column.clone(),
            op: r.op,
            value: op_needs_value(r.op).then(|| r.value.clone()),
            second: op_needs_second(r.op).then(|| r.second.clone()),
        })
        .collect()
}

// ---- controller -------------------------------------------------------------------------------

type Slot = Arc<tokio::sync::Mutex<Option<Box<dyn Cursor>>>>;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Target {
    schema: String,
    relation: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    Opening,
    Fetching,
}

/// How the rows are narrowed. Rows and the Custom field are mutually exclusive: while any row
/// exists the Custom field shows what they composed and cannot be edited.
#[derive(Default)]
struct FilterState {
    rows: Vec<FilterRowState>,
    /// Rules restored from history or set by a foreign-key jump, spelt by name because the
    /// column list may not be fetched yet. Turned into `rows` when the browse opens.
    named: Vec<NamedRule>,
    custom: String,
    /// The WHERE the rows composed on the last Apply, shown read-only in the Custom field.
    composed: String,
}

struct State {
    conn: Option<Arc<Connection>>,
    target: Option<Target>,
    sort: Option<Sort>,
    /// The ORDER BY field's text (without the keywords): the one truth for the order. A header
    /// click writes its column into it; typing in it forgets the header arrow, which would no
    /// longer say what the text does.
    order: String,
    filter: FilterState,
    columns: Option<Vec<FilterColumn>>,
    phase: Phase,
    canceller: Option<Arc<dyn CursorCancel>>,
    running: Option<RunningTask>,
    exhausted: bool,
    capped: bool,
    stopped: bool,
    error: Option<String>,
    started: Option<Instant>,
    millis: Option<u128>,
    where_text: String,
    /// The statement this result was opened with.
    statement: String,
    /// The cell Back selects again, once its row has been fetched.
    restore_sel: Option<(usize, usize)>,
}

impl State {
    fn blank() -> Self {
        State {
            conn: None,
            target: None,
            sort: None,
            order: String::new(),
            filter: FilterState::default(),
            columns: None,
            phase: Phase::Idle,
            canceller: None,
            running: None,
            exhausted: false,
            capped: false,
            stopped: false,
            error: None,
            started: None,
            millis: None,
            where_text: String::new(),
            statement: String::new(),
            restore_sel: None,
        }
    }
}

pub struct TabContent {
    model: Rc<GridModel>,
    column_rows: Rc<VecModel<GridColumn>>,
    filter_rows: Rc<VecModel<FilterRowData>>,
    generation: Generation,
    slot: Slot,
    st: RefCell<State>,
    /// Staged row edits and what they need (Phase 12; `editing.rs`).
    pub(crate) edit: RefCell<crate::editing::EditState>,
    /// Back / Forward: the relations this tab has shown (Phase 16).
    pub(crate) nav: RefCell<NavHistory<ViewState>>,
    /// A history entry waiting for its relation to load: what to restore, and that the history
    /// has already moved (so the selection is not recorded as a new visit).
    pending_nav: RefCell<Option<PendingNav>>,
    /// The foreign keys of the relation shown, once asked for.
    fk: RefCell<Option<crate::fknav::Loaded>>,
    fk_requested: Cell<bool>,
}

#[derive(Debug, Clone)]
struct PendingNav {
    schema: String,
    name: String,
    state: ViewState,
}

impl TabContent {
    fn new() -> Self {
        TabContent {
            model: Rc::new(GridModel::new()),
            column_rows: Rc::new(VecModel::default()),
            filter_rows: Rc::new(VecModel::default()),
            generation: Generation::default(),
            slot: Arc::new(tokio::sync::Mutex::new(None)),
            st: RefCell::new(State::blank()),
            edit: RefCell::new(crate::editing::EditState::default()),
            nav: RefCell::new(NavHistory::default()),
            pending_nav: RefCell::new(None),
            fk: RefCell::new(None),
            fk_requested: Cell::new(false),
        }
    }

    /// What the foreign-key loader needs, once per relation: the connection and the relation,
    /// where there is a dialect. Marks the ask as made.
    pub(crate) fn fk_wanted(&self) -> Option<(Arc<Connection>, String, String)> {
        if self.fk_requested.get() {
            return None;
        }
        let st = self.st.borrow();
        let conn = st.conn.clone()?;
        conn.dialect()?;
        let t = st.target.as_ref()?;
        self.fk_requested.set(true);
        Some((conn, t.schema.clone(), t.relation.clone()))
    }

    pub(crate) fn set_fk(&self, loaded: crate::fknav::Loaded) {
        *self.fk.borrow_mut() = Some(loaded);
    }

    pub(crate) fn fk_key(&self) -> Option<u64> {
        self.fk.borrow().as_ref().map(|l| l.revision)
    }

    /// The schema of the relation shown, its foreign keys and the grid's column names.
    pub(crate) fn fk_view(&self) -> Option<(String, crate::fknav::FkData, Vec<String>)> {
        let schema = self.st.borrow().target.as_ref()?.schema.clone();
        let data = self.fk.borrow().as_ref()?.data.clone();
        let names = self
            .model
            .schema()
            .fields()
            .iter()
            .map(|f| f.name().clone())
            .collect();
        Some((schema, data, names))
    }

    pub(crate) fn dialect(&self) -> Option<&'static Dialect> {
        self.st.borrow().conn.as_ref().and_then(|c| c.dialect())
    }

    pub(crate) fn model(&self) -> &Rc<GridModel> {
        &self.model
    }

    /// The relation shown, once a load has been started for it.
    pub(crate) fn target(&self) -> Option<(String, String)> {
        self.st
            .borrow()
            .target
            .as_ref()
            .map(|t| (t.schema.clone(), t.relation.clone()))
    }

    /// The rows now held. The bench reads this to know the paging worked.
    pub fn rows(&self) -> usize {
        self.model.rows()
    }

    pub fn exhausted(&self) -> bool {
        self.st.borrow().exhausted
    }

    pub fn statement(&self) -> String {
        self.st.borrow().statement.clone()
    }

    pub fn error(&self) -> Option<String> {
        self.st.borrow().error.clone()
    }
}

#[derive(Default)]
pub struct Controller {
    tabs: RefCell<HashMap<TabId, Rc<TabContent>>>,
    /// Which tab's rows and filter rows the window's models currently hold.
    shown: Cell<Option<TabId>>,
}

impl Controller {
    pub fn get(&self, id: TabId) -> Option<Rc<TabContent>> {
        self.tabs.borrow().get(&id).cloned()
    }

    fn get_or_create(&self, id: TabId) -> Rc<TabContent> {
        self.tabs
            .borrow_mut()
            .entry(id)
            .or_insert_with(|| Rc::new(TabContent::new()))
            .clone()
    }
}

fn spawn_cancel(cancel: Arc<dyn CursorCancel>) {
    dbengine::runtime().spawn(async move {
        // A cancel that finds nothing running still succeeds; one that fails has nobody to tell.
        let _ = cancel.cancel().await;
    });
}

/// Closes whatever cursor the slot holds, under the lane so no fetch is mid-way through it.
fn spawn_close(conn: Arc<Connection>, slot: Slot) {
    dbengine::runtime().spawn(async move {
        let _lane = conn.lane().await;
        if let Some(mut old) = slot.lock().await.take() {
            let _ = old.close().await;
        }
    });
}

/// The cursor slot of this tab's Content browse when it is showing `schema`.`name` (`None`
/// when it is browsing something else, or nothing).
pub(crate) fn slot_showing(
    shell: &Rc<Shell>,
    tab: TabId,
    schema: &str,
    name: &str,
) -> Option<Slot> {
    let tc = shell.content.get(tab)?;
    let shows = tc.target().is_some_and(|(s, r)| s == schema && r == name);
    shows.then(|| tc.slot.clone())
}

/// Closes the cursor in `slot`, waiting for any fetch that is mid-way. A schema change to the
/// relation being browsed must not queue behind its read transaction (PostgreSQL: a cursor that
/// is not at its end holds an ACCESS SHARE lock; DROP/ALTER wait for it forever).
pub(crate) async fn release_cursor(conn: &Arc<Connection>, slot: &Slot) {
    let _lane = conn.lane().await;
    if let Some(mut old) = slot.lock().await.take() {
        let _ = old.close().await;
    }
}

/// Ends whatever is in flight and makes its answer stale.
fn invalidate_inflight(tc: &TabContent) {
    let task = {
        let mut st = tc.st.borrow_mut();
        st.phase = Phase::Idle;
        st.running.take()
    };
    if let Some(task) = task {
        task.stop();
    }
    tc.generation.bump();
}

/// Forgets the result and closes its cursor. The tab's sort and filter go with it.
fn clear(tc: &TabContent) {
    invalidate_inflight(tc);
    let conn = {
        let mut st = tc.st.borrow_mut();
        let conn = st.conn.take();
        *st = State::blank();
        conn
    };
    if let Some(conn) = conn {
        spawn_close(conn, tc.slot.clone());
    }
    tc.model.reset(Arc::new(arrow::datatypes::Schema::empty()));
    *tc.edit.borrow_mut() = crate::editing::EditState::default();
    tc.column_rows.set_vec(Vec::new());
    tc.filter_rows.set_vec(Vec::new());
    *tc.fk.borrow_mut() = None;
    tc.fk_requested.set(false);
}

/// Called from `Shell::render`: makes the active tab's Content state agree with its selection.
pub(crate) fn sync(shell: &Rc<Shell>) {
    let (live, active, conn, view, desired, keep, kind) = {
        let state = shell.state.borrow();
        let tab = state.tabs.active();
        let desired = match &tab.selected {
            Some(SelectedObject::Relation { schema, name, .. }) => Some(Target {
                schema: schema.clone(),
                relation: name.clone(),
            }),
            _ => None,
        };
        // Selecting a routine or a sequence is not leaving the relation: its rows and its
        // state stay where they are, and the history does not move.
        let keep = matches!(
            tab.selected,
            Some(SelectedObject::Routine { .. } | SelectedObject::Sequence { .. })
        );
        let kind = match &tab.selected {
            Some(SelectedObject::Relation { kind, .. }) => Some(*kind),
            _ => None,
        };
        (
            state.tabs.iter().map(|t| t.id).collect::<Vec<_>>(),
            tab.id,
            state.active_session().conn.clone(),
            tab.view,
            desired,
            keep,
            kind,
        )
    };
    // A closed tab's cursor is closed with it.
    let gone: Vec<TabId> = shell
        .content
        .tabs
        .borrow()
        .keys()
        .filter(|id| !live.contains(id))
        .copied()
        .collect();
    for id in gone {
        if let Some(tc) = shell.content.tabs.borrow_mut().remove(&id) {
            clear(&tc);
        }
    }

    let existing = shell.content.get(active);
    let Some(conn) = conn else {
        if let Some(tc) = existing {
            clear(&tc);
            tc.nav.borrow_mut().clear();
            *tc.pending_nav.borrow_mut() = None;
        }
        return;
    };
    let Some(tc) = existing.or_else(|| {
        desired
            .as_ref()
            .map(|_| shell.content.get_or_create(active))
    }) else {
        return;
    };
    let (stale, same_conn) = {
        let st = tc.st.borrow();
        let same_conn = st.conn.as_ref().is_some_and(|c| Arc::ptr_eq(c, &conn));
        (
            st.target.is_some() && ((!keep && st.target != desired) || !same_conn),
            same_conn,
        )
    };
    let arrived = desired.as_ref().is_some_and(|t| {
        tc.pending_nav
            .borrow()
            .as_ref()
            .is_some_and(|p| p.schema == t.schema && p.name == t.relation)
    });
    if stale {
        if same_conn {
            // Leaving a relation by selecting another: what Back will bring back is what it
            // looked like now. Back, Forward and keys saved it before they moved the cursor.
            if !arrived {
                save_current(shell, &tc);
            }
        } else {
            tc.nav.borrow_mut().clear();
            *tc.pending_nav.borrow_mut() = None;
        }
        clear(&tc);
    }
    // A relation selected from the tree is a visit. One reached by Back, Forward or a key is
    // already in the history.
    if let Some(t) = &desired
        && !arrived
    {
        *tc.pending_nav.borrow_mut() = None;
        tc.nav.borrow_mut().visit(
            &t.schema,
            &t.relation,
            ViewState {
                kind,
                ..ViewState::default()
            },
        );
    }
    let needs_load =
        view == ViewTab::Content && desired.is_some() && tc.st.borrow().target.is_none();
    if needs_load {
        {
            let mut st = tc.st.borrow_mut();
            st.conn = Some(conn);
            st.target = desired.clone();
            let pending = tc.pending_nav.borrow_mut().take();
            if let (Some(p), Some(t)) = (pending, &desired)
                && p.schema == t.schema
                && p.name == t.relation
            {
                apply_view(&mut st, &p.state);
            }
        }
        begin_load(shell, active, &tc);
    }
}

/// What the open step needs, owned so it can cross to the runtime.
struct LoadSpec {
    target: Target,
    order: Option<String>,
    filter: FilterSpec,
    need_columns: bool,
}

enum FilterSpec {
    None,
    /// Typed text, sent to the driver as it is: a WHERE clause, a Mongo filter document, a key pattern.
    Custom(String),
    Rows(Vec<FilterRule>),
}

struct Opened {
    cancel: Arc<dyn CursorCancel>,
    schema: SchemaRef,
    statement: String,
    where_text: String,
    columns: Option<Vec<FilterColumn>>,
    /// The key columns that name one row and why there are none, or why the question failed.
    identity: (Vec<String>, Option<String>),
}

enum Open {
    /// The generation moved before this got its turn.
    Stale,
    Done(Opened),
    Failed(String),
}

async fn open(
    conn: Arc<Connection>,
    slot: Slot,
    generation: Generation,
    number: u64,
    spec: LoadSpec,
) -> Open {
    let _lane = conn.lane().await;
    if !generation.is_current(number) {
        return Open::Stale;
    }
    if let Some(mut old) = slot.lock().await.take() {
        let _ = old.close().await;
    }
    let driver = conn.driver();
    let Target { schema, relation } = &spec.target;

    // Both of these need a dialect; MongoDB and Redis have none and only take the Custom text.
    let columns = match (conn.dialect(), spec.need_columns) {
        (Some(dialect), true) => {
            match dbedit::filter_columns(driver.as_ref(), dialect, schema, relation).await {
                Ok(columns) => Some(columns),
                Err(e) => return Open::Failed(e.to_string()),
            }
        }
        _ => None,
    };
    let where_text = match (&spec.filter, conn.dialect()) {
        (FilterSpec::None, _) => String::new(),
        (FilterSpec::Custom(text), _) => text.clone(),
        (FilterSpec::Rows(rules), Some(dialect)) => {
            let filter = RowFilter {
                schema: schema.clone(),
                relation: relation.clone(),
                rules: rules
                    .iter()
                    .map(|r| FilterRule {
                        column: r.column.clone(),
                        op: r.op,
                        value: r.value.clone(),
                        second: r.second.clone(),
                    })
                    .collect(),
            };
            match dbedit::filter_clause(driver.as_ref(), dialect, &filter).await {
                Ok(text) => text,
                Err(e) => return Open::Failed(e.to_string()),
            }
        }
        (FilterSpec::Rows(_), None) => {
            return Open::Failed("this connection filters in its own query language".into());
        }
    };
    // A total order, so that two fetches of the same table agree. A relation with no key gets none.
    let identity = match dbedit::identity(driver.as_ref(), schema, relation).await {
        Ok(identity) => (identity.columns, identity.obstacle),
        Err(e) => (Vec::new(), Some(e.to_string())),
    };
    let keys = identity.0.clone();
    let statement = browse::statement(
        &conn,
        &BrowseRequest {
            schema: schema.clone(),
            relation: relation.clone(),
            filter: Some(where_text.clone()).filter(|t| !t.trim().is_empty()),
            order: spec.order,
            keys,
            limit: None,
        },
    );
    match browse::open_cursor(&conn, &statement, BATCH_ROWS).await {
        Ok((cursor, cancel)) => {
            let schema = cursor.schema();
            *slot.lock().await = Some(cursor);
            Open::Done(Opened {
                cancel: Arc::from(cancel),
                schema,
                statement,
                where_text,
                columns,
                identity,
            })
        }
        Err(e) => Open::Failed(e.to_string()),
    }
}

enum Page {
    Stale,
    /// The cursor was closed (selection moved on) before this ran.
    Gone,
    Batch(RecordBatch),
    End,
    Cancelled,
    Failed(String),
}

async fn fetch(conn: Arc<Connection>, slot: Slot, generation: Generation, number: u64) -> Page {
    let _lane = conn.lane().await;
    // After the lane and before the cursor: a fetch that waited behind a newer open must not
    // take that open's rows.
    if !generation.is_current(number) {
        return Page::Stale;
    }
    let mut guard = slot.lock().await;
    let Some(cursor) = guard.as_mut() else {
        return Page::Gone;
    };
    let fetched: DbResult<Option<RecordBatch>> = cursor.fetch().await;
    match fetched {
        Ok(Some(batch)) => Page::Batch(batch),
        Ok(None) => {
            // Read to the end: nothing more will be asked of it, and a server-side cursor that
            // stays open keeps its transaction (PostgreSQL: idle in transaction, holding an
            // ACCESS SHARE lock on the table) — which makes a DROP or ALTER of this table from
            // the navigator wait forever. Close it now, under the lane and the slot we hold.
            if let Some(mut done) = guard.take() {
                let _ = done.close().await;
            }
            Page::End
        }
        Err(e) if e.is_cancelled() => Page::Cancelled,
        Err(e) => Page::Failed(e.to_string()),
    }
}

fn begin_load(shell: &Rc<Shell>, tab: TabId, tc: &Rc<TabContent>) {
    let (conn, spec, number) = {
        let mut st = tc.st.borrow_mut();
        let (Some(conn), Some(target)) = (st.conn.clone(), st.target.clone()) else {
            return;
        };
        let order = match (clean_order(&st.order), conn.dialect()) {
            (text, Some(_)) if !text.is_empty() => Some(text),
            _ => None,
        };
        let filter = if st.filter.rows.is_empty() && !st.filter.named.is_empty() {
            FilterSpec::Rows(rules_of_named(&st.filter.named))
        } else if st.filter.rows.is_empty() {
            match st.filter.custom.trim() {
                "" => FilterSpec::None,
                text => FilterSpec::Custom(text.to_owned()),
            }
        } else {
            let composed = match &st.columns {
                Some(columns) => rules_of(&st.filter.rows, columns),
                None => Err("the columns are not known yet".to_string()),
            };
            match composed {
                Ok(rules) => FilterSpec::Rows(rules),
                Err(message) => {
                    st.error = Some(message);
                    drop(st);
                    push(shell);
                    return;
                }
            }
        };
        let need_columns = st.columns.is_none();
        st.phase = Phase::Opening;
        st.error = None;
        st.stopped = false;
        st.exhausted = false;
        st.capped = false;
        st.millis = None;
        st.started = Some(Instant::now());
        st.canceller = None;
        let number = tc.generation.bump();
        // Stop during the open cannot reach the server — the canceller does not exist until the
        // cursor does — so it abandons: the generation moves and the cursor, when it arrives,
        // is closed with the next open or by `spawn_close`.
        let (generation, slot, c) = (tc.generation.clone(), tc.slot.clone(), conn.clone());
        st.running = Some(RunningTask::new("Opening", move || {
            generation.bump();
            spawn_close(c, slot);
        }));
        (
            conn,
            LoadSpec {
                target,
                order,
                filter,
                need_columns,
            },
            number,
        )
    };
    push(shell);
    bridge::spawn(
        &shell.ui,
        open(conn, tc.slot.clone(), tc.generation.clone(), number, spec),
        move |_ui: AppWindow, result| with_shell(|shell| opened(shell, tab, number, result)),
    );
}

fn opened(shell: &Rc<Shell>, tab: TabId, number: u64, result: Open) {
    let Some(tc) = shell.content.get(tab) else {
        return;
    };
    if !tc.generation.is_current(number) {
        return;
    }
    match result {
        Open::Stale => {}
        Open::Failed(message) => {
            {
                let mut st = tc.st.borrow_mut();
                st.phase = Phase::Idle;
                st.running = None;
                st.error = Some(message);
                st.stopped = true;
            }
            let session = shell.state.borrow().session_id(tab);
            if let Some(session) = session {
                crate::health::statement_failed(shell, session);
            }
            // Columns stay so that the filter bar can still be corrected.
            tc.model.reset(tc.model.schema());
            push(shell);
        }
        Open::Done(o) => {
            {
                let mut st = tc.st.borrow_mut();
                if let Some(columns) = o.columns.as_deref().or(st.columns.as_deref())
                    && !st.filter.named.is_empty()
                {
                    match rows_from_named(&st.filter.named, columns) {
                        Ok(rows) => st.filter.rows = rows,
                        // The browse ran with these rules; if the bar cannot show them, the
                        // Custom field shows what was applied instead.
                        Err(_) => st.filter.custom = o.where_text.clone(),
                    }
                    st.filter.named.clear();
                }
                st.canceller = Some(o.cancel);
                tc.edit.borrow_mut().identity = Some(o.identity);
                st.statement = o.statement;
                // The Custom field shows what the condition rows composed, read-only.
                if !st.filter.rows.is_empty() {
                    st.filter.composed = o.where_text.clone();
                }
                st.where_text = o.where_text;
                if let Some(columns) = o.columns {
                    st.columns = Some(columns);
                }
                st.running = None;
            }
            let tail = tc
                .st
                .borrow()
                .conn
                .as_ref()
                .and_then(|c| invented_tail(c.scheme()));
            tc.model.set_invented_tail(tail);
            tc.model.reset(o.schema);
            crate::editing::after_reset(&tc);
            if let Some(ui) = shell.ui.upgrade() {
                let g = ui.global::<ContentState>();
                g.set_sel_row(-1);
                g.set_sel_col(-1);
            }
            project_columns(&tc);
            project_filter(&tc);
            crate::fknav::request(shell, tab, &tc);
            request_fetch(shell, tab, &tc);
        }
    }
}

/// Starts a fetch if the rules allow one. Never two at once.
pub(crate) fn request_fetch(shell: &Rc<Shell>, tab: TabId, tc: &Rc<TabContent>) {
    let (conn, number) = {
        let mut st = tc.st.borrow_mut();
        let busy = st.phase == Phase::Fetching;
        if busy || st.exhausted || st.capped || st.stopped || st.error.is_some() {
            return;
        }
        let (Some(conn), Some(cancel)) = (st.conn.clone(), st.canceller.clone()) else {
            return;
        };
        st.phase = Phase::Fetching;
        st.running = Some(RunningTask::new("Loading rows", move || {
            spawn_cancel(cancel)
        }));
        (conn, tc.generation.current())
    };
    push(shell);
    bridge::spawn(
        &shell.ui,
        fetch(conn, tc.slot.clone(), tc.generation.clone(), number),
        move |_ui: AppWindow, page| with_shell(|shell| fetched(shell, tab, number, page)),
    );
}

fn fetched(shell: &Rc<Shell>, tab: TabId, number: u64, page: Page) {
    let Some(tc) = shell.content.get(tab) else {
        return;
    };
    if !tc.generation.is_current(number) {
        return;
    }
    let mut close_now = None;
    let mut failed = false;
    let mut browsed: Option<(String, Option<u128>, Option<String>)> = None;
    {
        let mut st = tc.st.borrow_mut();
        st.phase = Phase::Idle;
        st.running = None;
        match page {
            Page::Stale | Page::Gone => {}
            Page::Batch(batch) => {
                let keep = rows_to_keep(tc.model.rows(), batch.num_rows());
                if keep > 0 {
                    let from = tc.model.rows();
                    if tc.model.append(batch.slice(0, keep)) {
                        project_columns(&tc);
                    }
                    crate::editing::reapply(&tc, from);
                }
                if let Some((r, c)) = st.restore_sel
                    && r < tc.model.rows()
                {
                    st.restore_sel = None;
                    if let Some(ui) = shell.ui.upgrade() {
                        let g = ui.global::<ContentState>();
                        g.set_sel_row(r as i32);
                        g.set_sel_col(c as i32);
                    }
                }
                if st.millis.is_none() {
                    st.millis = st.started.map(|t| t.elapsed().as_millis());
                }
                if tc.model.rows() >= MAX_ROWS {
                    st.capped = true;
                    close_now = st.conn.clone();
                    browsed = Some((st.statement.clone(), st.millis, None));
                }
            }
            Page::End => {
                st.restore_sel = None;
                st.exhausted = true;
                tc.model.set_exhausted(true);
                if st.millis.is_none() {
                    st.millis = st.started.map(|t| t.elapsed().as_millis());
                }
                browsed = Some((st.statement.clone(), st.millis, None));
            }
            Page::Cancelled => {
                st.restore_sel = None;
                st.stopped = true
            }
            Page::Failed(message) => {
                failed = true;
                st.restore_sel = None;
                browsed = Some((st.statement.clone(), st.millis, Some(message.clone())));
                st.error = Some(message);
                st.stopped = true;
            }
        }
    }
    // One history entry per Content browse, when it ends (all rows, the cap, or an error).
    if let Some((statement, millis, error)) = browsed
        && !statement.is_empty()
    {
        let rows = tc.model.rows() as u64;
        crate::editor_ui::record(
            shell,
            tab,
            &statement,
            crate::store::history::Origin::Browse,
            millis.unwrap_or(0) as u64,
            error.is_none().then_some(rows),
            error,
        );
    }
    if let Some(conn) = close_now {
        spawn_close(conn, tc.slot.clone());
    }
    crate::editing::restore_scroll(shell, tab, &tc);
    push(shell);
    if failed {
        let session = shell.state.borrow().session_id(tab);
        if let Some(session) = session {
            crate::health::statement_failed(shell, session);
        }
    } else {
        prefetch_after_page(shell, tab, &tc);
    }
}

/// The grid asks for the next page only when its viewport or content height *changes*. A reload
/// whose first page has the same height as the one it replaced (a re-sort of a table that
/// fits the window) changes neither, so nothing would ever ask again and the status line would
/// stay at "5+ rows". After each page, ask the same question with what the grid last reported.
fn prefetch_after_page(shell: &Rc<Shell>, tab: TabId, tc: &Rc<TabContent>) {
    let Some(ui) = shell.ui.upgrade() else {
        return;
    };
    let g = ui.global::<ContentState>();
    let content = tc.model.rows() as f32 * crate::editing::ROW_HEIGHT;
    if near_end(g.get_viewport_y(), g.get_visible_height(), content) {
        request_fetch(shell, tab, tc);
    }
}

/// Reads the relation again with the same sort and filter (after a save or a commit). The
/// rows are replaced; staged edits that survive are drawn again as the rows arrive.
pub(crate) fn rebrowse(shell: &Rc<Shell>, tab: TabId) {
    let Some(tc) = shell.content.get(tab) else {
        return;
    };
    if tc.st.borrow().target.is_none() {
        return;
    }
    invalidate_inflight(&tc);
    begin_load(shell, tab, &tc);
}

/// The grid says the viewport is near the end.
fn need_more(shell: &Rc<Shell>) {
    // The Query grid reports through the same callback; it has nothing to page.
    if shell.state.borrow().tabs.active().view == ViewTab::Query {
        return;
    }
    let tab = shell.state.borrow().tabs.active().id;
    let Some(tc) = shell.content.get(tab) else {
        return;
    };
    let ready = {
        let st = tc.st.borrow();
        wants_next_page(PageState {
            exhausted: st.exhausted,
            capped: st.capped,
            stopped: st.stopped,
            failed: st.error.is_some(),
            busy: st.phase != Phase::Idle,
            near_end: true,
        })
    };
    if ready {
        request_fetch(shell, tab, &tc);
    }
}

/// Header click. Does nothing on a connection with no SQL dialect.
fn sort_clicked(shell: &Rc<Shell>, column: i32) {
    let tab = shell.state.borrow().tabs.active().id;
    let Some(tc) = shell.content.get(tab) else {
        return;
    };
    if crate::editing::refuse_if_staged(shell, &tc, "sorting") {
        return;
    }
    {
        let mut st = tc.st.borrow_mut();
        let Some(dialect) = st.conn.as_ref().and_then(|c| c.dialect()) else {
            return;
        };
        let dialect = *dialect;
        let schema = tc.model.schema();
        let Some(field) = usize::try_from(column)
            .ok()
            .and_then(|i| schema.fields().get(i).cloned())
        else {
            return;
        };
        st.sort = next_sort(st.sort.as_ref(), field.name());
        st.order = st
            .sort
            .as_ref()
            .map(|s| order_by(&dialect, s))
            .unwrap_or_default();
    }
    invalidate_inflight(&tc);
    begin_load(shell, tab, &tc);
}

/// Return in the filter bar.
fn apply_filter(shell: &Rc<Shell>) {
    let tab = shell.state.borrow().tabs.active().id;
    let Some(tc) = shell.content.get(tab) else {
        return;
    };
    if tc.st.borrow().target.is_none() {
        return;
    }
    if crate::editing::refuse_if_staged(shell, &tc, "filtering") {
        return;
    }
    invalidate_inflight(&tc);
    begin_load(shell, tab, &tc);
}

/// The Stop button.
fn stop(shell: &Rc<Shell>) {
    let tab = shell.state.borrow().tabs.active().id;
    let Some(tc) = shell.content.get(tab) else {
        return;
    };
    let task = {
        let mut st = tc.st.borrow_mut();
        st.stopped = true;
        let task = st.running.take();
        if st.phase == Phase::Opening {
            // Abandoned: nothing will come back to clear the phase.
            st.phase = Phase::Idle;
        }
        task
    };
    if let Some(task) = task {
        task.stop();
    }
    push(shell);
}

// ---- projection into the window ---------------------------------------------------------------

/// The column a driver adds to every page of documents for what its columns could not place. The
/// driver adds it whether or not anything lands there (it cannot know from a prefix), so a page of
/// uniform documents would show a column of NULLs: the grid leaves it out until a row has a value.
fn invented_tail(scheme: &str) -> Option<&'static str> {
    match scheme {
        "mongodb" | "mongodb+srv" => Some("_extra"),
        "elasticsearch" | "elasticsearchs" => Some("_source_extra"),
        _ => None,
    }
}

fn project_columns(tc: &TabContent) {
    let schema = tc.model.schema();
    let sort = tc.st.borrow().sort.clone();
    tc.column_rows.set_vec(
        schema
            .fields()
            .iter()
            .take(tc.model.visible_columns())
            .map(|f| GridColumn {
                name: f.name().as_str().into(),
                type_label: format::column_type_label(f).into(),
                sort: sort_code(sort.as_ref(), f.name()),
            })
            .collect::<Vec<_>>(),
    );
}

/// Rebuilds the filter rows of the window from the state. Not called on every keystroke:
/// replacing the rows would take the focus from the field being typed in.
fn project_filter(tc: &TabContent) {
    let st = tc.st.borrow();
    let columns = st.columns.as_deref().unwrap_or(&[]);
    tc.filter_rows.set_vec(
        st.filter
            .rows
            .iter()
            .map(|r| {
                let op = columns
                    .get(r.column)
                    .and_then(|c| c.operators.get(r.op))
                    .copied();
                FilterRowData {
                    column: r.column as i32,
                    op: r.op as i32,
                    value: r.value.as_str().into(),
                    second: r.second.as_str().into(),
                    needs_value: op.is_none_or(op_needs_value),
                    needs_second: op.is_some_and(op_needs_second),
                }
            })
            .collect::<Vec<_>>(),
    );
}

/// The Custom field's hint where the driver has a filter language of its own.
fn custom_hint(scheme: &str) -> &'static str {
    match scheme {
        "elasticsearch" | "elasticsearchs" => "Lucene query, e.g. status:active AND age:>30",
        "etcd" | "etcds" => "key prefix",
        _ => "",
    }
}

/// What the Content tab says while a routine or a sequence is selected.
pub const NOT_A_TABLE: &str = "This is not a table — see Structure";

/// Pushes the active tab's Content state into the window, then the editing and transaction
/// state that sits beside it. Cheap enough to call after any change.
pub(crate) fn push(shell: &Rc<Shell>) {
    push_content(shell);
    crate::editing::push(shell);
    crate::transfer_ui::push(shell);
    crate::valuepane::push(shell);
}

/// Whether the cursor can still deliver rows: nothing has ended, stopped or failed it.
pub(crate) fn can_fetch_more(tc: &TabContent) -> bool {
    let st = tc.st.borrow();
    !(st.exhausted || st.capped || st.stopped || st.error.is_some())
}

fn push_content(shell: &Rc<Shell>) {
    let Some(ui) = shell.ui.upgrade() else { return };
    let (tab, title, view, has_conn, dialect, scheme, not_a_table) = {
        let state = shell.state.borrow();
        let t = state.tabs.active();
        let s = state.active_session();
        (
            t.id,
            s.title.clone(),
            t.view,
            s.conn.is_some(),
            s.conn.as_ref().and_then(|c| c.dialect()),
            s.conn.as_ref().map(|c| c.scheme().to_string()),
            matches!(
                t.selected,
                Some(SelectedObject::Routine { .. } | SelectedObject::Sequence { .. })
            ),
        )
    };
    // The Query view's grid is drawn from the same `ContentState`; `query::push` fills it then.
    if view == ViewTab::Query {
        shell.content.shown.set(None);
        return;
    }
    shell.query.forget_installed();
    let g = ui.global::<ContentState>();
    let Some(tc) = shell.content.get(tab) else {
        shell.content.shown.set(None);
        g.set_has_result(false);
        g.set_filter_visible(false);
        g.set_busy(false);
        g.set_message(
            if not_a_table {
                NOT_A_TABLE
            } else if has_conn {
                "Select a table or view in the navigator to see its rows."
            } else {
                ""
            }
            .into(),
        );
        g.set_message_is_error(false);
        g.set_rows(ModelRc::default());
        g.set_columns(ModelRc::default());
        return;
    };
    if shell.content.shown.get() != Some(tab) {
        shell.content.shown.set(Some(tab));
        g.set_rows(ModelRc::from(tc.model.clone()));
        g.set_columns(ModelRc::from(tc.column_rows.clone()));
        g.set_widths(tc.model.widths());
        g.set_offsets(tc.model.offsets());
        g.set_filter_rows(ModelRc::from(tc.filter_rows.clone()));
    }
    let st = tc.st.borrow();
    let loaded = st.target.is_some();
    g.set_has_result(loaded && !not_a_table && !tc.model.schema().fields().is_empty());
    g.set_filter_visible(loaded && !not_a_table);
    g.set_sort_enabled(dialect.is_some());
    g.set_sort_tip(SORT_DISABLED_TIP.into());
    g.set_busy(st.phase != Phase::Idle);
    g.set_veil(st.phase != Phase::Idle && tc.model.rows() == 0);
    g.set_busy_label(
        st.running
            .as_ref()
            .map(|t| t.label.clone())
            .unwrap_or_else(|| "Loading rows".into())
            .into(),
    );
    g.set_message(
        match (&st.error, loaded) {
            (_, true) if not_a_table => NOT_A_TABLE.into(),
            (Some(e), _) => e.clone(),
            (None, true) if tc.model.total_rows() == 0 && st.exhausted => "No rows".into(),
            (None, false) if not_a_table => NOT_A_TABLE.into(),
            (None, false) => "Select a table or view in the navigator to see its rows.".into(),
            _ => String::new(),
        }
        .into(),
    );
    g.set_message_is_error(st.error.is_some());

    // Filter bar.
    let columns = st.columns.as_deref().unwrap_or(&[]);
    let names: Vec<SharedString> = columns.iter().map(|c| c.name.as_str().into()).collect();
    let ops: Vec<ModelRc<SharedString>> = columns
        .iter()
        .map(|c| {
            ModelRc::from(Rc::new(VecModel::from(
                c.operators
                    .iter()
                    .map(|o| SharedString::from(op_label(*o)))
                    .collect::<Vec<_>>(),
            )))
        })
        .collect();
    g.set_filter_columns(ModelRc::from(Rc::new(VecModel::from(names))));
    g.set_filter_ops(ModelRc::from(Rc::new(VecModel::from(ops))));
    g.set_custom_only(dialect.is_none());
    if g.get_order_by().as_str() != st.order {
        g.set_order_by(st.order.as_str().into());
    }
    g.set_watch_available(matches!(scheme.as_deref(), Some("etcd" | "etcds")));
    g.set_custom_hint(custom_hint(scheme.as_deref().unwrap_or("")).into());
    let has_rows = !st.filter.rows.is_empty();
    g.set_custom_read_only(has_rows);
    let shown_custom = if has_rows {
        st.filter.composed.clone()
    } else {
        st.filter.custom.clone()
    };
    if g.get_custom().as_str() != shown_custom {
        g.set_custom(shown_custom.into());
    }

    // The status bar says what the result is while Content is showing it.
    if view == ViewTab::Content && loaded {
        // The status bar keeps the connection; the counts and the statement are the grid's footer.
        ui.set_status_left(title.into());
    }
    g.set_footer_counts(
        if loaded && !not_a_table && st.error.is_none() {
            counts_line(&StatusInfo {
                rows: tc.model.rows(),
                exhausted: st.exhausted,
                capped: st.capped,
                millis: st.millis,
                loading_more: st.phase == Phase::Fetching && tc.model.rows() > 0,
                stopped: st.stopped && st.error.is_none(),
            })
        } else {
            String::new()
        }
        .into(),
    );
    g.set_footer_sql(footer_sql(&st.statement).into());
    ui.set_status_busy(st.phase != Phase::Idle);
}

// ---- viewing and navigating (Phase 16) --------------------------------------------------------

/// The selected cell, when there is one.
pub(crate) fn current_selection(shell: &Rc<Shell>) -> Option<(usize, usize)> {
    let ui = shell.ui.upgrade()?;
    let g = ui.global::<ContentState>();
    Some((
        usize::try_from(g.get_sel_row()).ok()?,
        usize::try_from(g.get_sel_col()).ok()?,
    ))
}

/// Records what the tab looks like now on its current history entry (before the cursor moves).
fn save_current(shell: &Rc<Shell>, tc: &Rc<TabContent>) {
    let view = capture(tc, current_selection(shell));
    let mut nav = tc.nav.borrow_mut();
    let kind = nav.current().and_then(|e| e.state.kind);
    nav.save(ViewState { kind, ..view });
}

/// What a history entry restores of this tab as it is now.
fn capture(tc: &TabContent, selected: Option<(usize, usize)>) -> ViewState {
    let st = tc.st.borrow();
    let columns = st.columns.as_deref().unwrap_or(&[]);
    let mut rules = named_of_rows(&st.filter.rows, columns);
    // Rules restored but not yet turned into rows are still the filter.
    if st.filter.rows.is_empty() {
        rules = st.filter.named.clone();
    }
    ViewState {
        rules,
        custom: st.filter.custom.clone(),
        sort: st
            .sort
            .as_ref()
            .map(|s| (s.column.clone(), s.dir == SortDir::Desc)),
        selected,
        kind: None,
    }
}

/// Puts a history entry's filter, order and cell into the state, to be used by the next load.
fn apply_view(st: &mut State, v: &ViewState) {
    st.order = match (&v.sort, st.conn.as_ref().and_then(|c| c.dialect())) {
        (Some((column, desc)), Some(dialect)) => order_by(
            dialect,
            &Sort {
                column: column.clone(),
                dir: if *desc { SortDir::Desc } else { SortDir::Asc },
            },
        ),
        _ => String::new(),
    };
    st.sort = v.sort.as_ref().map(|(column, desc)| Sort {
        column: column.clone(),
        dir: if *desc { SortDir::Desc } else { SortDir::Asc },
    });
    st.filter.rows.clear();
    st.filter.composed.clear();
    st.filter.named = v.rules.clone();
    st.filter.custom = v.custom.clone();
    st.restore_sel = v.selected;
    if let Some(columns) = st.columns.as_deref()
        && !st.filter.named.is_empty()
        && let Ok(rows) = rows_from_named(&st.filter.named, columns)
    {
        st.filter.rows = rows;
        st.filter.named.clear();
    }
}

fn kind_of(
    shell: &Rc<Shell>,
    schema: &str,
    name: &str,
    hint: Option<dbconn::RelationKind>,
) -> dbconn::RelationKind {
    hint.or_else(|| {
        shell
            .state
            .borrow()
            .active_session()
            .nav
            .relation_kind(schema, name)
    })
    .unwrap_or(dbconn::RelationKind::Table)
}

/// Shows `schema.name` with `view` restored: through the selection when it is another relation
/// (the sync loads it), in place when it is the one already shown.
fn show_with(
    shell: &Rc<Shell>,
    tab: TabId,
    tc: &Rc<TabContent>,
    schema: String,
    name: String,
    view: ViewState,
    to_content: bool,
) {
    let kind = kind_of(shell, &schema, &name, view.kind);
    let object = SelectedObject::Relation {
        schema: schema.clone(),
        name: name.clone(),
        kind,
    };
    if tc.target() == Some((schema.clone(), name.clone())) {
        apply_view(&mut tc.st.borrow_mut(), &view);
        shell.update(|s| {
            s.tabs.select(object);
            if to_content {
                s.tabs.set_view(ViewTab::Content);
            }
        });
        invalidate_inflight(tc);
        begin_load(shell, tab, tc);
        return;
    }
    *tc.pending_nav.borrow_mut() = Some(PendingNav {
        schema,
        name,
        state: view,
    });
    shell.update(|s| {
        s.tabs.select(object);
        if to_content {
            s.tabs.set_view(ViewTab::Content);
        }
    });
}

/// ⌘[ and ⌘]: the previous or next relation of this tab's history, with its state.
pub(crate) fn go_history(shell: &Rc<Shell>, back: bool) {
    let tab = shell.state.borrow().tabs.active().id;
    let Some(tc) = shell.content.get(tab) else {
        return;
    };
    if crate::editing::refuse_if_staged(
        shell,
        &tc,
        if back { "going back" } else { "going forward" },
    ) {
        return;
    }
    save_current(shell, &tc);
    let entry = {
        let mut nav = tc.nav.borrow_mut();
        if back { nav.back() } else { nav.forward() }.cloned()
    };
    let Some(e) = entry else { return };
    show_with(shell, tab, &tc, e.schema, e.name, e.state, false);
}

/// The cell context menu's "filter by this value": an Equals rule (IsNull for NULL) on the
/// filter bar, and the table read again.
pub(crate) fn filter_by_value(shell: &Rc<Shell>, row: usize, col: usize) {
    let tab = shell.state.borrow().tabs.active().id;
    let Some(tc) = shell.content.get(tab) else {
        return;
    };
    if crate::editing::refuse_if_staged(shell, &tc, "filtering") {
        return;
    }
    let refusal = {
        let mut st = tc.st.borrow_mut();
        let outcome: Result<(), String> = (|| {
            if st.target.is_none() || st.conn.as_ref().and_then(|c| c.dialect()).is_none() {
                return Err("This connection filters in its own query language".into());
            }
            if !st.filter.custom.trim().is_empty() && st.filter.rows.is_empty() {
                return Err("Clear the Custom filter first: conditions replace it".into());
            }
            let Some(columns) = st.columns.as_ref() else {
                return Err("The columns are not known yet".into());
            };
            let schema = tc.model.schema();
            let name = schema
                .fields()
                .get(col)
                .map(|f| f.name().clone())
                .ok_or("No such column")?;
            let (index, column) = columns
                .iter()
                .enumerate()
                .find(|(_, c)| c.name == name)
                .ok_or_else(|| format!("{name} cannot be filtered"))?;
            let (op, value) = match tc.model.stored_cell(row, col) {
                Some(crate::grid::format::Stored::Null) => (FilterOp::IsNull, String::new()),
                Some(crate::grid::format::Stored::Text(t)) => (FilterOp::Equals, t),
                Some(crate::grid::format::Stored::Bytes(_)) => {
                    return Err("Binary values cannot be filtered by value".into());
                }
                None => return Err("That row is no longer loaded".into()),
            };
            let op_index = column
                .operators
                .iter()
                .position(|o| *o == op)
                .ok_or_else(|| format!("{name} cannot be compared that way"))?;
            st.filter.rows.push(FilterRowState {
                column: index,
                op: op_index,
                value,
                second: String::new(),
            });
            st.filter.composed.clear();
            Ok(())
        })();
        outcome.err()
    };
    if let Some(message) = refusal {
        crate::editing::say(shell, message, true);
        return;
    }
    project_filter(&tc);
    invalidate_inflight(&tc);
    begin_load(shell, tab, &tc);
}

/// Follows a foreign key: shows the relation it names, filtered to the rows it points at.
pub(crate) fn follow_key(shell: &Rc<Shell>, outbound: bool, id: usize, row: usize) {
    let tab = shell.state.borrow().tabs.active().id;
    let Some(tc) = shell.content.get(tab) else {
        return;
    };
    let link = {
        let fk = tc.fk.borrow();
        let Some(loaded) = fk.as_ref() else { return };
        let list = if outbound {
            &loaded.data.outbound
        } else {
            &loaded.data.inbound
        };
        let Some(link) = list.get(id) else { return };
        link.clone()
    };
    if crate::editing::refuse_if_staged(shell, &tc, "following a key") {
        return;
    }
    let schema = tc.model.schema();
    let values: Result<Vec<Option<String>>, String> = link
        .mine
        .iter()
        .map(|name| {
            let col = schema
                .fields()
                .iter()
                .position(|f| f.name() == name)
                .ok_or_else(|| format!("{name} is not in the grid"))?;
            match tc.model.stored_cell(row, col) {
                Some(crate::grid::format::Stored::Null) => Ok(None),
                Some(crate::grid::format::Stored::Text(t)) => Ok(Some(t)),
                Some(crate::grid::format::Stored::Bytes(_)) => {
                    Err("Binary keys cannot be followed".to_string())
                }
                None => Err("That row is no longer loaded".to_string()),
            }
        })
        .collect();
    let rules = values.and_then(|v| crate::fknav::rules_for(&link, &v));
    let rules = match rules {
        Ok(r) => r,
        Err(message) => {
            crate::editing::say(shell, message, true);
            return;
        }
    };
    let kind = kind_of(shell, &link.schema, &link.table, None);
    let state = ViewState {
        rules,
        kind: Some(kind),
        ..ViewState::default()
    };
    save_current(shell, &tc);
    tc.nav
        .borrow_mut()
        .visit_always(&link.schema, &link.table, state.clone());
    show_with(shell, tab, &tc, link.schema, link.table, state, true);
}

/// Back and Forward are possible, for the toolbar.
pub(crate) fn history_flags(shell: &Rc<Shell>, tab: TabId) -> (bool, bool) {
    shell
        .content
        .get(tab)
        .map(|tc| {
            let nav = tc.nav.borrow();
            (nav.can_back(), nav.can_forward())
        })
        .unwrap_or((false, false))
}

// ---- wiring -----------------------------------------------------------------------------------

fn with_active(shell: &Rc<Shell>, f: impl FnOnce(&Rc<TabContent>)) {
    let tab = shell.state.borrow().tabs.active().id;
    if let Some(tc) = shell.content.get(tab) {
        f(&tc);
    }
}

pub fn wire(ui: &AppWindow, shell: &Rc<Shell>) {
    let g = ui.global::<ContentState>();
    g.on_viewport_changed({
        let shell = shell.clone();
        move |content_y, visible, content| {
            if near_end(content_y, visible, content) {
                need_more(&shell);
            }
        }
    });
    g.on_sort_clicked({
        let shell = shell.clone();
        move |column| sort_clicked(&shell, column)
    });
    g.on_column_resized({
        let shell = shell.clone();
        move |column, width| {
            if crate::query::column_resized(&shell, column, width) {
                return;
            }
            with_active(&shell, |tc| {
                if let Ok(i) = usize::try_from(column) {
                    tc.model.set_width(i, width);
                }
            })
        }
    });
    g.on_stop({
        let shell = shell.clone();
        move || stop(&shell)
    });
    g.on_watch({
        let shell = shell.clone();
        move || {
            let mut asked = None;
            with_active(&shell, |tc| {
                let st = tc.st.borrow();
                // What the grid is showing, not what is half typed in the field.
                asked = st.target.as_ref().map(|t| {
                    (
                        (t.schema.clone(), t.relation.clone()),
                        st.where_text.clone(),
                    )
                });
            });
            if let Some((target, filter)) = asked {
                crate::live_ui::start(&shell, Some(target), filter);
            }
        }
    });
    ui.on_stop_task({
        let shell = shell.clone();
        move || {
            if crate::transfer_ui::stop_active(&shell) {
                return;
            }
            if shell.state.borrow().tabs.active().view == ViewTab::Query {
                crate::query::stop(&shell);
            } else {
                stop(&shell);
            }
        }
    });
    g.on_filter_apply({
        let shell = shell.clone();
        move || apply_filter(&shell)
    });
    g.on_filter_add({
        let shell = shell.clone();
        move || {
            with_active(&shell, |tc| {
                {
                    let mut st = tc.st.borrow_mut();
                    if st.columns.as_ref().is_none_or(|c| c.is_empty()) {
                        return;
                    }
                    st.filter.rows.push(FilterRowState::default());
                    // Rows replace the Custom text; it comes back when the last row goes.
                    st.filter.composed.clear();
                }
                project_filter(tc);
            });
            push(&shell);
        }
    });
    g.on_filter_remove({
        let shell = shell.clone();
        move |row| {
            with_active(&shell, |tc| {
                {
                    let mut st = tc.st.borrow_mut();
                    if let Ok(i) = usize::try_from(row)
                        && i < st.filter.rows.len()
                    {
                        st.filter.rows.remove(i);
                    }
                }
                project_filter(tc);
            });
            push(&shell);
        }
    });
    g.on_filter_column_changed({
        let shell = shell.clone();
        move |row, column| {
            with_active(&shell, |tc| {
                {
                    let mut st = tc.st.borrow_mut();
                    if let Some(r) = usize::try_from(row)
                        .ok()
                        .and_then(|i| st.filter.rows.get_mut(i))
                    {
                        r.column = usize::try_from(column).unwrap_or(0);
                        // The new column's operator list is another list.
                        r.op = 0;
                    }
                }
                project_filter(tc);
            })
        }
    });
    g.on_filter_op_changed({
        let shell = shell.clone();
        move |row, op| {
            with_active(&shell, |tc| {
                {
                    let mut st = tc.st.borrow_mut();
                    if let Some(r) = usize::try_from(row)
                        .ok()
                        .and_then(|i| st.filter.rows.get_mut(i))
                    {
                        r.op = usize::try_from(op).unwrap_or(0);
                    }
                }
                project_filter(tc);
            })
        }
    });
    g.on_filter_value_edited({
        let shell = shell.clone();
        move |row, text| {
            with_active(&shell, |tc| {
                let mut st = tc.st.borrow_mut();
                if let Some(r) = usize::try_from(row)
                    .ok()
                    .and_then(|i| st.filter.rows.get_mut(i))
                {
                    r.value = text.to_string();
                }
            })
        }
    });
    g.on_filter_second_edited({
        let shell = shell.clone();
        move |row, text| {
            with_active(&shell, |tc| {
                let mut st = tc.st.borrow_mut();
                if let Some(r) = usize::try_from(row)
                    .ok()
                    .and_then(|i| st.filter.rows.get_mut(i))
                {
                    r.second = text.to_string();
                }
            })
        }
    });
    g.on_order_edited({
        let shell = shell.clone();
        move |text| {
            with_active(&shell, |tc| {
                let mut st = tc.st.borrow_mut();
                st.order = text.to_string();
                st.sort = None;
            })
        }
    });
    g.on_custom_edited({
        let shell = shell.clone();
        move |text| {
            with_active(&shell, |tc| {
                let mut st = tc.st.borrow_mut();
                if st.filter.rows.is_empty() {
                    st.filter.custom = text.to_string();
                }
            })
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbedit::FilterOp::*;

    fn sort(column: &str, dir: SortDir) -> Sort {
        Sort {
            column: column.into(),
            dir,
        }
    }

    #[test]
    fn the_sort_cycle_is_none_ascending_descending_none() {
        let first = next_sort(None, "id");
        assert_eq!(first, Some(sort("id", SortDir::Asc)));
        let second = next_sort(first.as_ref(), "id");
        assert_eq!(second, Some(sort("id", SortDir::Desc)));
        assert_eq!(next_sort(second.as_ref(), "id"), None);
    }

    #[test]
    fn clicking_another_column_starts_it_ascending() {
        let on_id = sort("id", SortDir::Desc);
        assert_eq!(
            next_sort(Some(&on_id), "name"),
            Some(sort("name", SortDir::Asc))
        );
    }

    #[test]
    fn header_marker_codes() {
        let s = sort("a", SortDir::Desc);
        assert_eq!(sort_code(Some(&s), "a"), 2);
        assert_eq!(sort_code(Some(&s), "b"), 0);
        assert_eq!(sort_code(None, "a"), 0);
        assert_eq!(sort_code(Some(&sort("a", SortDir::Asc)), "a"), 1);
    }

    #[test]
    fn order_text_is_quoted_by_the_dialect_and_has_no_order_by() {
        let pg = dbsql::of_scheme("postgres").unwrap();
        let mysql = dbsql::of_scheme("mysql").unwrap();
        let mssql = dbsql::of_scheme("sqlserver").unwrap();
        // Lower-case plain names are left bare by `quote`.
        assert_eq!(order_by(pg, &sort("id", SortDir::Asc)), "id ASC");
        // Mixed case and a space need quotes, in the dialect's own marks.
        assert_eq!(
            order_by(pg, &sort("Order Id", SortDir::Desc)),
            "\"Order Id\" DESC"
        );
        assert_eq!(
            order_by(mysql, &sort("Order Id", SortDir::Desc)),
            "`Order Id` DESC"
        );
        assert_eq!(
            order_by(mssql, &sort("Order Id", SortDir::Asc)),
            "[Order Id] ASC"
        );
        // A keyword is quoted, and a quote inside a name is doubled.
        assert_eq!(
            order_by(pg, &sort("select", SortDir::Asc)),
            "\"select\" ASC"
        );
        assert_eq!(order_by(pg, &sort("a\"b", SortDir::Asc)), "\"a\"\"b\" ASC");
        assert!(!order_by(pg, &sort("id", SortDir::Asc)).contains("ORDER BY"));
    }

    #[test]
    fn the_order_text_reaches_the_driver_statement_before_the_keys() {
        // The real pipeline: order from the header, keys appended for a total order.
        let sqlite = dbsql::of_scheme("sqlite").unwrap();
        let keys = vec!["id".to_string()];
        let order = order_by(sqlite, &sort("Name", SortDir::Desc));
        let statement = dbconn::Browse {
            schema: "",
            relation: "t",
            filter: Some("a > 1"),
            order: Some(&order),
            keys: &keys,
            limit: None,
        }
        .sql(sqlite);
        assert!(
            statement.ends_with("WHERE a > 1 ORDER BY \"Name\" DESC, id"),
            "{statement}"
        );
    }

    #[test]
    fn a_stale_answer_is_dropped_by_the_generation_counter() {
        let generation = Generation::default();
        let first = generation.bump();
        assert!(generation.is_current(first));
        // A sort click starts a second load while the first is still in flight.
        let second = generation.bump();
        assert!(
            !generation.is_current(first),
            "the first load's batch is late"
        );
        assert!(generation.is_current(second));
        // A clone shares the counter: the runtime task sees the UI thread's bump.
        let in_task = generation.clone();
        generation.bump();
        assert!(!in_task.is_current(second));
    }

    #[test]
    fn the_row_ceiling_cuts_the_last_batch() {
        assert_eq!(rows_to_keep(0, 8192), 8192);
        assert_eq!(rows_to_keep(MAX_ROWS - 100, 8192), 100);
        assert_eq!(rows_to_keep(MAX_ROWS, 8192), 0);
        assert_eq!(rows_to_keep(MAX_ROWS + 5, 1), 0);
    }

    #[test]
    fn near_the_end_means_within_two_screens() {
        // 1000px viewport, 100,000px of rows.
        assert!(!near_end(0.0, 1000.0, 100_000.0));
        assert!(!near_end(-96_000.0, 1000.0, 100_000.0), "3000px left");
        assert!(near_end(-97_500.0, 1000.0, 100_000.0), "1500px left");
        assert!(near_end(-99_000.0, 1000.0, 100_000.0));
        assert!(
            !near_end(0.0, 0.0, 0.0),
            "no viewport yet is not near anything"
        );
        assert!(near_end(0.0, 1000.0, 500.0), "everything fits on screen");
    }

    #[test]
    fn never_two_fetches_and_none_after_the_end_a_stop_or_the_ceiling() {
        let ready = PageState {
            near_end: true,
            ..PageState::default()
        };
        assert!(wants_next_page(ready));
        assert!(!wants_next_page(PageState {
            busy: true,
            ..ready
        }));
        assert!(!wants_next_page(PageState {
            exhausted: true,
            ..ready
        }));
        assert!(!wants_next_page(PageState {
            capped: true,
            ..ready
        }));
        assert!(!wants_next_page(PageState {
            stopped: true,
            ..ready
        }));
        assert!(!wants_next_page(PageState {
            failed: true,
            ..ready
        }));
        assert!(!wants_next_page(PageState {
            near_end: false,
            ..ready
        }));
    }

    #[test]
    fn digits_are_grouped() {
        assert_eq!(group_digits(0), "0");
        assert_eq!(group_digits(999), "999");
        assert_eq!(group_digits(1000), "1,000");
        assert_eq!(group_digits(12345), "12,345");
        assert_eq!(group_digits(1_000_000), "1,000,000");
    }

    #[test]
    fn the_counts_line_reads_as_the_brief_says() {
        let mut s = StatusInfo {
            rows: 12345,
            exhausted: true,
            millis: Some(87),
            ..StatusInfo::default()
        };
        assert_eq!(counts_line(&s), "12,345 rows · 87 ms");
        s.exhausted = false;
        s.loading_more = true;
        assert_eq!(counts_line(&s), "12,345+ rows · 87 ms · loading more…");
        s.loading_more = false;
        s.stopped = true;
        assert!(counts_line(&s).ends_with(" · stopped"));
        s.stopped = false;
        s.rows = MAX_ROWS;
        s.capped = true;
        assert_eq!(
            counts_line(&s),
            "1,000,000 rows · first 1,000,000 rows · 87 ms"
        );
    }

    /// `1 rows` read as a typo in every footer that printed a single row.
    #[test]
    fn one_row_is_singular_wherever_a_count_meets_its_noun() {
        let one = StatusInfo {
            rows: 1,
            exhausted: true,
            millis: Some(4),
            ..StatusInfo::default()
        };
        assert_eq!(counts_line(&one), "1 row · 4 ms");
        assert_eq!(counts_line(&StatusInfo { rows: 0, ..one }), "0 rows · 4 ms");
        assert_eq!(crate::state::query::plural(1, "row", "rows"), "1 row");
        assert_eq!(crate::state::query::plural(2, "row", "rows"), "2 rows");
    }

    #[test]
    fn the_footer_statement_is_one_line_cut_in_the_middle() {
        assert_eq!(
            footer_sql("SELECT *\n  FROM t\n ORDER BY id"),
            "SELECT * FROM t ORDER BY id"
        );
        let long = format!("SELECT {} FROM t ORDER BY id LIMIT 1000", "a, ".repeat(100));
        let cut = footer_sql(&long);
        assert!(cut.chars().count() <= 110, "{cut}");
        assert!(
            cut.starts_with("SELECT a,") && cut.ends_with("LIMIT 1000"),
            "{cut}"
        );
        assert!(cut.contains('…'));
    }

    #[test]
    fn the_order_by_text_loses_a_typed_keyword() {
        assert_eq!(clean_order("  name DESC "), "name DESC");
        assert_eq!(clean_order("ORDER BY name, id"), "name, id");
        assert_eq!(clean_order("order   by x"), "x");
        assert_eq!(clean_order("ordering"), "ordering");
        assert_eq!(clean_order(""), "");
    }

    fn columns() -> Vec<FilterColumn> {
        vec![
            FilterColumn {
                name: "id".into(),
                data_type: "integer".into(),
                operators: vec![Equals, IsNull, Between],
            },
            FilterColumn {
                name: "Name".into(),
                data_type: "text".into(),
                operators: vec![Equals, Contains],
            },
        ]
    }

    #[test]
    fn rows_become_rules_with_values_only_where_the_operator_takes_them() {
        let rows = vec![
            FilterRowState {
                column: 0,
                op: 1, // IsNull
                value: "ignored".into(),
                second: "ignored".into(),
            },
            FilterRowState {
                column: 0,
                op: 2, // Between
                value: "1".into(),
                second: "9".into(),
            },
            FilterRowState {
                column: 1,
                op: 1, // Contains
                value: "ab".into(),
                second: "stray".into(),
            },
        ];
        let rules = rules_of(&rows, &columns()).unwrap();
        assert_eq!(rules[0].op, IsNull);
        assert_eq!(
            (rules[0].value.clone(), rules[0].second.clone()),
            (None, None)
        );
        assert_eq!(rules[1].value.as_deref(), Some("1"));
        assert_eq!(rules[1].second.as_deref(), Some("9"));
        assert_eq!(rules[2].column, "Name");
        assert_eq!(rules[2].value.as_deref(), Some("ab"));
        assert_eq!(rules[2].second, None, "only Between has a second value");
    }

    #[test]
    fn a_row_pointing_at_nothing_is_an_error_not_a_skip() {
        let bad_column = vec![FilterRowState {
            column: 5,
            ..FilterRowState::default()
        }];
        assert!(rules_of(&bad_column, &columns()).is_err());
        let bad_op = vec![FilterRowState {
            column: 1,
            op: 7,
            ..FilterRowState::default()
        }];
        assert!(rules_of(&bad_op, &columns()).is_err());
        assert_eq!(rules_of(&[], &columns()).unwrap().len(), 0);
    }

    #[test]
    fn every_operator_has_a_label_and_value_rules() {
        for op in [
            Equals,
            NotEquals,
            IsNull,
            IsNotNull,
            LessThan,
            LessOrEqual,
            GreaterThan,
            GreaterOrEqual,
            Between,
            Contains,
            StartsWith,
            EndsWith,
        ] {
            assert!(!op_label(op).is_empty());
        }
        assert!(!op_needs_value(IsNull) && !op_needs_value(IsNotNull));
        assert!(op_needs_value(Equals) && op_needs_second(Between));
        assert!(!op_needs_second(Equals));
    }
}
