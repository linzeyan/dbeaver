//! The DDL sheets (Phase 13): New Table, relation Drop / Empty / Rename, database New / Drop.
//!
//! Every action is preview-then-apply. Opening a sheet makes a [`Plan`]; each edit of its form
//! asks the core for the statement again (`dbengine::ops::ddl`, through `Input::write`), and the
//! answer is stored together with the input it was written from, so Apply can only send SQL
//! that matches what the form says now. Apply runs it on the connection's lane with
//! `driver().query`, then the affected navigator level is read again rather than patched.
//!
//! The rules live in `state::ddl` and are unit tested there; this file starts the work and
//! projects the plan into `DdlUi`.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use dbconn::RelationKind;
use dbengine::Connection;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use crate::app::{
    AppWindow, ColumnUi, ConstraintUi, DdlColumn, DdlUi, IndexUi, KeyRow, Shell, StructureState,
};
use crate::bridge;
use crate::connect_ui::with_shell;
use crate::ddl::columns::{self, ColumnOp, ColumnSheet};
use crate::ddl::constraints::{self, ACTIONS, ConstraintOp, ConstraintSheet};
use crate::ddl::indexes::{IndexOp, IndexSheet};
use crate::ddl::{KeyRows, transaction_note};
use crate::navigator;
use crate::state::ddl::{
    ColumnDraft, Input, KIND_NAMES, NewTableForm, Plan, RelationChange, drop_current_refusal,
    transaction_refusal,
};
use crate::state::navigator::{NodeKind, SelectedObject};
use crate::state::safety;
use crate::state::{SessionId, TabId};

pub struct Controller {
    plan: RefCell<Option<Plan>>,
    columns: Rc<VecModel<DdlColumn>>,
    /// Key rows of the index and constraint sheets.
    keys: Rc<VecModel<KeyRow>>,
}

impl Default for Controller {
    fn default() -> Self {
        Controller {
            plan: RefCell::new(None),
            columns: Rc::new(VecModel::default()),
            keys: Rc::new(VecModel::default()),
        }
    }
}

fn column_row(c: &ColumnDraft) -> DdlColumn {
    DdlColumn {
        name: c.name.as_str().into(),
        kind: c.kind as i32,
        precision: c.precision.as_str().into(),
        scale: c.scale.as_str().into(),
        nullable: c.nullable,
        default_text: c.default.as_str().into(),
        primary_key: c.primary_key,
    }
}

// ---- projection -----------------------------------------------------------------------------

/// Pushes the open plan (or the menu availability, when none is open) into `DdlUi`.
pub(crate) fn push(shell: &Shell, ui: &AppWindow) {
    let g = ui.global::<DdlUi>();
    {
        let state = shell.state.borrow();
        let surface = state.active_session().conn.as_ref().map(|c| c.surface());
        g.set_can_new_table(surface.as_ref().is_some_and(|s| s.writes_statements));
        g.set_can_new_database(
            surface
                .as_ref()
                .is_some_and(|s| s.writes_statements && s.changes_databases),
        );
    }
    let plan = shell.ddl.plan.borrow();
    let Some(plan) = plan.as_ref() else {
        g.set_open(false);
        return;
    };
    let input = &plan.input;
    let (what_name, what_kind) = input.what();
    let form_error = input.form_refusal().unwrap_or_default();
    g.set_open(true);
    g.set_title(input.title().into());
    g.set_what_name(what_name.into());
    g.set_what_kind(what_kind.into());
    g.set_sql(
        if form_error.is_empty() {
            plan.sql_text()
        } else {
            String::new()
        }
        .into(),
    );
    g.set_form_error(form_error.as_str().into());
    let mut consequence = input.consequence();
    if input.is_structure() {
        let open = shell
            .state
            .borrow()
            .session_of(plan.tab)
            .and_then(|t| t.conn.clone())
            .is_some_and(|c| c.session().state(c.driver().as_ref()).open);
        if let Some(note) = transaction_note(open) {
            consequence = format!("{consequence} {note}");
        }
        if let Some(question) = &plan.confirm {
            consequence = format!("{consequence} {question}");
        }
    }
    g.set_consequence(consequence.into());
    g.set_failure(plan.failure.clone().unwrap_or_default().into());
    g.set_destructive(input.destructive());
    g.set_can_apply(plan.can_apply());
    g.set_rewriting(plan.needs_rewrite());
    g.set_applying(plan.applying);
    g.set_apply_label(
        if plan.confirm.is_some() {
            "Run anyway"
        } else {
            input.apply_label()
        }
        .into(),
    );
    match input {
        Input::Column(c) => {
            g.set_form(3);
            project_column(ui, c, &form_error);
        }
        Input::Index(i) => {
            g.set_form(4);
            project_index(shell, ui, i, &form_error);
        }
        Input::Constraint(c) => {
            g.set_form(5);
            project_constraint(shell, ui, c, &form_error);
        }
        Input::NewTable(f) => {
            g.set_form(0);
            g.set_schema(f.schema.as_str().into());
            g.set_name(f.name.as_str().into());
            g.set_show_schema(true);
        }
        Input::Relation {
            change: RelationChange::Rename { to },
            ..
        } => {
            g.set_form(1);
            g.set_name_label("New name".into());
            g.set_name(to.as_str().into());
        }
        Input::NewDatabase { name } => {
            g.set_form(1);
            g.set_name_label("Name".into());
            g.set_name(name.as_str().into());
        }
        _ => g.set_form(2),
    }
}

fn key_rows(keys: &KeyRows, others: Option<&[String]>) -> Vec<KeyRow> {
    keys.rows
        .iter()
        .enumerate()
        .map(|(i, r)| KeyRow {
            column: r.map_or(0, |c| c as i32 + 1),
            other: others
                .and_then(|o| o.get(i))
                .map(|o| o.as_str())
                .unwrap_or_default()
                .into(),
        })
        .collect()
}

fn choices(columns: &[String]) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(
        std::iter::once("Choose…".to_string())
            .chain(columns.iter().cloned())
            .map(SharedString::from)
            .collect::<Vec<_>>(),
    ))
}

fn strings(items: impl IntoIterator<Item = impl AsRef<str>>) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(
        items
            .into_iter()
            .map(|s| SharedString::from(s.as_ref()))
            .collect::<Vec<_>>(),
    ))
}

fn project_column(ui: &AppWindow, c: &ColumnSheet, form_error: &str) {
    let g = ui.global::<ColumnUi>();
    g.set_form_error(form_error.into());
    g.set_kind_names(strings(KIND_NAMES));
    g.set_edit_kinds(strings(columns::edit_kind_options()));
    g.set_nullable_options(strings(columns::NULLABLE_OPTIONS));
    g.set_default_options(strings(columns::DEFAULT_OPTIONS));
    match &c.op {
        ColumnOp::Add(d) => {
            g.set_mode(0);
            g.set_name(d.name.as_str().into());
            g.set_kind(d.kind as i32);
            g.set_precision(d.precision.as_str().into());
            g.set_scale(d.scale.as_str().into());
            g.set_nullable(d.nullable);
            g.set_default_text(d.default.as_str().into());
        }
        ColumnOp::Rename { to, .. } => {
            g.set_mode(1);
            g.set_name(to.as_str().into());
        }
        ColumnOp::Drop { .. } => g.set_mode(2),
        ColumnOp::Edit(e) => {
            g.set_mode(3);
            g.set_shape(e.shape.as_str().into());
            g.set_edit_kind(e.kind as i32);
            g.set_precision(e.precision.as_str().into());
            g.set_scale(e.scale.as_str().into());
            g.set_edit_nullable(e.nullable as i32);
            g.set_edit_default(e.default as i32);
            g.set_default_text(e.default_text.as_str().into());
        }
    }
}

fn project_index(shell: &Shell, ui: &AppWindow, i: &IndexSheet, form_error: &str) {
    let g = ui.global::<IndexUi>();
    g.set_form_error(form_error.into());
    match &i.op {
        IndexOp::Create {
            name,
            unique,
            methods,
            method,
            keys,
        } => {
            g.set_mode(0);
            g.set_name(name.as_str().into());
            g.set_unique(*unique);
            g.set_show_method(!methods.is_empty());
            g.set_methods(strings(methods));
            g.set_method(*method as i32);
            g.set_column_choices(choices(&i.columns));
            g.set_can_add(keys.can_add());
            g.set_can_remove(keys.can_remove());
            shell.ddl.keys.set_vec(key_rows(keys, None));
            g.set_rows(ModelRc::from(shell.ddl.keys.clone()));
        }
        IndexOp::Drop { .. } => g.set_mode(1),
    }
}

fn project_constraint(shell: &Shell, ui: &AppWindow, c: &ConstraintSheet, form_error: &str) {
    let g = ui.global::<ConstraintUi>();
    g.set_form_error(form_error.into());
    g.set_action_names(strings(ACTIONS.iter().map(|(_, n)| *n)));
    g.set_column_choices(choices(&c.columns));
    if let Some(keys) = c.keys() {
        g.set_can_add(keys.can_add());
        g.set_can_remove(keys.can_remove());
    }
    match &c.op {
        ConstraintOp::ForeignKey {
            name,
            keys,
            other_columns,
            other_schema,
            other_table,
            on_delete,
            on_update,
        } => {
            g.set_mode(0);
            g.set_name(name.as_str().into());
            g.set_other_schema(other_schema.as_str().into());
            g.set_other_table(other_table.as_str().into());
            g.set_on_delete(*on_delete as i32);
            g.set_on_update(*on_update as i32);
            shell.ddl.keys.set_vec(key_rows(keys, Some(other_columns)));
            g.set_rows(ModelRc::from(shell.ddl.keys.clone()));
        }
        ConstraintOp::Check { name, expression } => {
            g.set_mode(1);
            g.set_name(name.as_str().into());
            g.set_expression(expression.as_str().into());
        }
        ConstraintOp::Unique { name, keys } => {
            g.set_mode(2);
            g.set_name(name.as_str().into());
            shell.ddl.keys.set_vec(key_rows(keys, None));
            g.set_rows(ModelRc::from(shell.ddl.keys.clone()));
        }
        ConstraintOp::Drop { .. } => g.set_mode(3),
    }
}

// ---- opening --------------------------------------------------------------------------------

struct Context {
    tab: TabId,
    session: SessionId,
    conn: Arc<Connection>,
}

/// The active tab's connection if it may write statements at all; otherwise the sentence why not
/// is said above the navigator.
fn context(shell: &Rc<Shell>) -> Option<Context> {
    let (tab, session, conn, verdict) = {
        let state = shell.state.borrow();
        let t = state.active_session();
        let conn = t.conn.clone()?;
        let verdict = if !conn.surface().writes_statements {
            Err("this connection does not write DDL".to_string())
        } else {
            safety::guard_write(t)
        };
        (state.tabs.active().id, t.id, conn, verdict)
    };
    match verdict {
        Ok(()) => Some(Context { tab, session, conn }),
        Err(message) => {
            navigator::say(shell, session, capitalise(&message));
            None
        }
    }
}

fn capitalise(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
        .unwrap_or_default()
}

fn open_plan(shell: &Rc<Shell>, tab: TabId, input: Input) {
    shell.ddl.columns.set_vec(match &input {
        Input::NewTable(f) => f.columns.iter().map(column_row).collect(),
        _ => Vec::new(),
    });
    *shell.ddl.plan.borrow_mut() = Some(Plan::new(tab, input));
    shell.render();
    rewrite(shell);
}

/// The schema a new table is prefilled with: the selection's, else the first the tree shows.
pub(crate) fn default_schema(shell: &Rc<Shell>) -> String {
    let state = shell.state.borrow();
    let t = state.tabs.active();
    match &t.selected {
        Some(
            SelectedObject::Relation { schema, .. }
            | SelectedObject::Routine { schema, .. }
            | SelectedObject::Sequence { schema, .. },
        ) => schema.clone(),
        None => state
            .active_session()
            .nav
            .first_visible_schema(state.show_system)
            .unwrap_or_default()
            .to_owned(),
    }
}

fn new_table(shell: &Rc<Shell>) {
    let Some(cx) = context(shell) else { return };
    let schema = default_schema(shell);
    open_plan(shell, cx.tab, Input::NewTable(NewTableForm::new(&schema)));
}

fn relation_sheet(shell: &Rc<Shell>, index: i32, change: RelationChange) {
    let Some(node) = navigator::node_at(shell, index) else {
        return;
    };
    let Some(SelectedObject::Relation { schema, name, kind }) = node.object() else {
        return;
    };
    open_relation(shell, schema, name, kind, change);
}

fn open_relation(
    shell: &Rc<Shell>,
    schema: String,
    name: String,
    kind: RelationKind,
    change: RelationChange,
) {
    let Some(cx) = context(shell) else { return };
    if !cx.conn.surface().changes_relations {
        navigator::say(
            shell,
            cx.session,
            "This connection does not change tables.".into(),
        );
        return;
    }
    // Staged row edits of the table about to change would be lost or pointed at nothing.
    let selected_here = shell.state.borrow().tabs.active().selected
        == Some(SelectedObject::Relation {
            schema: schema.clone(),
            name: name.clone(),
            kind,
        });
    if selected_here && let Some(message) = crate::editing::selection_refusal(shell) {
        navigator::say(shell, cx.session, message);
        return;
    }
    let input = Input::Relation {
        schema,
        name: name.clone(),
        kind,
        change: match change {
            RelationChange::Rename { .. } => RelationChange::Rename { to: name },
            other => other,
        },
    };
    open_plan(shell, cx.tab, input);
}

fn drop_selected(shell: &Rc<Shell>) {
    let selected = shell.state.borrow().tabs.active().selected.clone();
    if let Some(SelectedObject::Relation { schema, name, kind }) = selected {
        open_relation(shell, schema, name, kind, RelationChange::Drop);
    }
}

fn new_database(shell: &Rc<Shell>) {
    let Some(cx) = context(shell) else { return };
    if !cx.conn.surface().changes_databases {
        navigator::say(
            shell,
            cx.session,
            "This connection does not create databases.".into(),
        );
        return;
    }
    if let Some(message) = tx_refusal(shell, &cx) {
        navigator::say(shell, cx.session, message);
        return;
    }
    open_plan(
        shell,
        cx.tab,
        Input::NewDatabase {
            name: String::new(),
        },
    );
}

fn tx_refusal(_shell: &Rc<Shell>, cx: &Context) -> Option<String> {
    let open = cx.conn.session().state(cx.conn.driver().as_ref()).open;
    transaction_refusal(open)
}

/// Drop on a database row (PostgreSQL) or a schema row where the schema is the database (MySQL).
fn drop_database(shell: &Rc<Shell>, index: i32) {
    let Some(node) = navigator::node_at(shell, index) else {
        return;
    };
    let name = match node.kind {
        NodeKind::Database { .. } | NodeKind::Schema => node.name.clone(),
        _ => return,
    };
    let Some(cx) = context(shell) else { return };
    let surface = cx.conn.surface();
    let is_database_row = matches!(node.kind, NodeKind::Database { .. });
    let is_schema_as_database =
        matches!(node.kind, NodeKind::Schema) && surface.driver.schema_is_the_database;
    if !surface.changes_databases || !(is_database_row || is_schema_as_database) {
        return;
    }
    if let Some(message) = tx_refusal(shell, &cx) {
        navigator::say(shell, cx.session, message);
        return;
    }
    let connected = {
        let state = shell.state.borrow();
        let t = state.active_session();
        t.nav.current_database().map(str::to_owned).or_else(|| {
            t.dial
                .as_ref()
                .map(|d| d.settings.database.clone())
                .filter(|d| !d.is_empty())
        })
    };
    if let Some(message) = drop_current_refusal(&name, connected.as_deref()) {
        navigator::say(shell, cx.session, message);
        return;
    }
    open_plan(shell, cx.tab, Input::DropDatabase { name });
}

// ---- the Structure tab's menus (Phase 14) -----------------------------------------------------

/// What a menu item acts on: the relation the pane shows, what it has loaded, which rows are
/// selected. `None` (with the sentence said) when the pane holds nothing to act on.
struct Target {
    schema: String,
    relation: String,
    data: crate::state::structure::RelationData,
    selection: crate::state::structure::Selection,
    columns: Vec<String>,
}

fn target(shell: &Rc<Shell>, tab: TabId) -> Option<Target> {
    let (object, data, selection) = shell.structure.relation_snapshot(tab)?;
    let SelectedObject::Relation { schema, name, .. } = object else {
        return None;
    };
    let columns = match &data.columns {
        crate::state::structure::Loaded::Ready(all) => all.iter().map(|c| c.name.clone()).collect(),
        _ => {
            // Bound first: a `borrow()` in the `if let` scrutinee lives through `say`, which
            // borrows the state mutably (RefCell panic).
            let session = shell.state.borrow().session_id(tab);
            if let Some(session) = session {
                navigator::say(
                    shell,
                    session,
                    "The columns are still loading; try again in a moment.".into(),
                );
            }
            return None;
        }
    };
    Some(Target {
        schema,
        relation: name,
        data,
        selection,
        columns,
    })
}

fn menu_action(shell: &Rc<Shell>, action: &str) {
    let Some(cx) = context(shell) else { return };
    let surface = cx.conn.surface();
    let allowed = match action {
        "add-column" | "rename-column" | "drop-column" => surface.changes_columns,
        "edit-column" => surface.changes_columns && surface.alters_columns,
        "new-index" | "drop-index" => surface.changes_indexes,
        _ => surface.changes_constraints,
    };
    if !allowed {
        navigator::say(
            shell,
            cx.session,
            "This connection does not make that change.".into(),
        );
        return;
    }
    let Some(t) = target(shell, cx.tab) else {
        return;
    };
    // Staged row edits would be pointed at a table that has changed under them.
    if let Some(message) = crate::editing::selection_refusal(shell) {
        navigator::say(shell, cx.session, message);
        return;
    }
    let (s, r) = (t.schema.as_str(), t.relation.as_str());
    use crate::state::structure::Loaded;
    let column = || match (&t.data.columns, t.selection.column) {
        (Loaded::Ready(all), Some(i)) => all.get(i).cloned(),
        _ => None,
    };
    let input = match action {
        "add-column" => Input::Column(ColumnSheet::add(s, r)),
        "rename-column" => match column() {
            Some(c) => Input::Column(ColumnSheet::rename(s, r, &c.name)),
            None => return,
        },
        "drop-column" => match column() {
            Some(c) => Input::Column(ColumnSheet::drop(s, r, &c.name)),
            None => return,
        },
        "edit-column" => match column() {
            Some(c) => Input::Column(ColumnSheet::edit(s, r, &c)),
            None => return,
        },
        "new-index" => Input::Index(IndexSheet::create(
            s,
            r,
            t.columns.clone(),
            surface.index_methods,
        )),
        "drop-index" => {
            let index = match (&t.data.indexes, t.selection.index) {
                (Loaded::Ready(all), Some(i)) => all.get(i).cloned(),
                _ => None,
            };
            match index.and_then(|i| IndexSheet::drop(s, r, &i)) {
                Some(sheet) => Input::Index(sheet),
                None => return,
            }
        }
        "new-foreign-key" => {
            Input::Constraint(ConstraintSheet::foreign_key(s, r, t.columns.clone()))
        }
        "new-check" => Input::Constraint(ConstraintSheet::check(s, r, t.columns.clone())),
        "new-unique" => Input::Constraint(ConstraintSheet::unique(s, r, t.columns.clone())),
        "drop-constraint" => {
            let chosen = match (&t.data.constraints, t.selection.constraint) {
                (Loaded::Ready(all), Some(i)) => crate::state::structure::constraint_rows(all)
                    .get(i)
                    .cloned(),
                _ => None,
            };
            let Some(c) = chosen else { return };
            match constraints::sort_of(c.kind) {
                Some(sort) => Input::Constraint(ConstraintSheet::drop(s, r, &c.name, sort)),
                None => {
                    navigator::say(
                        shell,
                        cx.session,
                        format!("{} cannot be dropped from here.", c.name),
                    );
                    return;
                }
            }
        }
        "drop-foreign-key" => {
            let chosen = match (&t.data.foreign_keys, t.selection.foreign_key) {
                (Loaded::Ready(all), Some(i)) => all.get(i).cloned(),
                _ => None,
            };
            match chosen {
                Some(fk) => Input::Constraint(ConstraintSheet::drop(
                    s,
                    r,
                    &fk.name,
                    dbengine::ops::ddl::ConstraintSortRequest::ForeignKey,
                )),
                None => return,
            }
        }
        _ => return,
    };
    open_plan(shell, cx.tab, input);
}

// ---- rewriting ------------------------------------------------------------------------------

/// Asks the core for the statement of the current input, if the form is satisfied and the
/// answer on hand is for something else. An answer for an input that has moved on again starts
/// the next rewrite.
fn rewrite(shell: &Rc<Shell>) {
    let started = {
        let mut slot = shell.ddl.plan.borrow_mut();
        let Some(plan) = slot.as_mut() else { return };
        if plan.applying || !plan.needs_rewrite() {
            None
        } else {
            let ticket = plan.begin_rewrite();
            Some((plan.tab, plan.input.clone(), ticket))
        }
    };
    let Some((tab, input, ticket)) = started else {
        return;
    };
    let conn = {
        let state = shell.state.borrow();
        state.session_of(tab).and_then(|t| t.conn.clone())
    };
    let Some(conn) = conn else { return };
    let Some(ui) = shell.ui.upgrade() else { return };
    let asked = input.clone();
    bridge::spawn(
        &ui.as_weak(),
        async move {
            let _lane = conn.lane().await;
            input.write(&conn).await
        },
        move |_ui, result: Result<String, String>| {
            with_shell(|shell| {
                if let Some(plan) = shell.ddl.plan.borrow_mut().as_mut() {
                    plan.finish_rewrite(ticket, asked, result);
                }
                shell.render();
                rewrite(shell);
            })
        },
    );
}

/// Applies `change` to the open input, then re-renders and asks for the new SQL.
fn edit(shell: &Rc<Shell>, change: impl FnOnce(&mut Input)) {
    {
        let mut slot = shell.ddl.plan.borrow_mut();
        let Some(plan) = slot.as_mut() else { return };
        if plan.applying {
            return;
        }
        change(&mut plan.input);
        plan.failure = None;
        plan.confirm = None;
    }
    shell.render();
    rewrite(shell);
}

fn edit_column(
    shell: &Rc<Shell>,
    index: i32,
    repaint_row: bool,
    f: impl FnOnce(&mut NewTableForm, usize),
) {
    let Ok(i) = usize::try_from(index) else {
        return;
    };
    edit(shell, |input| {
        if let Input::NewTable(form) = input {
            f(form, i);
        }
    });
    if repaint_row {
        // Only toggles and kinds repaint their row; typed text is already on screen, and
        // rebuilding the row under the cursor would drop the focus.
        let plan = shell.ddl.plan.borrow();
        if let Some(Plan {
            input: Input::NewTable(form),
            ..
        }) = plan.as_ref()
            && let Some(c) = form.columns.get(i)
        {
            shell.ddl.columns.set_row_data(i, column_row(c));
        }
    }
}

// ---- applying -------------------------------------------------------------------------------

fn apply(shell: &Rc<Shell>) {
    let started = {
        let mut slot = shell.ddl.plan.borrow_mut();
        let Some(plan) = slot.as_mut() else { return };
        let Some(sql) = plan.apply_sql() else { return };
        if plan.input.is_structure() && plan.confirm.is_none() {
            // A production connection asks once, naming the statement's danger class; the next
            // Apply is the answer yes, and any edit withdraws the question.
            let question = {
                let state = shell.state.borrow();
                state.session_of(plan.tab).and_then(|t| {
                    let danger = t
                        .conn
                        .as_ref()
                        .and_then(|c| c.dialect())
                        .map_or(dbsql::Danger::Dangerous, |d| dbsql::danger(&sql, d));
                    safety::confirm_save(&t.safety, 1, danger)
                })
            };
            if let Some(q) = question {
                plan.confirm = Some(q);
                drop(slot);
                shell.render();
                return;
            }
        }
        plan.applying = true;
        plan.failure = None;
        (plan.tab, plan.input.clone(), sql)
    };
    let (tab, input, sql) = started;
    let refusal = {
        let state = shell.state.borrow();
        match state.session_of(tab) {
            None => Some("this tab is gone".to_string()),
            Some(t) => match safety::guard_write(t) {
                Err(e) => Some(e),
                Ok(()) if input.needs_no_transaction() => t
                    .conn
                    .as_ref()
                    .and_then(|c| transaction_refusal(c.session().state(c.driver().as_ref()).open)),
                Ok(()) => None,
            },
        }
    };
    if let Some(message) = refusal {
        if let Some(plan) = shell.ddl.plan.borrow_mut().as_mut() {
            plan.applying = false;
            plan.failure = Some(capitalise(&message));
        }
        shell.render();
        return;
    }
    let conn = shell
        .state
        .borrow()
        .session_of(tab)
        .and_then(|t| t.conn.clone());
    let (Some(conn), Some(ui)) = (conn, shell.ui.upgrade()) else {
        return;
    };
    shell.render();
    let in_transaction = !input.needs_no_transaction();
    // The relation this tab is reading is about to change under its open cursor: close the cursor
    // first, or the statement waits for the cursor's transaction (and its lock) for ever. A
    // Structure-tab sheet counts too: ALTER COLUMN needs ACCESS EXCLUSIVE, which the browse's
    // ACCESS SHARE blocks whenever the cursor was not yet read to its end.
    let target = match &input {
        Input::Relation { schema, name, .. } => Some((schema.clone(), name.clone())),
        other => structure_change(other).map(|(s, r, _)| (s, r)),
    };
    let slot = target.and_then(|(s, r)| crate::content::slot_showing(shell, tab, &s, &r));
    let released = slot.is_some();
    bridge::spawn(
        &ui.as_weak(),
        async move {
            if let Some(slot) = &slot {
                crate::content::release_cursor(&conn, slot).await;
            }
            dbengine::ops::ddl::apply(&conn, &sql, in_transaction)
                .await
                .map_err(|e| e.to_string())
        },
        move |_ui, result: Result<(), String>| {
            with_shell(|shell| applied(shell, tab, input, result, released))
        },
    );
}

fn applied(
    shell: &Rc<Shell>,
    tab: TabId,
    input: Input,
    result: Result<(), String>,
    released: bool,
) {
    if let Err(message) = result {
        if released {
            // The browse's cursor was closed for the statement, which did not change anything:
            // read the relation again so paging keeps working.
            crate::content::rebrowse(shell, tab);
        }
        if let Some(plan) = shell.ddl.plan.borrow_mut().as_mut() {
            plan.applying = false;
            plan.failure = Some(message);
        }
        shell.render();
        return;
    }
    *shell.ddl.plan.borrow_mut() = None;
    // Selection first (it is state), then the tree is read again.
    let mut reload_schema: Option<String> = None;
    let mut reload_roots = false;
    let mut rebrowse = false;
    {
        let mut state = shell.state.borrow_mut();
        let Some((t, session)) = state.tab_and_session_mut(tab) else {
            return;
        };
        match &input {
            Input::NewTable(form) => {
                let name = form.name.trim().to_owned();
                if !form.schema.is_empty() {
                    session.nav.expand_schema(&form.schema);
                    reload_schema = Some(form.schema.clone());
                } else {
                    reload_roots = true;
                }
                t.selected = Some(SelectedObject::Relation {
                    schema: form.schema.clone(),
                    name,
                    kind: RelationKind::Table,
                });
            }
            Input::Relation {
                schema,
                name,
                kind,
                change,
            } => {
                reload_schema = Some(schema.clone());
                let was_selected = matches!(
                    &t.selected,
                    Some(SelectedObject::Relation { schema: s, name: n, .. }) if s == schema && n == name
                );
                match change {
                    RelationChange::Rename { to } if was_selected => {
                        t.selected = Some(SelectedObject::Relation {
                            schema: schema.clone(),
                            name: to.clone(),
                            kind: *kind,
                        });
                    }
                    RelationChange::Drop if was_selected => t.selected = None,
                    RelationChange::Empty if was_selected => rebrowse = true,
                    _ => {}
                }
            }
            Input::Column(_) | Input::Index(_) | Input::Constraint(_) => {}
            Input::NewDatabase { .. } => reload_roots = true,
            Input::DropDatabase { name } => {
                reload_roots = true;
                // Where the schema is the database, a selection inside it is gone.
                let inside = match &t.selected {
                    Some(
                        SelectedObject::Relation { schema, .. }
                        | SelectedObject::Routine { schema, .. }
                        | SelectedObject::Sequence { schema, .. },
                    ) => schema == name,
                    None => false,
                };
                if inside {
                    t.selected = None;
                }
            }
        }
    }
    if let Some((schema, relation, columns_changed)) = structure_change(&input) {
        if released && !columns_changed {
            // The cursor was closed for the statement; a column change reads the rows again
            // anyway (identity_read), the others need it here so paging keeps working.
            crate::content::rebrowse(shell, tab);
        }
        structure_applied(shell, tab, &schema, &relation, columns_changed);
        return;
    }
    shell.render();
    if let Some(conn) = shell
        .state
        .borrow()
        .session_of(tab)
        .and_then(|t| t.conn.clone())
    {
        // Completion keeps its own copy of the names; a table made or dropped changes them.
        dbengine::runtime().spawn(async move { conn.names().forget().await });
    }
    let session = shell.state.borrow().session_id(tab);
    if let Some(session) = session {
        if reload_roots {
            navigator::load_roots(shell, session, true);
        } else if let Some(schema) = reload_schema {
            navigator::load_schema(shell, session, &schema);
        }
    }
    if rebrowse {
        crate::content::rebrowse(shell, tab);
    }
}

/// The relation a Structure-tab sheet changed, and whether it changed its columns.
fn structure_change(input: &Input) -> Option<(String, String, bool)> {
    match input {
        Input::Column(c) => Some((c.schema.clone(), c.relation.clone(), true)),
        Input::Index(i) => Some((i.schema.clone(), i.relation.clone(), false)),
        Input::Constraint(c) => Some((c.schema.clone(), c.relation.clone(), false)),
        _ => None,
    }
}

/// After a column, index or constraint change: the pane reads the relation again, completion
/// forgets its names, and the grid's row identity is asked again — a dropped column may have been
/// the key — but only written back if the same relation is still the one selected.
fn structure_applied(shell: &Rc<Shell>, tab: TabId, schema: &str, relation: &str, columns: bool) {
    shell.structure.invalidate(tab);
    shell.render();
    let conn = shell
        .state
        .borrow()
        .session_of(tab)
        .and_then(|t| t.conn.clone());
    let Some(conn) = conn else { return };
    {
        let conn = conn.clone();
        dbengine::runtime().spawn(async move { conn.names().forget().await });
    }
    let Some(ui) = shell.ui.upgrade() else { return };
    let (s, r) = (schema.to_owned(), relation.to_owned());
    let asked = (s.clone(), r.clone());
    bridge::spawn(
        &ui.as_weak(),
        async move {
            let _lane = conn.lane().await;
            match dbedit::identity(conn.driver().as_ref(), &s, &r).await {
                Ok(identity) => (identity.columns, identity.obstacle),
                Err(e) => (Vec::new(), Some(e.to_string())),
            }
        },
        move |_ui, identity: (Vec<String>, Option<String>)| {
            with_shell(|shell| identity_read(shell, tab, asked, identity, columns))
        },
    );
}

/// The row identity came back. Written only if `tab` still has this relation selected.
fn identity_read(
    shell: &Rc<Shell>,
    tab: TabId,
    relation: (String, String),
    identity: (Vec<String>, Option<String>),
    columns_changed: bool,
) {
    let still_selected = {
        let state = shell.state.borrow();
        state.tabs.iter().find(|t| t.id == tab).is_some_and(|t| {
            matches!(
                &t.selected,
                Some(SelectedObject::Relation { schema, name, .. })
                    if *schema == relation.0 && *name == relation.1
            )
        })
    };
    if !still_selected {
        return;
    }
    let Some(tc) = shell.content.get(tab) else {
        return;
    };
    if tc.target().as_ref() != Some(&relation) {
        return;
    }
    tc.edit.borrow_mut().identity = Some(identity);
    if columns_changed {
        // The grid's own columns changed too: read the rows again (this re-reads the identity as well).
        crate::content::rebrowse(shell, tab);
    } else {
        crate::editing::after_reset(&tc);
    }
}

fn cancel(shell: &Rc<Shell>) {
    // Cancelling while the statement is running would not stop it; the sheet stays until it answers.
    {
        let mut slot = shell.ddl.plan.borrow_mut();
        if slot.as_ref().is_some_and(|p| p.applying) {
            return;
        }
        *slot = None;
    }
    shell.render();
}

pub fn wire(ui: &AppWindow, shell: &Rc<Shell>) {
    let g = ui.global::<DdlUi>();
    g.set_kind_names(ModelRc::new(VecModel::from(
        KIND_NAMES
            .iter()
            .map(|n| SharedString::from(*n))
            .collect::<Vec<_>>(),
    )));
    g.set_columns(ModelRc::from(shell.ddl.columns.clone()));

    g.on_new_table({
        let shell = shell.clone();
        move || new_table(&shell)
    });
    g.on_new_database({
        let shell = shell.clone();
        move || new_database(&shell)
    });
    g.on_name_edited({
        let shell = shell.clone();
        move |text| {
            let text = text.to_string();
            edit(&shell, |input| match input {
                Input::NewTable(f) => f.name = text,
                Input::NewDatabase { name } => *name = text,
                Input::Relation {
                    change: RelationChange::Rename { to },
                    ..
                } => *to = text,
                _ => {}
            })
        }
    });
    g.on_schema_edited({
        let shell = shell.clone();
        move |text| {
            edit(&shell, |input| {
                if let Input::NewTable(f) = input {
                    f.schema = text.to_string();
                }
            })
        }
    });
    g.on_add_column({
        let shell = shell.clone();
        move || {
            edit(&shell, |input| {
                if let Input::NewTable(f) = input {
                    f.add_column();
                }
            });
            sync_columns(&shell);
        }
    });
    g.on_remove_column({
        let shell = shell.clone();
        move |index| {
            edit_column(&shell, index, false, |f, i| f.remove_column(i));
            sync_columns(&shell);
        }
    });
    g.on_column_name({
        let shell = shell.clone();
        move |i, text| {
            edit_column(&shell, i, false, |f, i| {
                f.columns[i].name = text.to_string()
            })
        }
    });
    g.on_column_kind({
        let shell = shell.clone();
        move |i, kind| {
            edit_column(&shell, i, true, |f, i| {
                f.columns[i].kind = usize::try_from(kind).unwrap_or(0)
            })
        }
    });
    g.on_column_precision({
        let shell = shell.clone();
        move |i, text| {
            edit_column(&shell, i, false, |f, i| {
                f.columns[i].precision = text.to_string()
            })
        }
    });
    g.on_column_scale({
        let shell = shell.clone();
        move |i, text| {
            edit_column(&shell, i, false, |f, i| {
                f.columns[i].scale = text.to_string()
            })
        }
    });
    g.on_column_nullable({
        let shell = shell.clone();
        move |i, on| edit_column(&shell, i, true, |f, i| f.set_nullable(i, on))
    });
    g.on_column_default({
        let shell = shell.clone();
        move |i, text| {
            edit_column(&shell, i, false, |f, i| {
                f.columns[i].default = text.to_string()
            })
        }
    });
    g.on_column_primary_key({
        let shell = shell.clone();
        move |i, on| edit_column(&shell, i, true, |f, i| f.set_primary_key(i, on))
    });
    g.on_apply({
        let shell = shell.clone();
        move || apply(&shell)
    });
    g.on_cancel({
        let shell = shell.clone();
        move || cancel(&shell)
    });

    let n = ui.global::<crate::app::NavState>();
    n.on_drop_relation({
        let shell = shell.clone();
        move |i| relation_sheet(&shell, i, RelationChange::Drop)
    });
    n.on_empty_relation({
        let shell = shell.clone();
        move |i| relation_sheet(&shell, i, RelationChange::Empty)
    });
    n.on_rename_relation({
        let shell = shell.clone();
        move |i| relation_sheet(&shell, i, RelationChange::Rename { to: String::new() })
    });
    n.on_drop_database({
        let shell = shell.clone();
        move |i| drop_database(&shell, i)
    });
    n.on_drop_selected({
        let shell = shell.clone();
        move || drop_selected(&shell)
    });
    wire_structure(ui, shell);
}

/// Edits the open column sheet; ignored when another kind of sheet is open.
fn edit_column_sheet(shell: &Rc<Shell>, f: impl FnOnce(&mut ColumnOp)) {
    edit(shell, |input| {
        if let Input::Column(c) = input {
            f(&mut c.op);
        }
    });
}

fn edit_index_sheet(shell: &Rc<Shell>, f: impl FnOnce(&mut IndexOp)) {
    edit(shell, |input| {
        if let Input::Index(i) = input {
            f(&mut i.op);
        }
    });
}

fn edit_constraint_sheet(shell: &Rc<Shell>, f: impl FnOnce(&mut ConstraintSheet)) {
    edit(shell, |input| {
        if let Input::Constraint(c) = input {
            f(c);
        }
    });
}

fn pick(i: i32) -> usize {
    usize::try_from(i).unwrap_or(0)
}

/// A picked "Choose…" (0) is no column; `n` is column `n - 1`.
fn chosen(i: i32) -> Option<usize> {
    usize::try_from(i).ok().and_then(|n| n.checked_sub(1))
}

fn wire_structure(ui: &AppWindow, shell: &Rc<Shell>) {
    ui.global::<StructureState>().on_menu_action({
        let shell = shell.clone();
        move |action| menu_action(&shell, action.as_str())
    });

    let c = ui.global::<ColumnUi>();
    c.on_name_edited({
        let shell = shell.clone();
        move |t| {
            let t = t.to_string();
            edit_column_sheet(&shell, |op| match op {
                ColumnOp::Add(d) => d.name = t,
                ColumnOp::Rename { to, .. } => *to = t,
                _ => {}
            })
        }
    });
    c.on_kind_picked({
        let shell = shell.clone();
        move |k| {
            edit_column_sheet(&shell, |op| {
                if let ColumnOp::Add(d) = op {
                    d.kind = pick(k);
                }
            })
        }
    });
    c.on_precision_edited({
        let shell = shell.clone();
        move |t| {
            let t = t.to_string();
            edit_column_sheet(&shell, |op| match op {
                ColumnOp::Add(d) => d.precision = t,
                ColumnOp::Edit(e) => e.precision = t,
                _ => {}
            })
        }
    });
    c.on_scale_edited({
        let shell = shell.clone();
        move |t| {
            let t = t.to_string();
            edit_column_sheet(&shell, |op| match op {
                ColumnOp::Add(d) => d.scale = t,
                ColumnOp::Edit(e) => e.scale = t,
                _ => {}
            })
        }
    });
    c.on_nullable_toggled({
        let shell = shell.clone();
        move |on| {
            edit_column_sheet(&shell, |op| {
                if let ColumnOp::Add(d) = op {
                    d.nullable = on;
                }
            })
        }
    });
    c.on_default_edited({
        let shell = shell.clone();
        move |t| {
            let t = t.to_string();
            edit_column_sheet(&shell, |op| match op {
                ColumnOp::Add(d) => d.default = t,
                ColumnOp::Edit(e) => e.default_text = t,
                _ => {}
            })
        }
    });
    c.on_edit_kind_picked({
        let shell = shell.clone();
        move |k| {
            edit_column_sheet(&shell, |op| {
                if let ColumnOp::Edit(e) = op {
                    e.kind = pick(k);
                }
            })
        }
    });
    c.on_edit_nullable_picked({
        let shell = shell.clone();
        move |k| {
            edit_column_sheet(&shell, |op| {
                if let ColumnOp::Edit(e) = op {
                    e.nullable = pick(k).min(2);
                }
            })
        }
    });
    c.on_edit_default_picked({
        let shell = shell.clone();
        move |k| {
            edit_column_sheet(&shell, |op| {
                if let ColumnOp::Edit(e) = op {
                    e.pick_default(pick(k));
                }
            })
        }
    });

    let i = ui.global::<IndexUi>();
    i.on_name_edited({
        let shell = shell.clone();
        move |t| {
            let t = t.to_string();
            edit_index_sheet(&shell, |op| {
                if let IndexOp::Create { name, .. } = op {
                    *name = t;
                }
            })
        }
    });
    i.on_unique_toggled({
        let shell = shell.clone();
        move |on| {
            edit_index_sheet(&shell, |op| {
                if let IndexOp::Create { unique, .. } = op {
                    *unique = on;
                }
            })
        }
    });
    i.on_method_picked({
        let shell = shell.clone();
        move |m| {
            edit_index_sheet(&shell, |op| {
                if let IndexOp::Create { method, .. } = op {
                    *method = pick(m);
                }
            })
        }
    });
    i.on_row_column_picked({
        let shell = shell.clone();
        move |row, col| {
            edit_index_sheet(&shell, |op| {
                if let IndexOp::Create { keys, .. } = op {
                    keys.set(pick(row), chosen(col));
                }
            })
        }
    });
    i.on_add_row({
        let shell = shell.clone();
        move || {
            edit_index_sheet(&shell, |op| {
                if let IndexOp::Create { keys, .. } = op {
                    keys.add();
                }
            })
        }
    });
    i.on_remove_row({
        let shell = shell.clone();
        move |row| {
            edit_index_sheet(&shell, |op| {
                if let IndexOp::Create { keys, .. } = op {
                    keys.remove(pick(row));
                }
            })
        }
    });

    let k = ui.global::<ConstraintUi>();
    k.on_name_edited({
        let shell = shell.clone();
        move |t| {
            let t = t.to_string();
            edit_constraint_sheet(&shell, |c| match &mut c.op {
                ConstraintOp::ForeignKey { name, .. }
                | ConstraintOp::Check { name, .. }
                | ConstraintOp::Unique { name, .. } => *name = t,
                ConstraintOp::Drop { .. } => {}
            })
        }
    });
    k.on_expression_edited({
        let shell = shell.clone();
        move |t| {
            let t = t.to_string();
            edit_constraint_sheet(&shell, |c| {
                if let ConstraintOp::Check { expression, .. } = &mut c.op {
                    *expression = t;
                }
            })
        }
    });
    k.on_row_column_picked({
        let shell = shell.clone();
        move |row, col| {
            edit_constraint_sheet(&shell, |c| match &mut c.op {
                ConstraintOp::ForeignKey { keys, .. } | ConstraintOp::Unique { keys, .. } => {
                    keys.set(pick(row), chosen(col))
                }
                _ => {}
            })
        }
    });
    k.on_row_other_edited({
        let shell = shell.clone();
        move |row, t| {
            let t = t.to_string();
            edit_constraint_sheet(&shell, |c| {
                if let ConstraintOp::ForeignKey { other_columns, .. } = &mut c.op
                    && let Some(slot) = other_columns.get_mut(pick(row))
                {
                    *slot = t;
                }
            })
        }
    });
    k.on_add_row({
        let shell = shell.clone();
        move || edit_constraint_sheet(&shell, |c| c.add_row())
    });
    k.on_remove_row({
        let shell = shell.clone();
        move |row| edit_constraint_sheet(&shell, |c| c.remove_row(pick(row)))
    });
    k.on_other_schema_edited({
        let shell = shell.clone();
        move |t| {
            let t = t.to_string();
            edit_constraint_sheet(&shell, |c| {
                if let ConstraintOp::ForeignKey { other_schema, .. } = &mut c.op {
                    *other_schema = t;
                }
            })
        }
    });
    k.on_other_table_edited({
        let shell = shell.clone();
        move |t| {
            let t = t.to_string();
            edit_constraint_sheet(&shell, |c| {
                if let ConstraintOp::ForeignKey { other_table, .. } = &mut c.op {
                    *other_table = t;
                }
            })
        }
    });
    k.on_on_delete_picked({
        let shell = shell.clone();
        move |a| {
            edit_constraint_sheet(&shell, |c| {
                if let ConstraintOp::ForeignKey { on_delete, .. } = &mut c.op {
                    *on_delete = pick(a).min(ACTIONS.len() - 1);
                }
            })
        }
    });
    k.on_on_update_picked({
        let shell = shell.clone();
        move |a| {
            edit_constraint_sheet(&shell, |c| {
                if let ConstraintOp::ForeignKey { on_update, .. } = &mut c.op {
                    *on_update = pick(a).min(ACTIONS.len() - 1);
                }
            })
        }
    });
}

/// Rebuilds the column rows from the plan after a row is added or removed.
fn sync_columns(shell: &Rc<Shell>) {
    let rows = match shell.ddl.plan.borrow().as_ref().map(|p| &p.input) {
        Some(Input::NewTable(f)) => f.columns.iter().map(column_row).collect(),
        _ => Vec::new(),
    };
    shell.ddl.columns.set_vec(rows);
}
