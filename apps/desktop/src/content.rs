//! The Content tab: shows one relation's rows in the result grid, a page at a time.
//!
//! Selecting a relation (navigator) while Content is the active view reads one page of the
//! driver's own browse statement: one statement, read to its end, its cursor closed before the
//! rows are drawn (`dbengine::ops::browse::read_page`). More rows are another statement, asked
//! for with the pager in the grid's footer. Nothing is held open between pages, so a table on
//! screen keeps no transaction and no lock on the server. The rules that need no window — the
//! sort cycle, the ORDER BY text, which answers are stale, where a page starts, the status line,
//! the filter rows turned into rules — are plain functions at the top and are unit tested. The
//! controller below them starts the work on the tokio runtime and applies its answers on the UI
//! thread.
//!
//! How the pieces are held:
//! * One `TabContent` per tab: a tab keeps its rows when another tab is shown.
//! * A load takes `conn.lane()` for its own duration: the catalog reads, the page's statement
//!   and the close of its cursor. Nothing holds the lane between loads.
//! * Stop calls the `CursorCancel` the load hands out once its cursor exists. It does not take
//!   the lane. Before the cursor exists there is nothing to tell the server; the load cancels
//!   itself when it gets that far.
//! * A `Generation` is bumped by anything that makes older answers wrong (new selection, sort,
//!   filter, another page, Stop, tab closed). A task checks it after it gets the lane, and the UI
//!   side checks it again before applying.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use dbconn::CursorCancel;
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
use crate::store::settings::PAGE_SIZES;

/// Rows a fetch asks the cursor for. The Swift app's `batchRows` (AppModel.swift:843).
pub const BATCH_ROWS: usize = 8192;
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

// ---- generations and pages --------------------------------------------------------------------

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

/// How many rows come before the first row of `page` (counted from 1). `None` for a page no
/// statement can ask for: zero, or so far in that the offset does not fit.
pub fn page_offset(page: u64, page_size: u32) -> Option<u64> {
    page.checked_sub(1)?.checked_mul(u64::from(page_size))
}

/// The page number typed into the pager's field, when it is one.
pub fn typed_page(text: &str, page_size: u32) -> Option<u64> {
    let page = text.trim().parse::<u64>().ok()?;
    page_offset(page, page_size).map(|_| page)
}

/// The page that holds the first row now on screen once a page holds `new_size` rows, so that
/// changing the size does not move the user to another part of the table.
pub fn page_after_resize(page: u64, old_size: u32, new_size: u32) -> u64 {
    page_offset(page, old_size).unwrap_or(0) / u64::from(new_size.max(1)) + 1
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
    /// Rows on the page.
    pub rows: usize,
    /// Rows of the table before the first one on the page.
    pub offset: u64,
    /// Whether a page follows this one.
    pub more: bool,
    pub millis: Option<u128>,
}

/// The grid footer's first part. A first page that is the whole table says how many rows that
/// is (`37 rows · 12 ms`). Any other page says which rows it is (`Rows 51–100 · 12 ms`): a
/// count there would read as the size of the table, which nothing has counted.
pub fn counts_line(s: &StatusInfo) -> String {
    let whole_table = s.offset == 0 && !s.more;
    let mut out = if whole_table || s.rows == 0 {
        crate::state::query::plural(s.rows as u64, "row", "rows")
    } else {
        let first = s.offset as usize + 1;
        format!(
            "Rows {}–{}",
            group_digits(first),
            group_digits(first + s.rows - 1)
        )
    };
    if let Some(ms) = s.millis {
        out.push_str(&format!(" · {ms} ms"));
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

/// Where a load puts its cursor's canceller once there is one, for Stop to find.
type CancelCell = Arc<std::sync::Mutex<Option<Arc<dyn CursorCancel>>>>;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Target {
    schema: String,
    relation: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    Loading,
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
    running: Option<RunningTask>,
    /// The page on screen, from 1. A page being read is not it until its rows arrive.
    page: u64,
    /// Rows of the table before the first one on screen. Kept beside `page` because the tab's
    /// page size is already the next page's from the moment another size is chosen, while the
    /// rows on screen are still the ones read at the old size.
    offset: u64,
    /// The order and filter the page on screen was asked with (`ask_key`), and those of the load
    /// now running. Refresh compares the first with the bar as it stands: the same reads this
    /// page again, anything else is another set of rows and starts at its first page.
    asked: Option<String>,
    asking: Option<String>,
    /// Whether a page follows the one on screen.
    more: bool,
    /// A page of the target has been read and is what the grid holds.
    arrived: bool,
    stopped: bool,
    error: Option<String>,
    started: Option<Instant>,
    millis: Option<u128>,
    where_text: String,
    /// The statement that read the page on screen.
    statement: String,
    /// The cell Back selects again, when the page that arrives has its row.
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
            running: None,
            page: 1,
            offset: 0,
            asked: None,
            asking: None,
            more: false,
            arrived: false,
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
    /// Rows a page holds in this tab. It starts as the default of the settings and is the tab's
    /// own from then on: picking a size here changes no other tab.
    page_size: Cell<u32>,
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
    fn new(page_size: u32) -> Self {
        TabContent {
            model: Rc::new(GridModel::new()),
            column_rows: Rc::new(VecModel::default()),
            filter_rows: Rc::new(VecModel::default()),
            generation: Generation::default(),
            page_size: Cell::new(page_size),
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

    /// The rows of the page now held.
    pub fn rows(&self) -> usize {
        self.model.rows()
    }

    /// The page on screen (from 1) and whether one follows it.
    pub fn page(&self) -> (u64, bool) {
        let st = self.st.borrow();
        (st.page, st.more)
    }

    /// Whether a page is being read.
    pub fn loading(&self) -> bool {
        self.st.borrow().phase != Phase::Idle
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

    fn get_or_create(&self, id: TabId, page_size: u32) -> Rc<TabContent> {
        self.tabs
            .borrow_mut()
            .entry(id)
            .or_insert_with(|| Rc::new(TabContent::new(page_size)))
            .clone()
    }
}

fn spawn_cancel(cancel: Arc<dyn CursorCancel>) {
    dbengine::runtime().spawn(async move {
        // A cancel that finds nothing running still succeeds; one that fails has nobody to tell.
        let _ = cancel.cancel().await;
    });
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

/// Forgets the result. The tab's sort and filter go with it; its page size stays.
fn clear(tc: &TabContent) {
    invalidate_inflight(tc);
    *tc.st.borrow_mut() = State::blank();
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
    // A closed tab's rows go with it, and a load still running for it is stopped.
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
        desired.as_ref().map(|_| {
            let page_size = shell.settings.borrow().content_page_size;
            shell.content.get_or_create(active, page_size)
        })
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
        begin_load(shell, active, &tc, Load::FIRST);
    }
}

/// Which page a load reads, and what it leaves behind.
#[derive(Debug, Clone, Copy)]
struct Load {
    page: u64,
    /// Whether the statement goes into the history. Opening, refreshing, sorting and filtering
    /// do; turning a page or changing its size does not — a walk through a table would bury
    /// everything else in the list.
    record: bool,
    /// Whether the grid goes back to its first row when the rows arrive. Not for a re-read of
    /// the page already on screen (after a save, a commit, a schema change): the user is still
    /// looking at it.
    from_top: bool,
}

impl Load {
    /// The first page of what the tab now asks for: a new relation, a new sort or filter.
    const FIRST: Load = Load {
        page: 1,
        record: true,
        from_top: true,
    };
}

/// What a load needs, owned so it can cross to the runtime.
struct LoadSpec {
    target: Target,
    order: Option<String>,
    filter: FilterSpec,
    need_columns: bool,
    page: u64,
    page_size: u32,
}

#[derive(Debug)]
enum FilterSpec {
    None,
    /// Typed text, sent to the driver as it is: a WHERE clause, a Mongo filter document, a key pattern.
    Custom(String),
    Rows(Vec<FilterRule>),
}

/// A page, and what was learned on the way to it.
struct Arrived {
    rows: browse::Page,
    /// Which page it is, from 1.
    page: u64,
    /// Rows of the table before its first one.
    offset: u64,
    where_text: String,
    columns: Option<Vec<FilterColumn>>,
    /// The key columns that name one row and why there are none, or why the question failed.
    identity: (Vec<String>, Option<String>),
}

enum Loaded {
    /// The generation moved before this got its turn, or the read was told to stop.
    Stale,
    Done(Box<Arrived>),
    Failed(String),
}

async fn load(
    conn: Arc<Connection>,
    generation: Generation,
    number: u64,
    spec: LoadSpec,
    cancel: CancelCell,
) -> Loaded {
    let _lane = conn.lane().await;
    // After the lane: a load that waited behind a newer one must not run at all.
    if !generation.is_current(number) {
        return Loaded::Stale;
    }
    let driver = conn.driver();
    let Target { schema, relation } = &spec.target;

    // Both of these need a dialect; MongoDB and Redis have none and only take the Custom text.
    let columns = match (conn.dialect(), spec.need_columns) {
        (Some(dialect), true) => {
            match dbedit::filter_columns(driver.as_ref(), dialect, schema, relation).await {
                Ok(columns) => Some(columns),
                Err(e) => return Loaded::Failed(e.to_string()),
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
                Err(e) => return Loaded::Failed(e.to_string()),
            }
        }
        (FilterSpec::Rows(_), None) => {
            return Loaded::Failed("this connection filters in its own query language".into());
        }
    };
    // A total order, so that the pages of one table agree. A relation with no key gets none.
    let identity = match dbedit::identity(driver.as_ref(), schema, relation).await {
        Ok(identity) => (identity.columns, identity.obstacle),
        Err(e) => (Vec::new(), Some(e.to_string())),
    };
    let Some(offset) = page_offset(spec.page, spec.page_size) else {
        return Loaded::Failed(format!("there is no page {}", spec.page));
    };
    let request = BrowseRequest {
        schema: schema.clone(),
        relation: relation.clone(),
        filter: Some(where_text.clone()).filter(|t| !t.trim().is_empty()),
        order: spec.order,
        keys: identity.0.clone(),
        limit: None,
        offset: None,
    };
    let read = browse::read_page(&conn, &request, spec.page_size, offset, |canceller| {
        let canceller: Arc<dyn CursorCancel> = Arc::from(canceller);
        if let Ok(mut cell) = cancel.lock() {
            *cell = Some(canceller.clone());
        }
        // Stored first, checked second: a Stop that came while there was no cursor to tell
        // moved the generation and found the cell empty, and this is where it is honoured.
        if !generation.is_current(number) {
            spawn_cancel(canceller);
        }
    })
    .await;
    match read {
        Ok(rows) => Loaded::Done(Box::new(Arrived {
            rows,
            page: spec.page,
            offset,
            where_text,
            columns,
            identity,
        })),
        // Only Stop and a newer load cancel a read, and both have moved the generation.
        Err(e) if e.is_cancelled() => Loaded::Stale,
        Err(e) => Loaded::Failed(e.to_string()),
    }
}

/// The order and the filter the bar asks for as it stands, or why its rows cannot be composed.
fn bar_asks(st: &State, conn: &Connection) -> Result<(Option<String>, FilterSpec), String> {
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
        let columns = st
            .columns
            .as_ref()
            .ok_or_else(|| "the columns are not known yet".to_string())?;
        FilterSpec::Rows(rules_of(&st.filter.rows, columns)?)
    };
    Ok((order, filter))
}

/// What `bar_asks` answered, as one text: two loads with the same text read pages of the same
/// rows in the same order.
fn ask_key(order: &Option<String>, filter: &FilterSpec) -> String {
    format!("{order:?} {filter:?}")
}

fn begin_load(shell: &Rc<Shell>, tab: TabId, tc: &Rc<TabContent>, what: Load) {
    let (conn, spec, number, cancel) = {
        let mut st = tc.st.borrow_mut();
        let (Some(conn), Some(target)) = (st.conn.clone(), st.target.clone()) else {
            return;
        };
        let (order, filter) = match bar_asks(&st, &conn) {
            Ok(asks) => asks,
            Err(message) => {
                st.error = Some(message);
                drop(st);
                push(shell);
                return;
            }
        };
        st.asking = Some(ask_key(&order, &filter));
        let need_columns = st.columns.is_none();
        st.phase = Phase::Loading;
        st.error = None;
        st.stopped = false;
        st.started = Some(Instant::now());
        let number = tc.generation.bump();
        let cancel = CancelCell::default();
        // Stopping moves the generation first, so the answer is dropped whatever it turns out
        // to be, and then tells the server if the read has a cursor yet. A read that has none
        // finds the generation moved when it gets one and cancels itself (`load`).
        let (generation, cell) = (tc.generation.clone(), cancel.clone());
        st.running = Some(RunningTask::new("Loading rows", move || {
            generation.bump();
            let canceller = cell.lock().ok().and_then(|c| c.clone());
            if let Some(canceller) = canceller {
                spawn_cancel(canceller);
            }
        }));
        (
            conn,
            LoadSpec {
                target,
                order,
                filter,
                need_columns,
                page: what.page,
                page_size: tc.page_size.get(),
            },
            number,
            cancel,
        )
    };
    push(shell);
    bridge::spawn(
        &shell.ui,
        load(conn, tc.generation.clone(), number, spec, cancel),
        move |_ui: AppWindow, result| with_shell(|shell| loaded(shell, tab, number, what, result)),
    );
}

fn loaded(shell: &Rc<Shell>, tab: TabId, number: u64, what: Load, result: Loaded) {
    let Some(tc) = shell.content.get(tab) else {
        return;
    };
    if !tc.generation.is_current(number) {
        return;
    }
    match result {
        Loaded::Stale => {}
        Loaded::Failed(message) => {
            {
                let mut st = tc.st.borrow_mut();
                st.phase = Phase::Idle;
                st.running = None;
                st.error = Some(message);
                // The page that failed is the one on screen now, with nothing in it: First and
                // Previous leave it, and a refresh asks for it again.
                st.page = what.page;
                st.asked = st.asking.take();
                st.more = false;
                st.arrived = false;
                st.restore_sel = None;
            }
            let session = shell.state.borrow().session_id(tab);
            if let Some(session) = session {
                crate::health::statement_failed(shell, session);
            }
            // Columns stay so that the filter bar can still be corrected.
            tc.model.reset(tc.model.schema());
            show_page_number(shell, tab, &tc);
            push(shell);
        }
        Loaded::Done(arrived) => {
            let Arrived {
                rows,
                page,
                offset,
                where_text,
                columns,
                identity,
            } = *arrived;
            let (millis, restore) = {
                let mut st = tc.st.borrow_mut();
                if let Some(columns) = columns.as_deref().or(st.columns.as_deref())
                    && !st.filter.named.is_empty()
                {
                    match rows_from_named(&st.filter.named, columns) {
                        Ok(rows) => st.filter.rows = rows,
                        // The browse ran with these rules; if the bar cannot show them, the
                        // Custom field shows what was applied instead.
                        Err(_) => st.filter.custom = where_text.clone(),
                    }
                    st.filter.named.clear();
                }
                tc.edit.borrow_mut().identity = Some(identity);
                st.statement = rows.statement.clone();
                // The Custom field shows what the condition rows composed, read-only.
                if !st.filter.rows.is_empty() {
                    st.filter.composed = where_text.clone();
                }
                st.where_text = where_text;
                if let Some(columns) = columns {
                    st.columns = Some(columns);
                }
                st.phase = Phase::Idle;
                st.running = None;
                st.page = page;
                st.offset = offset;
                st.asked = st.asking.take();
                st.more = rows.more;
                st.arrived = true;
                st.millis = st.started.map(|t| t.elapsed().as_millis());
                (st.millis, st.restore_sel.take())
            };
            let tail = tc
                .st
                .borrow()
                .conn
                .as_ref()
                .and_then(|c| invented_tail(c.scheme()));
            tc.model.set_invented_tail(tail);
            // The page replaces what was on screen in one step: the rows are all here.
            tc.model.reset(rows.schema);
            crate::editing::after_reset(&tc);
            for batch in rows.batches {
                tc.model.append(batch);
            }
            crate::editing::reapply(&tc, 0);
            if let Some(ui) = shell.ui.upgrade() {
                let selected = restore.filter(|(r, _)| *r < tc.model.rows());
                let g = ui.global::<ContentState>();
                g.set_sel_row(selected.map_or(-1, |(r, _)| r as i32));
                g.set_sel_col(selected.map_or(-1, |(_, c)| c as i32));
            }
            project_columns(&tc);
            project_filter(&tc);
            crate::fknav::request(shell, tab, &tc);
            if what.record && !rows.statement.is_empty() {
                crate::editor_ui::record(
                    shell,
                    tab,
                    &rows.statement,
                    crate::store::history::Origin::Browse,
                    millis.unwrap_or(0) as u64,
                    Some(tc.model.rows() as u64),
                    None,
                );
            }
            show_page_number(shell, tab, &tc);
            if what.from_top {
                tc.edit.borrow_mut().pending_scroll = None;
                // Only while the window's grid is this tab's Content: the Query view draws its
                // result in the same grid, and that one is not to move.
                if shell.content.shown.get() == Some(tab) {
                    crate::valuepane::reveal_row(shell, 0);
                }
            } else {
                crate::editing::restore_scroll(shell, tab, &tc);
            }
            push(shell);
        }
    }
}

/// Whether the tab's Content shows `schema.name`. A change made to that relation elsewhere in the
/// tab (a Structure sheet) is followed by a re-read of the page on screen.
pub(crate) fn shows(shell: &Rc<Shell>, tab: TabId, schema: &str, name: &str) -> bool {
    shell
        .content
        .get(tab)
        .and_then(|tc| tc.target())
        .is_some_and(|(s, r)| s == schema && r == name)
}

/// Reads the page on screen again with the same sort and filter (after a save, a commit or a
/// change to the table). The rows are replaced; staged edits that survive are drawn again.
pub(crate) fn rebrowse(shell: &Rc<Shell>, tab: TabId) {
    let Some(tc) = shell.content.get(tab) else {
        return;
    };
    if tc.st.borrow().target.is_none() {
        return;
    }
    let page = tc.st.borrow().page;
    invalidate_inflight(&tc);
    begin_load(
        shell,
        tab,
        &tc,
        Load {
            page,
            record: true,
            from_top: false,
        },
    );
}

// ---- the pager --------------------------------------------------------------------------------

/// Puts the page on screen back into the pager's field: after a page arrives, and after the
/// field held something that was not acted on (not a number, a refusal, a Stop).
fn show_page_number(shell: &Rc<Shell>, tab: TabId, tc: &TabContent) {
    if shell.content.shown.get() != Some(tab) {
        return;
    }
    if let Some(ui) = shell.ui.upgrade() {
        ui.global::<ContentState>()
            .set_page_text(tc.st.borrow().page.to_string().into());
    }
}

/// Which page a pager control asks for.
#[derive(Debug, Clone)]
pub(crate) enum PageMove {
    First,
    Previous,
    Next,
    /// The page field's text, as typed.
    Typed(String),
}

/// First, Previous, Next and the page field. A page that is not one — or the one on screen —
/// reads nothing, and the field goes back to saying where the grid is.
pub(crate) fn turn_page(shell: &Rc<Shell>, to: PageMove) {
    let tab = shell.state.borrow().tabs.active().id;
    let Some(tc) = shell.content.get(tab) else {
        return;
    };
    let wanted = {
        let st = tc.st.borrow();
        let page = match to {
            PageMove::First => Some(1),
            PageMove::Previous => st.page.checked_sub(1).filter(|p| *p >= 1),
            PageMove::Next => st.more.then(|| st.page + 1),
            PageMove::Typed(text) => typed_page(&text, tc.page_size.get()),
        };
        page.filter(|p| st.target.is_some() && *p != st.page)
    };
    // Staged edits belong to the rows on screen; another page would draw them against others.
    let Some(page) =
        wanted.filter(|_| !crate::editing::refuse_if_staged(shell, &tc, "changing page"))
    else {
        show_page_number(shell, tab, &tc);
        return;
    };
    invalidate_inflight(&tc);
    begin_load(
        shell,
        tab,
        &tc,
        Load {
            page,
            record: false,
            from_top: true,
        },
    );
}

fn close_size_menu(shell: &Rc<Shell>) {
    if let Some(ui) = shell.ui.upgrade() {
        ui.global::<ContentState>().set_size_menu_open(false);
    }
}

/// The page-size menu: this tab reads `size` rows a page from now on. The first row on screen
/// stays on screen.
fn choose_page_size(shell: &Rc<Shell>, size: u32) {
    close_size_menu(shell);
    let tab = shell.state.borrow().tabs.active().id;
    let Some(tc) = shell.content.get(tab) else {
        return;
    };
    let old = tc.page_size.get();
    if !PAGE_SIZES.contains(&size) || size == old {
        return;
    }
    if crate::editing::refuse_if_staged(shell, &tc, "changing page") {
        return;
    }
    tc.page_size.set(size);
    let shown = {
        let st = tc.st.borrow();
        st.target.is_some().then_some(st.page)
    };
    let Some(shown) = shown else {
        push(shell);
        return;
    };
    let page = page_after_resize(shown, old, size);
    // Where the row that was first on screen lands in its new page.
    let first_row = page_offset(shown, old).unwrap_or(0);
    let row_in_page = first_row - page_offset(page, size).unwrap_or(0);
    tc.edit.borrow_mut().pending_scroll = usize::try_from(row_in_page).ok();
    invalidate_inflight(&tc);
    begin_load(
        shell,
        tab,
        &tc,
        Load {
            page,
            record: false,
            from_top: false,
        },
    );
}

/// The menu's other action: the size this tab reads becomes the one a new tab starts with.
fn make_page_size_default(shell: &Rc<Shell>) {
    close_size_menu(shell);
    let tab = shell.state.borrow().tabs.active().id;
    let Some(tc) = shell.content.get(tab) else {
        return;
    };
    crate::settings_ui::set_content_page_size(shell, tc.page_size.get());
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
    begin_load(shell, tab, &tc, Load::FIRST);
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
    begin_load(shell, tab, &tc, Load::FIRST);
}

/// The Refresh button. The bar is applied as Return in it would be. While it still says what the
/// page on screen was read with, that page is read again (one that failed too: this is how it
/// is retried); a bar that was edited asks for other rows, which start at their first page.
fn refresh(shell: &Rc<Shell>) {
    let tab = shell.state.borrow().tabs.active().id;
    let Some(tc) = shell.content.get(tab) else {
        return;
    };
    let same = {
        let st = tc.st.borrow();
        match (&st.conn, &st.asked) {
            (Some(conn), Some(asked)) => {
                bar_asks(&st, conn).is_ok_and(|(order, filter)| ask_key(&order, &filter) == *asked)
            }
            _ => false,
        }
    };
    if !same {
        apply_filter(shell);
    } else if !crate::editing::refuse_if_staged(shell, &tc, "refreshing") {
        rebrowse(shell, tab);
    }
}

/// The Stop button. The read is told to stop and its answer is dropped: what was on screen
/// stays, and so does the page number.
fn stop(shell: &Rc<Shell>) {
    let tab = shell.state.borrow().tabs.active().id;
    let Some(tc) = shell.content.get(tab) else {
        return;
    };
    let task = {
        let mut st = tc.st.borrow_mut();
        let task = st.running.take();
        st.stopped = task.is_some();
        // Abandoned: nothing will come back to clear the phase.
        st.phase = Phase::Idle;
        task
    };
    if let Some(task) = task {
        task.stop();
    }
    show_page_number(shell, tab, &tc);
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
        // Another tab's page, and not a menu that was opened over the one before.
        g.set_page_text(tc.st.borrow().page.to_string().into());
        g.set_size_menu_open(false);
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
            // Stop with no page on screen leaves nothing to look at; say why it is empty.
            (None, true) if st.stopped && !st.arrived && st.phase == Phase::Idle => {
                "Stopped before the rows arrived.".into()
            }
            (None, true) if st.arrived && st.phase == Phase::Idle && tc.model.total_rows() == 0 => {
                // Past the end is not an empty table, and says which page it is that has nothing.
                if st.page > 1 {
                    format!("No rows on page {}", st.page)
                } else {
                    "No rows".into()
                }
            }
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
        if loaded && !not_a_table && st.error.is_none() && st.arrived {
            counts_line(&StatusInfo {
                rows: tc.model.rows(),
                offset: st.offset,
                more: st.more,
                millis: st.millis,
            })
        } else {
            String::new()
        }
        .into(),
    );
    g.set_footer_sql(footer_sql(&st.statement).into());
    // The footer is where the pager is, so it also stays under a page past the end and under a
    // page that failed: First and Previous are the way back from both.
    let drawn = st.arrived && !tc.model.schema().fields().is_empty();
    g.set_footer_visible(loaded && !not_a_table && (drawn || st.page > 1));
    g.set_page(i32::try_from(st.page).unwrap_or(i32::MAX));
    g.set_row_base(i32::try_from(st.offset).unwrap_or(i32::MAX));
    g.set_has_next(st.more);
    g.set_page_size(tc.page_size.get() as i32);
    g.set_default_page_size(shell.settings.borrow().content_page_size as i32);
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
        // Coming back opens the first page (the page is not part of the history), where a row
        // number of any other page would select some other row.
        selected: selected.filter(|_| st.page == 1),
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
        begin_load(shell, tab, tc, Load::FIRST);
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
    begin_load(shell, tab, &tc, Load::FIRST);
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
    g.set_page_sizes(ModelRc::from(Rc::new(VecModel::from(
        PAGE_SIZES.iter().map(|n| *n as i32).collect::<Vec<_>>(),
    ))));
    g.on_page_first({
        let shell = shell.clone();
        move || turn_page(&shell, PageMove::First)
    });
    g.on_page_previous({
        let shell = shell.clone();
        move || turn_page(&shell, PageMove::Previous)
    });
    g.on_page_next({
        let shell = shell.clone();
        move || turn_page(&shell, PageMove::Next)
    });
    g.on_page_jump({
        let shell = shell.clone();
        move |text| turn_page(&shell, PageMove::Typed(text.to_string()))
    });
    g.on_page_size_chosen({
        let shell = shell.clone();
        move |size| {
            if let Ok(size) = u32::try_from(size) {
                choose_page_size(&shell, size);
            }
        }
    });
    g.on_page_size_default({
        let shell = shell.clone();
        move || make_page_size_default(&shell)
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
    g.on_refresh({
        let shell = shell.clone();
        move || refresh(&shell)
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
            offset: None,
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
    fn a_page_starts_after_the_pages_before_it() {
        assert_eq!(page_offset(1, 50), Some(0));
        assert_eq!(page_offset(3, 50), Some(100));
        assert_eq!(page_offset(2, 1000), Some(1000));
        assert_eq!(page_offset(0, 50), None, "pages are counted from one");
        assert_eq!(
            page_offset(u64::MAX, 1000),
            None,
            "an offset that does not fit"
        );
    }

    /// The page field: a number is a page, and anything else is not acted on.
    #[test]
    fn the_page_field_takes_a_page_number_and_nothing_else() {
        assert_eq!(typed_page("3", 50), Some(3));
        assert_eq!(typed_page("  12 ", 50), Some(12));
        for not_a_page in [
            "",
            "0",
            "-1",
            "two",
            "1.5",
            "3 4",
            "99999999999999999999999",
        ] {
            assert_eq!(typed_page(not_a_page, 50), None, "{not_a_page:?}");
        }
    }

    /// Changing the page size keeps the first row on screen in the page that is read next.
    #[test]
    fn a_new_page_size_keeps_the_first_row_on_screen() {
        assert_eq!(page_after_resize(1, 50, 100), 1);
        assert_eq!(
            page_after_resize(3, 50, 100),
            2,
            "row 101 is on page 2 of 100"
        );
        assert_eq!(
            page_after_resize(2, 100, 50),
            3,
            "row 101 is on page 3 of 50"
        );
        assert_eq!(page_after_resize(2, 1000, 50), 21);
        assert_eq!(page_after_resize(4, 50, 1000), 1);
    }

    #[test]
    fn digits_are_grouped() {
        assert_eq!(group_digits(0), "0");
        assert_eq!(group_digits(999), "999");
        assert_eq!(group_digits(1000), "1,000");
        assert_eq!(group_digits(12345), "12,345");
        assert_eq!(group_digits(1_000_000), "1,000,000");
    }

    /// A count is only printed when it is the table's: on any other page the footer says which
    /// rows these are, so nobody reads "50 rows" as the size of a table of a million.
    #[test]
    fn the_counts_line_counts_a_whole_table_and_names_the_rows_of_a_page() {
        let whole = StatusInfo {
            rows: 37,
            millis: Some(12),
            ..StatusInfo::default()
        };
        assert_eq!(counts_line(&whole), "37 rows · 12 ms");
        let first_of_many = StatusInfo {
            rows: 50,
            more: true,
            ..whole.clone()
        };
        assert_eq!(counts_line(&first_of_many), "Rows 1–50 · 12 ms");
        let second = StatusInfo {
            offset: 50,
            ..first_of_many.clone()
        };
        assert_eq!(counts_line(&second), "Rows 51–100 · 12 ms");
        let last = StatusInfo {
            rows: 20,
            offset: 100,
            more: false,
            ..first_of_many.clone()
        };
        assert_eq!(counts_line(&last), "Rows 101–120 · 12 ms");
        let far = StatusInfo {
            rows: 1000,
            offset: 12_000,
            more: true,
            millis: Some(87),
        };
        assert_eq!(counts_line(&far), "Rows 12,001–13,000 · 87 ms");
        let past_the_end = StatusInfo {
            rows: 0,
            offset: 400,
            ..whole.clone()
        };
        assert_eq!(counts_line(&past_the_end), "0 rows · 12 ms");
    }

    /// `1 rows` read as a typo in every footer that printed a single row.
    #[test]
    fn one_row_is_singular_wherever_a_count_meets_its_noun() {
        let one = StatusInfo {
            rows: 1,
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
