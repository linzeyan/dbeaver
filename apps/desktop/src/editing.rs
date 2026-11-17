//! Row editing, transactions and the questions they ask (Phase 12).
//!
//! Edits are staged, never written as they are typed: the grid draws them over the rows as
//! read (`GridModel`'s overlay) and `state::edits::StagedChanges` holds them as data. Save
//! turns them into statements with `dbengine::ops::edit::statements`, runs each through
//! `driver().query` on the connection's lane after `Session::before_statement`, stops at the
//! first error and keeps what did not run staged.
//!
//! What `Driver::write_rows` does (read from its doc comment in `crates/conn/src/lib.rs`): it
//! **returns** the statements it would run and sends nothing; they are executed through
//! `query` like every other statement. So there is one execution path for every driver.
//!
//! State lives per tab in `TabContent::edit` ([`EditState`]); what is shared by the window
//! (the notice line, the preview, the one open question) lives in [`Controller`].

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use dbconn::RelationKind;
use dbengine::Connection;
use dbengine::ops::edit as edit_ops;
use dbsql::Danger;
use slint::{ComponentHandle, SharedString};

use crate::app::{AppWindow, AskUi, ContentState, EditUi, Shell, TxUi};
use crate::bridge;
use crate::connect_ui::with_shell;
use crate::content::{self, TabContent};
use crate::state::edits::{RowKey, StagedChanges};
use crate::state::navigator::SelectedObject;
use crate::state::safety;
use crate::state::{SessionId, TabId, ViewTab};
use crate::store::history::Origin;

/// `GridMetrics.row-height` in grid.slint.
pub(crate) const ROW_HEIGHT: f32 = 24.0;

// ---- per-tab state ----------------------------------------------------------------------------

/// The cell the inline editor is open on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditorCell {
    pub row: usize,
    pub col: usize,
    /// What the field started with. Committing it unchanged stages nothing, so that opening a
    /// NULL cell and pressing Return does not turn it into an empty string.
    pub initial: String,
}

#[derive(Default)]
pub struct EditState {
    /// The identity columns of the relation, or the sentence saying why there are none.
    /// `None` until a browse has asked.
    pub identity: Option<(Vec<String>, Option<String>)>,
    /// Positions of the identity columns in the grid's columns.
    pub key_idx: Vec<usize>,
    pub staged: Option<StagedChanges>,
    pub editor: Option<EditorCell>,
    /// The row index to scroll back to once a re-browse has loaded that far.
    pub pending_scroll: Option<usize>,
    /// A Save is running: nothing else may be staged meanwhile.
    pub saving: bool,
}

impl EditState {
    fn staged_count(&self) -> usize {
        self.staged.as_ref().map_or(0, |s| s.item_count())
    }
}

// ---- window-wide state ------------------------------------------------------------------------

/// What happens after a tab's edits or transaction have been dealt with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Then {
    /// Close this tab.
    CloseTab,
    /// Disconnect this session, closing every tab on it: the staged edits of each tab are
    /// asked about first, then the open transaction.
    Disconnect(SessionId),
}

enum Ask {
    /// A production connection's Save: shows the count and the danger class.
    ProductionSave {
        tab: TabId,
        statements: Vec<String>,
        then: Option<Then>,
    },
    /// Closing with staged edits: Save / Discard / Cancel.
    Staged { tab: TabId, then: Then },
    /// Disconnecting a session with an open transaction: Commit / Rollback / Cancel. The
    /// transaction is the session's, so closing a tab never asks it (the connection outlives its
    /// tabs); only the end of the connection does.
    ///
    /// `rebind` is the Query tab that is leaving the session for another (L2c, D7): the answer
    /// ends the transaction and then completes that move instead of disconnecting.
    Transaction {
        session: SessionId,
        rebind: Option<(TabId, crate::query_target::Target)>,
    },
    /// Quitting (window close, File ▸ Quit) while tabs hold edits or transactions: one question
    /// naming every such tab. Discard All and Quit / Cancel.
    Quit { lines: Vec<String> },
    /// Closing the Form tab in front while its form has edits that are not saved: Save / Don't
    /// Save / Cancel. `quit` is the window closing, which carries on to its own questions after.
    Form { tab: TabId, quit: bool },
    /// Save with rows staged for deletion, when the Confirm deletions setting is on.
    Deletions {
        tab: TabId,
        rows: usize,
        on: String,
        then: Option<Then>,
    },
}

#[derive(Default)]
pub struct Controller {
    notice: RefCell<(String, bool)>,
    preview: RefCell<Option<String>>,
    ask: RefCell<Option<Ask>>,
}

pub(crate) fn say(shell: &Rc<Shell>, message: impl Into<String>, error: bool) {
    *shell.editing.notice.borrow_mut() = (message.into(), error);
    content::push(shell);
}

// ---- rules ------------------------------------------------------------------------------------

fn context(shell: &Rc<Shell>, tab: TabId) -> Option<(Arc<Connection>, Rc<TabContent>)> {
    let conn = {
        let state = shell.state.borrow();
        state.session_of(tab)?.conn.clone()?
    };
    Some((conn, shell.content.get(tab)?))
}

fn is_table(kind: RelationKind) -> bool {
    matches!(kind, RelationKind::Table | RelationKind::PartitionedTable)
}

/// The sentence for why this tab's grid cannot be edited, or `Ok` when it can.
pub(crate) fn edit_refusal(shell: &Rc<Shell>, tab: TabId) -> Result<(), String> {
    let (conn, selected, view) = {
        let state = shell.state.borrow();
        let (Some(t), Some(session)) = (state.tabs.get(tab), state.session_of(tab)) else {
            return Err("this tab is gone".into());
        };
        safety::guard_write(session)?;
        (session.conn.clone(), t.selected.clone(), t.view)
    };
    if view != ViewTab::Content {
        return Err(
            "Rows can only be edited in the Content tab of a table; query results are read-only"
                .into(),
        );
    }
    match selected {
        Some(SelectedObject::Relation { kind, name, .. }) if !is_table(kind) => {
            return Err(format!(
                "{name} is not a table ({kind:?}); only tables can be edited"
            ));
        }
        Some(SelectedObject::Relation { .. }) => {}
        Some(_) => return Err("Routines and sequences have no rows to edit".into()),
        None => return Err("Select a table to edit its rows".into()),
    }
    let Some(conn) = conn else {
        return Err("This tab is not connected".into());
    };
    if !conn.surface().edits_rows {
        return Err("This connection cannot write rows".into());
    }
    let Some(tc) = shell.content.get(tab) else {
        return Err("The rows are still loading".into());
    };
    let e = tc.edit.borrow();
    match &e.identity {
        None => Err("The rows are still loading".into()),
        Some((_, Some(obstacle))) => Err(obstacle.clone()),
        Some((cols, None)) if cols.is_empty() => {
            Err("This table has nothing that names one row, so it cannot be edited".into())
        }
        Some(_) if e.staged.is_none() => Err("The rows are still loading".into()),
        Some(_) => Ok(()),
    }
}

/// Sorting and filtering re-read the table; staged edits would be drawn against other rows.
pub(crate) fn refuse_if_staged(shell: &Rc<Shell>, tc: &Rc<TabContent>, what: &str) -> bool {
    let n = tc.edit.borrow().staged_count();
    if n == 0 {
        return false;
    }
    say(
        shell,
        format!("Save or discard the staged changes before {what}"),
        true,
    );
    true
}

/// Why the active tab may not switch to another table, if it may not.
pub(crate) fn selection_refusal(shell: &Rc<Shell>) -> Option<String> {
    let tab = shell.state.borrow().tabs.active().id;
    let tc = shell.content.get(tab)?;
    let loss = tc
        .edit
        .borrow()
        .staged
        .as_ref()
        .filter(|s| !s.is_empty())?
        .loss_sentence();
    Some(format!("Save or discard the staged changes first: {loss}"))
}

// ---- model hooks (called from content.rs) -----------------------------------------------------

/// A browse has opened and the grid has its columns: (re)build what editing needs. Staged
/// changes of the same table are kept and drawn again.
pub(crate) fn after_reset(tc: &Rc<TabContent>) {
    let names: Vec<String> = tc
        .model()
        .schema()
        .fields()
        .iter()
        .map(|f| f.name().to_string())
        .collect();
    let target = tc.target();
    let mut e = tc.edit.borrow_mut();
    e.editor = None;
    let (Some((keys, None)), Some((schema, relation))) = (e.identity.clone(), target) else {
        e.staged = None;
        e.key_idx.clear();
        return;
    };
    let idx: Option<Vec<usize>> = keys
        .iter()
        .map(|k| names.iter().position(|n| n == k))
        .collect();
    let Some(idx) = idx.filter(|i| !i.is_empty()) else {
        e.staged = None;
        e.key_idx.clear();
        return;
    };
    e.key_idx = idx;
    let keep = e
        .staged
        .as_ref()
        .is_some_and(|s| s.schema == schema && s.relation == relation && s.columns == names);
    if !keep {
        e.staged = Some(StagedChanges::new(&schema, &relation, keys, names));
    }
    let inserts = e
        .staged
        .as_ref()
        .map(|s| s.inserts.clone())
        .unwrap_or_default();
    drop(e);
    if !inserts.is_empty() {
        tc.model().set_inserts(inserts);
    }
}

/// Rows `from..` have just arrived: draw the staged edits that belong to them.
pub(crate) fn reapply(tc: &Rc<TabContent>, from: usize) {
    {
        let e = tc.edit.borrow();
        match &e.staged {
            Some(s) if !s.updates.is_empty() || !s.deletes.is_empty() => {}
            _ => return,
        }
    }
    for row in from..tc.model().rows() {
        let Ok(key) = key_of(tc, row) else { continue };
        let e = tc.edit.borrow();
        let Some(s) = e.staged.as_ref() else { return };
        if let Some(cells) = s.updates.get(&key) {
            for (column, value) in cells {
                if let Some(c) = s.columns.iter().position(|n| n == column) {
                    tc.model().set_staged_cell(row, c, Some(value.clone()));
                }
            }
        }
        if s.deletes.contains(&key) {
            tc.model().set_deleted(row, true);
        }
    }
}

/// After a page: scroll back to where the user was before a re-browse, once it has loaded that far.
pub(crate) fn restore_scroll(shell: &Rc<Shell>, tab: TabId, tc: &Rc<TabContent>) {
    let Some(row) = tc.edit.borrow().pending_scroll else {
        return;
    };
    let loaded = tc.model().rows();
    if loaded <= row + 40 && content::can_fetch_more(tc) {
        content::request_fetch(shell, tab, tc);
        return;
    }
    tc.edit.borrow_mut().pending_scroll = None;
    if shell.state.borrow().tabs.active().id != tab {
        return;
    }
    let Some(ui) = shell.ui.upgrade() else { return };
    let g = ui.global::<ContentState>();
    let mut y = -(row.min(loaded.saturating_sub(1)) as f32 * ROW_HEIGHT);
    // `changed` on the grid's `wanted-y` only fires for a different value.
    if g.get_scroll_y() == y {
        y -= 0.5;
    }
    g.set_scroll_y(y);
}

/// Re-reads the table, to land at about the row the user is looking at.
fn rebrowse_keeping_place(shell: &Rc<Shell>, tab: TabId) {
    let Some(tc) = shell.content.get(tab) else {
        return;
    };
    let row = shell
        .ui
        .upgrade()
        .map(|ui| (-ui.global::<ContentState>().get_viewport_y() / ROW_HEIGHT).max(0.0) as usize)
        .unwrap_or(0);
    tc.edit.borrow_mut().pending_scroll = Some(row);
    content::rebrowse(shell, tab);
}

fn key_of(tc: &Rc<TabContent>, row: usize) -> Result<RowKey, String> {
    let idx = tc.edit.borrow().key_idx.clone();
    idx.iter()
        .map(|c| tc.model().raw_cell(row, *c))
        .collect::<Result<RowKey, String>>()
        .map_err(|e| format!("this row cannot be named for an edit: {e}"))
}

fn sync_count(shell: &Rc<Shell>, tab: TabId, tc: &Rc<TabContent>) {
    let n = tc.edit.borrow().staged_count();
    if let Some(t) = shell.state.borrow_mut().tabs.get_mut(tab) {
        t.staged_edits = n;
    }
}

// ---- staging ----------------------------------------------------------------------------------

fn active(shell: &Rc<Shell>) -> TabId {
    shell.state.borrow().tabs.active().id
}

fn guard_edit(shell: &Rc<Shell>, tab: TabId) -> Option<Rc<TabContent>> {
    if let Err(message) = edit_refusal(shell, tab) {
        say(shell, message, true);
        return None;
    }
    let tc = shell.content.get(tab)?;
    if tc.edit.borrow().saving {
        say(shell, "A save is running; wait for it to finish", true);
        return None;
    }
    Some(tc)
}

fn begin_edit(shell: &Rc<Shell>, row: i32, col: i32) {
    let tab = active(shell);
    let (Some(tc), Ok(row), Ok(col)) = (
        guard_edit(shell, tab),
        usize::try_from(row),
        usize::try_from(col),
    ) else {
        return;
    };
    match start_editor(&tc, row, col) {
        Ok(()) => content::push(shell),
        Err(message) => say(shell, message, true),
    }
}

fn start_editor(tc: &Rc<TabContent>, row: usize, col: usize) -> Result<(), String> {
    check_row_editable(tc, row)?;
    let text = tc.model().current_cell(row, col)?;
    tc.edit.borrow_mut().editor = Some(EditorCell {
        row,
        col,
        initial: text.unwrap_or_default(),
    });
    Ok(())
}

fn check_row_editable(tc: &Rc<TabContent>, row: usize) -> Result<(), String> {
    if row >= tc.model().total_rows() {
        return Err("that row is no longer there".into());
    }
    if row < tc.model().rows() && tc.model().is_deleted(row) {
        return Err(crate::state::edits::DELETED_ROW.into());
    }
    Ok(())
}

/// Puts `value` in a cell of the grid, staged.
fn apply_value(
    tc: &Rc<TabContent>,
    row: usize,
    col: usize,
    value: Option<String>,
) -> Result<(), String> {
    check_row_editable(tc, row)?;
    let base = tc.model().rows();
    if row >= base {
        let mut e = tc.edit.borrow_mut();
        let s = e.staged.as_mut().ok_or("the rows are still loading")?;
        s.set_insert_cell(row - base, col, value.clone())?;
        drop(e);
        tc.model().set_insert_cell(row, col, value);
        return Ok(());
    }
    let key = key_of(tc, row)?;
    let original = tc.model().raw_cell(row, col)?;
    let mut e = tc.edit.borrow_mut();
    let s = e.staged.as_mut().ok_or("the rows are still loading")?;
    let column = s.columns.get(col).cloned().ok_or("no such column")?;
    s.set_cell(&key, &column, &original, value)?;
    let now = s.staged_cell(&key, &column).cloned();
    drop(e);
    tc.model().set_staged_cell(row, col, now);
    Ok(())
}

fn commit_edit(shell: &Rc<Shell>, text: &str, then_next: bool) {
    let tab = active(shell);
    let Some(tc) = shell.content.get(tab) else {
        return;
    };
    let Some(cell) = tc.edit.borrow_mut().editor.take() else {
        return;
    };
    let outcome = if text == cell.initial {
        Ok(())
    } else {
        apply_value(&tc, cell.row, cell.col, Some(text.to_string()))
    };
    let mut refusal = outcome.err();
    if refusal.is_none() && then_next {
        let columns = tc.model().schema().fields().len();
        // Tab moves right and does not wrap.
        if cell.col + 1 < columns {
            if let Err(message) = start_editor(&tc, cell.row, cell.col + 1) {
                refusal = Some(message);
            } else if let Some(ui) = shell.ui.upgrade() {
                let g = ui.global::<ContentState>();
                g.set_sel_row(cell.row as i32);
                g.set_sel_col(cell.col as i32 + 1);
            }
        }
    }
    sync_count(shell, tab, &tc);
    match refusal {
        Some(message) => say(shell, message, true),
        None => content::push(shell),
    }
}

fn cancel_edit(shell: &Rc<Shell>) {
    if let Some(tc) = shell.content.get(active(shell)) {
        tc.edit.borrow_mut().editor = None;
    }
    content::push(shell);
}

fn set_null(shell: &Rc<Shell>, row: i32, col: i32) {
    let tab = active(shell);
    let (Some(tc), Ok(row), Ok(col)) = (
        guard_edit(shell, tab),
        usize::try_from(row),
        usize::try_from(col),
    ) else {
        return;
    };
    tc.edit.borrow_mut().editor = None;
    let result = tc
        .model()
        .current_cell(row, col)
        .and_then(|_| apply_value(&tc, row, col, None));
    sync_count(shell, tab, &tc);
    match result {
        Ok(()) => content::push(shell),
        Err(message) => say(shell, message, true),
    }
}

fn add_row(shell: &Rc<Shell>) {
    let tab = active(shell);
    let Some(tc) = guard_edit(shell, tab) else {
        return;
    };
    let columns = tc.model().schema().fields().len();
    let at = {
        let mut e = tc.edit.borrow_mut();
        let Some(s) = e.staged.as_mut() else { return };
        s.add_row();
        tc.model().push_insert(vec![None; columns])
    };
    select_row(shell, at);
    sync_count(shell, tab, &tc);
    content::push(shell);
}

fn duplicate_row(shell: &Rc<Shell>, row: i32) {
    let tab = active(shell);
    let (Some(tc), Ok(row)) = (guard_edit(shell, tab), usize::try_from(row)) else {
        return;
    };
    let copied = check_row_editable(&tc, row).and_then(|()| {
        (0..tc.model().schema().fields().len())
            .map(|c| tc.model().current_cell(row, c))
            .collect::<Result<Vec<_>, String>>()
            .map_err(|e| format!("this row cannot be duplicated: {e}"))
    });
    match copied {
        Ok(values) => {
            let at = {
                let mut e = tc.edit.borrow_mut();
                let Some(s) = e.staged.as_mut() else { return };
                s.duplicate_row(values.clone());
                tc.model().push_insert(values)
            };
            select_row(shell, at);
            sync_count(shell, tab, &tc);
            content::push(shell);
        }
        Err(message) => say(shell, message, true),
    }
}

fn select_row(shell: &Rc<Shell>, row: usize) {
    if let Some(ui) = shell.ui.upgrade() {
        let g = ui.global::<ContentState>();
        g.set_sel_row(row as i32);
        if g.get_sel_col() < 0 {
            g.set_sel_col(0);
        }
    }
}

fn delete_row(shell: &Rc<Shell>, row: i32) {
    let tab = active(shell);
    let (Some(tc), Ok(row)) = (guard_edit(shell, tab), usize::try_from(row)) else {
        return;
    };
    let result = check_row_editable(&tc, row).and_then(|()| {
        let base = tc.model().rows();
        if row >= base {
            if let Some(s) = tc.edit.borrow_mut().staged.as_mut() {
                s.remove_insert(row - base);
            }
            tc.model().remove_insert(row);
            return Ok(());
        }
        let key = key_of(&tc, row)?;
        if let Some(s) = tc.edit.borrow_mut().staged.as_mut() {
            s.delete_row(&key);
        }
        tc.model().set_deleted(row, true);
        Ok(())
    });
    sync_count(shell, tab, &tc);
    match result {
        Ok(()) => content::push(shell),
        Err(message) => say(shell, message, true),
    }
}

fn restore_row(shell: &Rc<Shell>, row: i32) {
    let tab = active(shell);
    let (Some(tc), Ok(row)) = (guard_edit(shell, tab), usize::try_from(row)) else {
        return;
    };
    if row < tc.model().rows()
        && tc.model().is_deleted(row)
        && let Ok(key) = key_of(&tc, row)
    {
        if let Some(s) = tc.edit.borrow_mut().staged.as_mut() {
            s.undelete_row(&key);
        }
        tc.model().set_deleted(row, false);
    }
    sync_count(shell, tab, &tc);
    content::push(shell);
}

fn discard_staged(shell: &Rc<Shell>, tab: TabId) {
    let Some(tc) = shell.content.get(tab) else {
        return;
    };
    if let Some(s) = tc.edit.borrow_mut().staged.as_mut() {
        s.clear();
    }
    tc.edit.borrow_mut().editor = None;
    tc.model().clear_overlay();
    sync_count(shell, tab, &tc);
}

// ---- save -------------------------------------------------------------------------------------

struct Executed {
    statement: String,
    millis: u64,
    rows: Option<u64>,
}

struct Ran {
    done: Vec<Executed>,
    failed: Option<(String, String)>,
}

/// Writes the statements for `edits`, under the lane.
async fn generate(conn: Arc<Connection>, edits: dbconn::RowEdits) -> Result<Vec<String>, String> {
    let _lane = conn.lane().await;
    edit_ops::statements(&conn, &edits)
        .await
        .map_err(|e| e.to_string())
}

/// Runs the statements in order and stops at the first error. The session's `before_statement`
/// first: in manual-commit mode that is where the transaction begins.
async fn run_statements(conn: Arc<Connection>, statements: Vec<String>) -> Ran {
    let _lane = conn.lane().await;
    let mut ran = Ran {
        done: Vec::new(),
        failed: None,
    };
    if let Err(e) = conn
        .session()
        .before_statement(conn.driver().as_ref())
        .await
    {
        ran.failed = Some(("(begin transaction)".into(), e.to_string()));
        return ran;
    }
    for statement in statements {
        let started = Instant::now();
        let result = async {
            let mut stream = conn.driver().query(&statement, 1024).await?;
            while stream.next_batch().await?.is_some() {}
            Ok::<_, dbconn::DbError>(stream.rows_affected())
        }
        .await;
        match result {
            Ok(rows) => ran.done.push(Executed {
                statement,
                millis: started.elapsed().as_millis() as u64,
                rows,
            }),
            Err(e) => {
                ran.failed = Some((statement, e.to_string()));
                break;
            }
        }
    }
    ran
}

fn danger_of(conn: &Connection, statements: &[String]) -> Danger {
    match conn.dialect() {
        Some(dialect) => statements
            .iter()
            .map(|s| dbsql::danger(s, dialect))
            .max()
            .unwrap_or(Danger::Safe),
        // MongoDB and Redis write their own statements; a row write is a modification.
        None => Danger::Modify,
    }
}

/// The Save button. `then`: what to do once it has gone through (closing a tab).
fn save(shell: &Rc<Shell>, tab: TabId, then: Option<Then>) {
    if let Err(message) = safety_check(shell, tab) {
        say(shell, message, true);
        return;
    }
    let deleting = shell.content.get(tab).map_or(0, |tc| {
        tc.edit
            .borrow()
            .staged
            .as_ref()
            .map_or(0, |s| s.deletes.len())
    });
    if deleting > 0 && shell.settings.borrow().confirm_deletions {
        let on = shell
            .content
            .get(tab)
            .and_then(|tc| {
                tc.edit.borrow().staged.as_ref().map(|s| {
                    if s.schema.is_empty() {
                        s.relation.clone()
                    } else {
                        format!("{}.{}", s.schema, s.relation)
                    }
                })
            })
            .unwrap_or_default();
        *shell.editing.ask.borrow_mut() = Some(Ask::Deletions {
            tab,
            rows: deleting,
            on,
            then,
        });
        content::push(shell);
        return;
    }
    save_now(shell, tab, then);
}

/// Save, once any question about deletions has been answered.
fn save_now(shell: &Rc<Shell>, tab: TabId, then: Option<Then>) {
    if let Err(message) = safety_check(shell, tab) {
        say(shell, message, true);
        return;
    }
    let Some((conn, tc)) = context(shell, tab) else {
        return;
    };
    let edits = {
        let mut e = tc.edit.borrow_mut();
        let Some(s) = e.staged.as_ref().filter(|s| !s.is_empty()) else {
            return;
        };
        let edits = s.to_row_edits();
        e.editor = None;
        e.saving = true;
        edits
    };
    content::push(shell);
    bridge::spawn(
        &shell.ui,
        generate(conn, edits),
        move |_ui: AppWindow, result| {
            with_shell(|shell| generated_for_save(shell, tab, then, result))
        },
    );
}

fn safety_check(shell: &Rc<Shell>, tab: TabId) -> Result<(), String> {
    let state = shell.state.borrow();
    match state.session_of(tab) {
        Some(t) => safety::guard_write(t),
        None => Err("this tab is gone".into()),
    }
}

fn generated_for_save(
    shell: &Rc<Shell>,
    tab: TabId,
    then: Option<Then>,
    result: Result<Vec<String>, String>,
) {
    let Some((conn, tc)) = context(shell, tab) else {
        return;
    };
    let statements = match result {
        Ok(s) => s,
        Err(message) => {
            tc.edit.borrow_mut().saving = false;
            say(shell, message, true);
            return;
        }
    };
    let production = shell
        .state
        .borrow()
        .session_of(tab)
        .map(|t| t.safety)
        .unwrap_or_default();
    let danger = danger_of(&conn, &statements);
    if safety::confirm_save(&production, statements.len(), danger).is_some() {
        *shell.editing.ask.borrow_mut() = Some(Ask::ProductionSave {
            tab,
            statements,
            then,
        });
        content::push(shell);
        return;
    }
    run_save(shell, tab, statements, then);
}

fn run_save(shell: &Rc<Shell>, tab: TabId, statements: Vec<String>, then: Option<Then>) {
    let Some((conn, tc)) = context(shell, tab) else {
        return;
    };
    tc.edit.borrow_mut().saving = true;
    let total = statements.len();
    bridge::spawn(
        &shell.ui,
        run_statements(conn, statements),
        move |_ui: AppWindow, ran| with_shell(|shell| saved(shell, tab, then, total, ran)),
    );
}

fn saved(shell: &Rc<Shell>, tab: TabId, then: Option<Then>, total: usize, ran: Ran) {
    let Some(tc) = shell.content.get(tab) else {
        return;
    };
    for ex in &ran.done {
        crate::editor_ui::record(
            shell,
            tab,
            &ex.statement,
            Origin::Edit,
            ex.millis,
            ex.rows,
            None,
        );
    }
    if let Some((statement, message)) = &ran.failed {
        crate::editor_ui::record(
            shell,
            tab,
            statement,
            Origin::Edit,
            0,
            None,
            Some(message.clone()),
        );
    }
    tc.edit.borrow_mut().saving = false;
    match ran.failed {
        None => {
            if let Some(s) = tc.edit.borrow_mut().staged.as_mut() {
                s.clear();
            }
            sync_count(shell, tab, &tc);
            say(
                shell,
                format!(
                    "Saved {total} statement{}",
                    if total == 1 { "" } else { "s" }
                ),
                false,
            );
            match then {
                Some(then) => continue_close(shell, tab, then),
                None => rebrowse_keeping_place(shell, tab),
            }
        }
        Some((statement, message)) => {
            let done = ran.done.len();
            let mut e = tc.edit.borrow_mut();
            let kept = match e.staged.as_mut() {
                // One statement per staged change, in the order `to_row_edits` lists them: what
                // ran can be taken off. A driver that writes another number keeps everything.
                Some(s) if s.item_count() == total => {
                    s.drop_first(done);
                    "the rest stay staged"
                }
                _ => "the staged changes are kept",
            };
            drop(e);
            sync_count(shell, tab, &tc);
            let ran_note = if done > 0 {
                format!("{done} of {total} statements ran; ")
            } else {
                String::new()
            };
            say(
                shell,
                format!("{ran_note}stopped at: {statement} — {message} ({kept})"),
                true,
            );
            let session = shell.state.borrow().session_id(tab);
            if let Some(session) = session {
                crate::health::statement_failed(shell, session);
            }
            if done > 0 {
                rebrowse_keeping_place(shell, tab);
            }
        }
    }
}

fn preview(shell: &Rc<Shell>) {
    let tab = active(shell);
    let Some((conn, tc)) = context(shell, tab) else {
        return;
    };
    let edits = match tc.edit.borrow().staged.as_ref().filter(|s| !s.is_empty()) {
        Some(s) => s.to_row_edits(),
        None => return,
    };
    bridge::spawn(
        &shell.ui,
        generate(conn, edits),
        move |_ui: AppWindow, result| {
            with_shell(|shell| match result {
                Ok(statements) => {
                    let text = statements
                        .iter()
                        .map(|s| format!("{s};"))
                        .collect::<Vec<_>>()
                        .join("\n");
                    *shell.editing.preview.borrow_mut() = Some(text);
                    content::push(shell);
                }
                Err(message) => say(shell, message, true),
            })
        },
    );
}

// ---- transactions -----------------------------------------------------------------------------

fn set_manual(shell: &Rc<Shell>, manual: bool) {
    let conn = shell.state.borrow().active_session().conn.clone();
    let Some(conn) = conn else { return };
    match conn
        .session()
        .set_autocommit(conn.driver().as_ref(), !manual)
    {
        Ok(()) => content::push(shell),
        Err(e) => say(shell, e.to_string(), true),
    }
}

async fn end_transaction(conn: Arc<Connection>, commit: bool) -> Result<(), String> {
    let _lane = conn.lane().await;
    let driver = conn.driver().clone();
    let result = if commit {
        conn.session().commit(driver.as_ref()).await
    } else {
        conn.session().rollback(driver.as_ref()).await
    };
    result.map_err(|e| e.to_string())
}

fn end_tx(shell: &Rc<Shell>, tab: TabId, commit: bool) {
    let conn = {
        let state = shell.state.borrow();
        state.session_of(tab).and_then(|t| t.conn.clone())
    };
    let Some(conn) = conn else { return };
    bridge::spawn(
        &shell.ui,
        end_transaction(conn, commit),
        move |_ui: AppWindow, result| {
            with_shell(|shell| match result {
                Ok(()) => {
                    say(
                        shell,
                        if commit { "Committed" } else { "Rolled back" },
                        false,
                    );
                    rebrowse_keeping_place(shell, tab);
                }
                Err(message) => say(shell, message, true),
            })
        },
    );
}

fn tx_open(shell: &Rc<Shell>, tab: TabId) -> bool {
    let state = shell.state.borrow();
    state
        .session_of(tab)
        .and_then(|t| t.conn.as_ref())
        .is_some_and(|c| c.session().state(c.driver().as_ref()).open)
}

// ---- closing ----------------------------------------------------------------------------------

fn staged_in(shell: &Rc<Shell>, tab: TabId) -> usize {
    shell
        .content
        .get(tab)
        .map_or(0, |tc| tc.edit.borrow().staged_count())
}

/// The Form tab in front, when its form holds edits that are not saved. Only the one in front can
/// be known: the form page holds a single draft, and a tab behind another keeps only the draft
/// (see `session_ui::sync_form`), not what it was compared with.
fn dirty_form(shell: &Rc<Shell>) -> Option<TabId> {
    let state = shell.state.borrow();
    if state.tabs.is_empty() {
        return None;
    }
    let t = state.tabs.active();
    (t.kind == crate::state::TabKind::Form && shell.page.borrow().dirty()).then_some(t.id)
}

/// The tab strip's ✕ and File ▸ Close Tab: asks first when something would be lost.
pub(crate) fn request_close_tab(shell: &Rc<Shell>, tab: TabId) {
    continue_close(shell, tab, Then::CloseTab);
}

/// Asks about the next thing `tab` would lose; closes (or moves on to the next tab) when it
/// has nothing left.
fn continue_close(shell: &Rc<Shell>, tab: TabId, then: Then) {
    if let Then::Disconnect(session) = then {
        continue_disconnect(shell, session);
        return;
    }
    if dirty_form(shell) == Some(tab) {
        *shell.editing.ask.borrow_mut() = Some(Ask::Form { tab, quit: false });
        content::push(shell);
    } else if staged_in(shell, tab) > 0 {
        *shell.editing.ask.borrow_mut() = Some(Ask::Staged { tab, then });
        content::push(shell);
    } else {
        shell.update(|s| {
            s.close_tab(tab);
        });
    }
}

/// The sidebar's Disconnect: asks about every tab's staged edits, then the open transaction, then
/// closes the session and its tabs (no "disconnected tab" state: reopen from the tree).
pub(crate) fn request_disconnect(shell: &Rc<Shell>, session: SessionId) {
    continue_disconnect(shell, session);
}

fn continue_disconnect(shell: &Rc<Shell>, session: SessionId) {
    let staged_tab = {
        let state = shell.state.borrow();
        state
            .tabs
            .iter()
            .filter(|t| t.session == session)
            .map(|t| t.id)
            .find(|t| staged_in(shell, *t) > 0)
    };
    if let Some(tab) = staged_tab {
        *shell.editing.ask.borrow_mut() = Some(Ask::Staged {
            tab,
            then: Then::Disconnect(session),
        });
        content::push(shell);
        return;
    }
    let tx = shell
        .state
        .borrow()
        .sessions
        .get(session)
        .is_some_and(|s| s.tx_open());
    if tx {
        *shell.editing.ask.borrow_mut() = Some(Ask::Transaction {
            session,
            rebind: None,
        });
        content::push(shell);
        return;
    }
    crate::sidebar::disconnected(shell, session);
    shell.update(|s| s.close_session(session));
}

/// A Query tab is leaving `session`, its last tab, while a transaction is open on it: the same
/// question Disconnect asks. Cancel keeps the binding.
pub(crate) fn ask_rebind_transaction(
    shell: &Rc<Shell>,
    session: SessionId,
    tab: TabId,
    target: crate::query_target::Target,
) {
    *shell.editing.ask.borrow_mut() = Some(Ask::Transaction {
        session,
        rebind: Some((tab, target)),
    });
    content::push(shell);
}

fn end_session_tx(
    shell: &Rc<Shell>,
    session: SessionId,
    commit: bool,
    rebind: Option<(TabId, crate::query_target::Target)>,
) {
    let conn = shell
        .state
        .borrow()
        .sessions
        .get(session)
        .and_then(|s| s.conn.clone());
    let Some(conn) = conn else { return };
    bridge::spawn(
        &shell.ui,
        end_transaction(conn, commit),
        move |_ui: AppWindow, result| {
            with_shell(|shell| match result {
                Ok(()) => {
                    say(
                        shell,
                        if commit { "Committed" } else { "Rolled back" },
                        false,
                    );
                    match rebind {
                        Some((tab, target)) => crate::query_target::apply(shell, tab, target),
                        None => continue_disconnect(shell, session),
                    }
                }
                Err(message) => say(shell, message, true),
            })
        },
    );
}

/// What the quit question says about each tab that would lose something: its name, then its
/// staged edits and/or open transaction. Empty when nothing would be lost.
pub fn quit_lines(tabs: &[(String, usize, bool)]) -> Vec<String> {
    tabs.iter()
        .filter(|(_, staged, tx)| *staged > 0 || *tx)
        .map(|(title, staged, tx)| {
            let mut parts = Vec::new();
            if *staged > 0 {
                parts.push(format!(
                    "{staged} staged change{}",
                    if *staged == 1 { "" } else { "s" }
                ));
            }
            if *tx {
                parts.push("an open transaction".to_owned());
            }
            format!("{title}: {}", parts.join(" and "))
        })
        .collect()
}

/// The window's close button and File ▸ Quit: one question listing every tab that has staged
/// edits or an open transaction; nothing is asked when there are none. Returns whether the
/// window may close now.
pub(crate) fn request_quit(shell: &Rc<Shell>) -> bool {
    if let Some(tab) = dirty_form(shell) {
        *shell.editing.ask.borrow_mut() = Some(Ask::Form { tab, quit: true });
        content::push(shell);
        return false;
    }
    let tabs: Vec<(String, usize, bool)> = {
        let ids: Vec<(TabId, String, bool)> = {
            let state = shell.state.borrow();
            let mut seen = std::collections::HashSet::new();
            state
                .tabs_with_sessions()
                // One transaction per session, however many tabs share it.
                .map(|(t, s)| (t.id, s.title.clone(), seen.insert(s.id)))
                .collect()
        };
        let mut lines: Vec<(String, usize, bool)> = ids
            .into_iter()
            .map(|(id, title, first)| (title, staged_in(shell, id), first && tx_open(shell, id)))
            .collect();
        // A connection that outlives its tabs may still hold a transaction.
        let state = shell.state.borrow();
        for s in state.sessions.iter() {
            if s.tx_open() && !state.tabs.iter().any(|t| t.session == s.id) {
                lines.push((s.title.clone(), 0, true));
            }
        }
        lines
    };
    let lines = quit_lines(&tabs);
    if lines.is_empty() {
        return true;
    }
    *shell.editing.ask.borrow_mut() = Some(Ask::Quit { lines });
    content::push(shell);
    false
}

/// File ▸ Quit: closes the window when nothing is at stake, else asks.
pub(crate) fn quit(shell: &Rc<Shell>) {
    if request_quit(shell) {
        crate::session_ui::hide_windows(shell);
    }
}

fn discard_everything_and_quit(shell: &Rc<Shell>) {
    let ids: Vec<TabId> = shell.state.borrow().tabs.iter().map(|t| t.id).collect();
    for id in ids {
        discard_staged(shell, id);
    }
    crate::session_ui::hide_windows(shell);
}

fn answer(shell: &Rc<Shell>, which: i32) {
    let Some(ask) = shell.editing.ask.borrow_mut().take() else {
        return;
    };
    content::push(shell);
    if which == 2 {
        return;
    }
    match ask {
        Ask::ProductionSave {
            tab,
            statements,
            then,
        } => {
            if which == 0 {
                run_save(shell, tab, statements, then);
            } else if let Some((_, tc)) = context(shell, tab) {
                tc.edit.borrow_mut().saving = false;
            }
        }
        Ask::Staged { tab, then } => {
            if which == 0 {
                save(shell, tab, Some(then));
            } else {
                discard_staged(shell, tab);
                continue_close(shell, tab, then);
            }
        }
        Ask::Transaction { session, rebind } => end_session_tx(shell, session, which == 0, rebind),
        Ask::Quit { .. } => discard_everything_and_quit(shell),
        Ask::Form { tab, quit } => {
            if which == 0 {
                // A refused save (the form's own banner) leaves the tab and the window where they are.
                if !crate::connect_ui::save(shell) {
                    return;
                }
            } else {
                shell.page.borrow_mut().revert();
                if let Some(ui) = shell.ui.upgrade() {
                    crate::connect_ui::push_form(&ui, &shell.page.borrow());
                }
            }
            // The form is clean now, so the next round does not ask about it again.
            if quit {
                if request_quit(shell) {
                    crate::session_ui::hide_windows(shell);
                }
            } else {
                continue_close(shell, tab, Then::CloseTab);
            }
        }
        Ask::Deletions { tab, then, .. } => save_now(shell, tab, then),
    }
}

// ---- projection -------------------------------------------------------------------------------

fn same<T: PartialEq>(current: T, wanted: T, set: impl FnOnce(T)) {
    if current != wanted {
        set(wanted);
    }
}

/// Pushes editing and transaction state into the window.
pub(crate) fn push(shell: &Rc<Shell>) {
    let Some(ui) = shell.ui.upgrade() else { return };
    let tab = active(shell);
    let editable = edit_refusal(shell, tab).is_ok();
    let tx = {
        let state = shell.state.borrow();
        state
            .active_session()
            .conn
            .as_ref()
            .map(|c| c.session().state(c.driver().as_ref()))
    };
    let t = ui.global::<TxUi>();
    t.set_transactional(tx.as_ref().is_some_and(|s| s.transactional));
    t.set_manual(tx.as_ref().is_some_and(|s| !s.autocommit));
    t.set_open(tx.as_ref().is_some_and(|s| s.open));

    let e = ui.global::<EditUi>();
    e.set_editable(editable);
    let (summary, editor) = match shell.content.get(tab) {
        Some(tc) => {
            let st = tc.edit.borrow();
            (
                st.staged.as_ref().map(|s| s.summary()).unwrap_or_default(),
                st.editor.clone().map(|c| {
                    let text = c.initial.clone();
                    (c, text)
                }),
            )
        }
        None => (String::new(), None),
    };
    e.set_has_staged(!summary.is_empty());
    e.set_summary(summary.into());
    match editor {
        Some((cell, text)) => {
            same(e.get_row(), cell.row as i32, |v| e.set_row(v));
            same(e.get_col(), cell.col as i32, |v| e.set_col(v));
            same(e.get_text(), SharedString::from(text), |v| e.set_text(v));
            e.set_open(true);
        }
        None => e.set_open(false),
    }
    let (notice, error) = shell.editing.notice.borrow().clone();
    same(e.get_notice(), SharedString::from(notice), |v| {
        e.set_notice(v)
    });
    e.set_notice_error(error);
    let preview = shell.editing.preview.borrow().clone();
    e.set_preview_open(preview.is_some());
    if let Some(text) = preview {
        e.set_preview_text(text.into());
    }

    let a = ui.global::<AskUi>();
    match &*shell.editing.ask.borrow() {
        None => a.set_open(false),
        Some(ask) => {
            let (title, message, primary, secondary) = describe(shell, ask);
            a.set_title(title.into());
            a.set_message(message.into());
            a.set_primary(primary.into());
            a.set_has_secondary(secondary.is_some());
            a.set_secondary(secondary.unwrap_or_default().into());
            a.set_open(true);
        }
    }
}

/// The title the strip shows for `tab`.
fn name_of_tab(shell: &Rc<Shell>, tab: TabId) -> String {
    let state = shell.state.borrow();
    state
        .tabs
        .get(tab)
        .map(|t| state.tab_label(t).0)
        .unwrap_or_default()
}

fn describe(shell: &Rc<Shell>, ask: &Ask) -> (String, String, String, Option<String>) {
    let name_of = |tab: TabId| {
        shell
            .state
            .borrow()
            .session_of(tab)
            .map(|t| t.title.clone())
            .unwrap_or_default()
    };
    match ask {
        Ask::ProductionSave { tab, statements, .. } => {
            let (production, conn) = {
                let state = shell.state.borrow();
                let t = state.session_of(*tab);
                (
                    t.map(|t| t.safety).unwrap_or_default(),
                    t.and_then(|t| t.conn.clone()),
                )
            };
            let danger = conn.map_or(Danger::Modify, |c| danger_of(&c, statements));
            (
                format!("Save to production: {}", name_of(*tab)),
                safety::confirm_save(&production, statements.len(), danger).unwrap_or_default(),
                "Save".into(),
                None,
            )
        }
        Ask::Staged { tab, .. } => {
            let loss = shell
                .content
                .get(*tab)
                .and_then(|tc| tc.edit.borrow().staged.as_ref().map(|s| s.loss_sentence()))
                .unwrap_or_default();
            (
                format!("Unsaved edits in {}", name_of(*tab)),
                loss,
                "Save".into(),
                Some("Discard".into()),
            )
        }
        Ask::Quit { lines } => (
            "Quit with unsaved work?".into(),
            format!(
                "{}\n\nDiscard All and Quit throws the staged edits away; an open transaction is rolled back when its connection closes. To keep any of it, Cancel and Save or Commit that tab first.",
                lines.join("\n")
            ),
            "Discard All and Quit".into(),
            None,
        ),
        Ask::Form { tab, .. } => (
            format!("Save changes to {}?", name_of_tab(shell, *tab)),
            "The connection has changes that are not saved. Don't Save throws them away.".into(),
            "Save".into(),
            Some("Don't Save".into()),
        ),
        Ask::Deletions { tab, rows, on, .. } => (
            format!("Delete {rows} row{} in {}?", if *rows == 1 { "" } else { "s" }, name_of(*tab)),
            format!(
                "Saving deletes {rows} row{} from {on}. A deleted row cannot be brought back.",
                if *rows == 1 { "" } else { "s" }
            ),
            "Save".into(),
            None,
        ),
        Ask::Transaction { session, .. } => (
            format!(
                "Open transaction in {}",
                shell
                    .state
                    .borrow()
                    .sessions
                    .get(*session)
                    .map(|s| s.title.clone())
                    .unwrap_or_default()
            ),
            "A transaction is open on this connection. Commit makes its changes permanent; Rollback throws them away."
                .into(),
            "Commit".into(),
            Some("Rollback".into()),
        ),
    }
}

// ---- wiring -----------------------------------------------------------------------------------

pub fn wire(ui: &AppWindow, shell: &Rc<Shell>) {
    let e = ui.global::<EditUi>();
    e.on_begin_edit({
        let shell = shell.clone();
        move |row, col| begin_edit(&shell, row, col)
    });
    e.on_commit_edit({
        let shell = shell.clone();
        move |text| commit_edit(&shell, text.as_str(), false)
    });
    e.on_tab_edit({
        let shell = shell.clone();
        move |text| commit_edit(&shell, text.as_str(), true)
    });
    e.on_cancel_edit({
        let shell = shell.clone();
        move || cancel_edit(&shell)
    });
    e.on_set_null({
        let shell = shell.clone();
        move |row, col| set_null(&shell, row, col)
    });
    e.on_set_null_selected({
        let shell = shell.clone();
        move || {
            let (row, col) = shell
                .ui
                .upgrade()
                .map(|ui| {
                    let g = ui.global::<ContentState>();
                    (g.get_sel_row(), g.get_sel_col())
                })
                .unwrap_or((-1, -1));
            set_null(&shell, row, col)
        }
    });
    e.on_add_row({
        let shell = shell.clone();
        move || add_row(&shell)
    });
    e.on_duplicate_row({
        let shell = shell.clone();
        move |row| duplicate_row(&shell, row)
    });
    e.on_delete_row({
        let shell = shell.clone();
        move |row| delete_row(&shell, row)
    });
    e.on_restore_row({
        let shell = shell.clone();
        move |row| restore_row(&shell, row)
    });
    e.on_preview({
        let shell = shell.clone();
        move || preview(&shell)
    });
    e.on_save({
        let shell = shell.clone();
        move || {
            let tab = active(&shell);
            save(&shell, tab, None)
        }
    });
    e.on_discard({
        let shell = shell.clone();
        move || {
            let tab = active(&shell);
            discard_staged(&shell, tab);
            content::push(&shell);
        }
    });
    e.on_close_preview({
        let shell = shell.clone();
        move || {
            *shell.editing.preview.borrow_mut() = None;
            content::push(&shell);
        }
    });
    e.on_dismiss_notice({
        let shell = shell.clone();
        move || {
            *shell.editing.notice.borrow_mut() = (String::new(), false);
            crate::transfer_ui::clear_note(&shell);
            content::push(&shell);
        }
    });

    let t = ui.global::<TxUi>();
    t.on_set_manual({
        let shell = shell.clone();
        move |manual| set_manual(&shell, manual)
    });
    t.on_commit({
        let shell = shell.clone();
        move || {
            let tab = active(&shell);
            end_tx(&shell, tab, true)
        }
    });
    t.on_rollback({
        let shell = shell.clone();
        move || {
            let tab = active(&shell);
            end_tx(&shell, tab, false)
        }
    });

    ui.on_quit_requested({
        let shell = shell.clone();
        move || quit(&shell)
    });

    ui.global::<AskUi>().on_answer({
        let shell = shell.clone();
        move |which| answer(&shell, which)
    });

    ui.window().on_close_requested({
        let shell = shell.clone();
        move || {
            if request_quit(&shell) {
                // The Settings window is not left behind to keep the event loop alive.
                if let Some(w) = shell.settings_window.borrow().as_ref() {
                    let _ = w.hide();
                }
                slint::CloseRequestResponse::HideWindow
            } else {
                slint::CloseRequestResponse::KeepWindowShown
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_quit_question_names_every_tab_that_would_lose_something() {
        let tabs = vec![
            ("Prod".to_owned(), 3, false),
            ("Idle".to_owned(), 0, false),
            ("Staging".to_owned(), 1, true),
            ("Tx only".to_owned(), 0, true),
        ];
        assert_eq!(
            quit_lines(&tabs),
            vec![
                "Prod: 3 staged changes",
                "Staging: 1 staged change and an open transaction",
                "Tx only: an open transaction",
            ]
        );
        assert!(quit_lines(&[("Idle".to_owned(), 0, false)]).is_empty());
    }
}
