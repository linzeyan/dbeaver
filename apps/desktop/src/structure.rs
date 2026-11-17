//! The Structure tab: loads what the database says about the selected object, holds it per
//! tab, and projects it into `StructureState`.
//!
//! One task takes the connection's lane once and asks for the sections one after the other
//! (the drivers do not promise concurrent metadata calls), posting each answer to the UI
//! thread as it arrives. Each tab's state carries an `id`; an answer for a state that has
//! since been replaced (another object selected, tab closed) finds nothing and is dropped.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use dbconn::{
    ColumnInfo, ConstraintInfo, IndexInfo, InfoField, RelationKind, RelationshipInfo, RoutineInfo,
    SequenceInfo, TriggerInfo,
};
use dbengine::Connection;
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::app::{AppWindow, SectionRow, Shell, StructureState};
use crate::connect_ui::with_shell;
use crate::state::navigator::SelectedObject;
use crate::state::structure::{
    Data, Loaded, RelationData, RoutineData, SectionView, Selection, SequenceData, View,
    clean_info, view_of,
};
use crate::state::{TabId, ViewTab};

const NOTHING_SELECTED: &str = "Select a table, view, routine or sequence in the navigator.";

/// What one tab's pane holds.
pub struct TabStructure {
    /// Unique across the run; answers carry it.
    id: u64,
    conn: Arc<Connection>,
    target: SelectedObject,
    data: RefCell<Data>,
    selection: RefCell<Selection>,
    /// Changes whenever what the pane shows changes.
    revision: Cell<u64>,
}

#[derive(Default)]
pub struct Controller {
    tabs: RefCell<HashMap<TabId, Rc<TabStructure>>>,
    next: Cell<u64>,
    /// What the window's models were last filled from: (tab, revision, selected?).
    shown: Cell<Option<(TabId, u64, bool)>>,
}

impl Controller {
    fn get(&self, id: TabId) -> Option<Rc<TabStructure>> {
        self.tabs.borrow().get(&id).cloned()
    }

    fn fresh(&self) -> u64 {
        self.next.set(self.next.get() + 1);
        self.next.get()
    }

    /// What the tab's pane holds for the selected relation, and which rows are selected: what the
    /// Phase 14 menus act on. `None` when no relation is loaded in that tab.
    pub(crate) fn relation_snapshot(
        &self,
        tab: TabId,
    ) -> Option<(SelectedObject, RelationData, Selection)> {
        let ts = self.get(tab)?;
        let data = match &*ts.data.borrow() {
            Data::Relation(d) => d.clone(),
            _ => return None,
        };
        Some((ts.target.clone(), data, *ts.selection.borrow()))
    }

    /// Forgets what the tab loaded, so the next render reads it again. Used after DDL.
    pub(crate) fn invalidate(&self, tab: TabId) {
        self.tabs.borrow_mut().remove(&tab);
        self.shown.set(None);
    }
}

/// One section's answer, as it crosses from the runtime to the UI thread.
enum Part {
    Info(Loaded<Vec<InfoField>>),
    Columns(Loaded<Vec<ColumnInfo>>),
    Indexes(Loaded<Vec<IndexInfo>>),
    ForeignKeys(Loaded<Vec<RelationshipInfo>>),
    ReferencedBy(Loaded<Vec<RelationshipInfo>>),
    Constraints(Loaded<Vec<ConstraintInfo>>),
    Triggers(Loaded<Vec<TriggerInfo>>),
    Definition(Loaded<Option<String>>),
    Ddl(Loaded<String>),
    RoutineInfo(Loaded<Option<RoutineInfo>>),
    RoutineSource(Loaded<Option<String>>),
    SequenceInfo(Loaded<Option<SequenceInfo>>),
}

fn apply(data: &mut Data, part: Part) {
    match (data, part) {
        (Data::Relation(d), Part::Info(v)) => d.info = v,
        (Data::Relation(d), Part::Columns(v)) => d.columns = v,
        (Data::Relation(d), Part::Indexes(v)) => d.indexes = v,
        (Data::Relation(d), Part::ForeignKeys(v)) => d.foreign_keys = v,
        (Data::Relation(d), Part::ReferencedBy(v)) => d.referenced_by = v,
        (Data::Relation(d), Part::Constraints(v)) => d.constraints = v,
        (Data::Relation(d), Part::Triggers(v)) => d.triggers = v,
        (Data::Relation(d), Part::Definition(v)) => d.definition = v,
        (Data::Relation(d), Part::Ddl(v)) => d.ddl = v,
        (Data::Routine(d), Part::RoutineInfo(v)) => d.info = v,
        (Data::Routine(d), Part::RoutineSource(v)) => d.source = v,
        (Data::Sequence(d), Part::SequenceInfo(v)) => d.info = v,
        // A part for another kind of object cannot come from this tab's own load.
        _ => {}
    }
}

fn loaded<T>(r: dbconn::DbResult<T>) -> Loaded<T> {
    Loaded::from_result(r.map_err(|e| e.to_string()))
}

fn kind_label(kind: RelationKind) -> &'static str {
    match kind {
        RelationKind::Table => "table",
        RelationKind::View => "view",
        RelationKind::MaterializedView => "materialized view",
        RelationKind::ForeignTable => "foreign table",
        RelationKind::PartitionedTable => "partitioned table",
        RelationKind::Virtual => "virtual table",
        RelationKind::Unknown => "",
    }
}

fn heading_of(target: &SelectedObject) -> (String, String) {
    match target {
        SelectedObject::Relation { name, kind, .. } => (name.clone(), kind_label(*kind).into()),
        SelectedObject::Routine { id, .. } => (id.clone(), String::new()),
        SelectedObject::Sequence { name, .. } => (name.clone(), "sequence".into()),
    }
}

fn initial_data(target: &SelectedObject) -> Data {
    match target {
        SelectedObject::Relation { .. } => Data::Relation(RelationData::default()),
        SelectedObject::Routine { .. } => Data::Routine(RoutineData::default()),
        SelectedObject::Sequence { .. } => Data::Sequence(SequenceData::default()),
    }
}

/// Takes the lane once and asks for each section in turn, handing each answer to `send`.
async fn load(conn: Arc<Connection>, target: SelectedObject, send: impl Fn(Part)) {
    let _lane = conn.lane().await;
    let driver = conn.driver();
    match target {
        SelectedObject::Relation { schema, name, kind } => {
            let (s, r) = (schema.as_str(), name.as_str());
            send(Part::Info(loaded(driver.table_info(s, r).await)));
            send(Part::Columns(loaded(driver.columns(s, r).await)));
            send(Part::Indexes(loaded(driver.indexes(s, r).await)));
            send(Part::ForeignKeys(loaded(driver.foreign_keys(s, r).await)));
            send(Part::ReferencedBy(loaded(driver.referenced_by(s, r).await)));
            send(Part::Constraints(loaded(driver.constraints(s, r).await)));
            send(Part::Triggers(loaded(driver.triggers(s, r).await)));
            let is_view = matches!(kind, RelationKind::View | RelationKind::MaterializedView);
            send(Part::Definition(if is_view {
                loaded(driver.definition(s, r).await)
            } else {
                Loaded::Ready(None)
            }));
            if conn.dialect().is_some() {
                send(Part::Ddl(loaded(
                    dbengine::ops::structure::ddl(&conn, s, r).await,
                )));
            }
        }
        SelectedObject::Routine { schema, id, .. } => {
            send(Part::RoutineInfo(loaded(
                driver
                    .routines(&schema)
                    .await
                    .map(|all| all.into_iter().find(|r| r.id == id)),
            )));
            send(Part::RoutineSource(loaded(
                driver.routine_definition(&schema, &id).await,
            )));
        }
        SelectedObject::Sequence { schema, name } => {
            send(Part::SequenceInfo(loaded(
                driver
                    .sequences(&schema)
                    .await
                    .map(|all| all.into_iter().find(|s| s.name == name)),
            )));
        }
    }
}

/// Called from `Shell::render`: makes the active tab's pane agree with its selection, starting
/// a load when the Structure view is showing an object it has not loaded.
pub(crate) fn sync(shell: &Rc<Shell>) {
    let (live, active, conn, view, selected) = {
        let state = shell.state.borrow();
        let tab = state.tabs.active();
        (
            state.tabs.iter().map(|t| t.id).collect::<Vec<_>>(),
            tab.id,
            state.active_session().conn.clone(),
            tab.view,
            tab.selected.clone(),
        )
    };
    shell
        .structure
        .tabs
        .borrow_mut()
        .retain(|id, _| live.contains(id));

    let current = shell.structure.get(active);
    let stale = match (&current, &conn, &selected) {
        (Some(ts), Some(conn), Some(sel)) => !Arc::ptr_eq(&ts.conn, conn) || &ts.target != sel,
        (Some(_), _, _) => true,
        _ => false,
    };
    if stale {
        shell.structure.tabs.borrow_mut().remove(&active);
    }
    if view != ViewTab::Structure || shell.structure.get(active).is_some() {
        return;
    }
    let (Some(conn), Some(target)) = (conn, selected) else {
        return;
    };
    let ts = Rc::new(TabStructure {
        id: shell.structure.fresh(),
        conn: conn.clone(),
        data: RefCell::new(initial_data(&target)),
        target: target.clone(),
        selection: RefCell::new(Selection::default()),
        revision: Cell::new(shell.structure.fresh()),
    });
    shell.structure.tabs.borrow_mut().insert(active, ts.clone());
    let ui = shell.ui.clone();
    let id = ts.id;
    dbengine::runtime().spawn(load(conn, target, move |part| {
        let _ = ui.upgrade_in_event_loop(move |_| {
            with_shell(|shell| arrived(shell, active, id, part));
        });
    }));
}

fn arrived(shell: &Rc<Shell>, tab: TabId, id: u64, part: Part) {
    let Some(ts) = shell.structure.get(tab) else {
        return;
    };
    if ts.id != id {
        return;
    }
    if let Part::Info(Loaded::Ready(fields)) = &part {
        let (_, duplicates) = clean_info(fields);
        for label in duplicates {
            eprintln!("dbclient: structure: Info label {label:?} appears twice; keeping the first");
        }
    }
    apply(&mut ts.data.borrow_mut(), part);
    ts.revision.set(shell.structure.fresh());
    push(shell);
}

/// Which menu a section has (0 none): 1 Columns, 2 Indexes, 3 Constraints and Foreign Keys.
fn menu_of(id: &str, surface: &dbengine::Surface) -> i32 {
    match id {
        "columns" if surface.changes_columns => 1,
        "indexes" if surface.changes_indexes => 2,
        "constraints" | "foreign_keys" if surface.changes_constraints => 3,
        _ => 0,
    }
}

fn section_row(
    s: &SectionView,
    selected: Option<usize>,
    selectable: bool,
    menu: i32,
    drop_ok: bool,
    surface: &dbengine::Surface,
) -> SectionRow {
    let strings = |v: &[String]| -> ModelRc<SharedString> {
        ModelRc::from(Rc::new(VecModel::from(
            v.iter()
                .map(|x| SharedString::from(x.as_str()))
                .collect::<Vec<_>>(),
        )))
    };
    let rows: Vec<ModelRc<SharedString>> = s.rows.iter().map(|r| strings(r)).collect();
    SectionRow {
        id: s.id.into(),
        title: s.title.as_str().into(),
        headers: strings(&s.headers),
        rows: ModelRc::from(Rc::new(VecModel::from(rows))),
        has_text: s.text.is_some(),
        text: s.text.clone().unwrap_or_default().into(),
        message: s.message.as_str().into(),
        selected: selected.map_or(-1, |i| i as i32),
        selectable,
        copyable: s.id == "ddl" && s.text.is_some(),
        menu,
        menu_alter: surface.alters_columns,
        drop_ok,
    }
}

fn current_view(ts: &TabStructure) -> View {
    let (heading, kind) = heading_of(&ts.target);
    view_of(
        &ts.data.borrow(),
        &heading,
        &kind,
        ts.conn.dialect().is_some(),
    )
}

/// Pushes the active tab's pane into the window, when it has changed since the last push.
pub(crate) fn push(shell: &Rc<Shell>) {
    let Some(ui) = shell.ui.upgrade() else { return };
    let (tab, has_conn, selected) = {
        let state = shell.state.borrow();
        let t = state.tabs.active();
        (
            t.id,
            state.active_session().conn.is_some(),
            t.selected.is_some(),
        )
    };
    let ts = shell.structure.get(tab);
    let key = (tab, ts.as_ref().map_or(0, |t| t.revision.get()), selected);
    if shell.structure.shown.get() == Some(key) {
        return;
    }
    shell.structure.shown.set(Some(key));
    let g = ui.global::<StructureState>();
    let Some(ts) = ts else {
        g.set_heading("".into());
        g.set_subheading("".into());
        g.set_sections(ModelRc::default());
        g.set_message(if has_conn { NOTHING_SELECTED } else { "" }.into());
        return;
    };
    let view = current_view(&ts);
    let selection = *ts.selection.borrow();
    let surface = ts.conn.surface();
    let indexes = match &*ts.data.borrow() {
        Data::Relation(RelationData {
            indexes: Loaded::Ready(all),
            ..
        }) => all.clone(),
        _ => Vec::new(),
    };
    let rows: Vec<SectionRow> = view
        .sections
        .iter()
        .map(|s| {
            let selectable = matches!(s.id, "columns" | "indexes" | "constraints" | "foreign_keys")
                && !s.rows.is_empty();
            let chosen = selection.of(s.id);
            // The key's own index is dropped by dropping the key, so its Drop is drawn disabled.
            let drop_ok = match (s.id, chosen) {
                (_, None) => false,
                ("indexes", Some(i)) => indexes.get(i).is_some_and(crate::ddl::indexes::can_drop),
                _ => true,
            };
            section_row(
                s,
                chosen,
                selectable,
                menu_of(s.id, &surface),
                drop_ok,
                &surface,
            )
        })
        .collect();
    g.set_heading(view.heading.as_str().into());
    g.set_subheading(view.subheading.as_str().into());
    g.set_sections(ModelRc::from(Rc::new(VecModel::from(rows))));
    g.set_message("".into());
}

fn row_clicked(shell: &Rc<Shell>, section: i32, row: i32) {
    let tab = shell.state.borrow().tabs.active().id;
    let Some(ts) = shell.structure.get(tab) else {
        return;
    };
    let view = current_view(&ts);
    let (Ok(section), Ok(row)) = (usize::try_from(section), usize::try_from(row)) else {
        return;
    };
    let Some(s) = view.sections.get(section) else {
        return;
    };
    ts.selection.borrow_mut().click(s.id, row, s.rows.len());
    ts.revision.set(shell.structure.fresh());
    push(shell);
}

fn copy_ddl(shell: &Rc<Shell>) {
    let tab = shell.state.borrow().tabs.active().id;
    let Some(ts) = shell.structure.get(tab) else {
        return;
    };
    let text = match &*ts.data.borrow() {
        Data::Relation(RelationData {
            ddl: Loaded::Ready(t),
            ..
        }) => t.clone(),
        _ => return,
    };
    let copied = arboard::Clipboard::new().and_then(|mut c| c.set_text(text));
    if let Err(e) = copied {
        eprintln!("dbclient: could not copy the DDL: {e}");
    }
}

pub fn wire(ui: &AppWindow, shell: &Rc<Shell>) {
    let g = ui.global::<StructureState>();
    g.on_row_clicked({
        let shell = shell.clone();
        move |section, row| row_clicked(&shell, section, row)
    });
    g.on_copy_ddl({
        let shell = shell.clone();
        move || copy_ddl(&shell)
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::structure::relation_view;
    use dbengine::ConnectRequest;
    use std::time::Duration;

    async fn run(conn: &Connection, sql: &str) {
        let mut stream = conn.driver().query(sql, 64).await.unwrap();
        while stream.next_batch().await.unwrap().is_some() {}
    }

    #[tokio::test]
    async fn sqlite_table_loads_into_the_expected_sections() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.db");
        std::fs::File::create(&path).unwrap();
        let conn = Arc::new(
            Connection::open(ConnectRequest {
                url: format!("sqlite://{}", path.display()),
                bastion: None,
                timeout: Some(Duration::from_secs(10)),
            })
            .await
            .unwrap(),
        );
        run(&conn, "CREATE TABLE parent (id INTEGER PRIMARY KEY)").await;
        run(
            &conn,
            "CREATE TABLE child (id INTEGER PRIMARY KEY, pid INTEGER REFERENCES parent(id), \
             qty INTEGER CHECK (qty > 0), name TEXT UNIQUE)",
        )
        .await;
        run(&conn, "CREATE INDEX child_name ON child(name)").await;

        let text = dbengine::ops::structure::ddl(&conn, "main", "child")
            .await
            .unwrap();
        assert!(text.contains("CREATE TABLE"), "{text}");
        // SQLite keeps CHECK only in the CREATE text, so that is where it must show.
        assert!(text.contains("CHECK"), "{text}");

        let parts = std::sync::Mutex::new(Vec::new());
        load(
            conn.clone(),
            SelectedObject::Relation {
                schema: "main".into(),
                name: "child".into(),
                kind: RelationKind::Table,
            },
            |p| parts.lock().unwrap().push(p),
        )
        .await;
        let mut data = Data::Relation(RelationData::default());
        for p in parts.into_inner().unwrap() {
            apply(&mut data, p);
        }
        let Data::Relation(d) = data else { panic!() };
        let v = relation_view("child", "table", &d, conn.dialect().is_some());
        let rows = |id: &str| v.sections.iter().find(|s| s.id == id).unwrap().rows.len();
        assert_eq!(rows("columns"), 4);
        assert_eq!(rows("foreign_keys"), 1);
        // The driver reports UNIQUE only; it does not parse CHECK out of the CREATE text.
        assert_eq!(rows("constraints"), 1, "the UNIQUE");
        assert!(rows("indexes") >= 1);
        assert_eq!(rows("referenced_by"), 0);
        // The primary-key column carries the badge.
        let columns = v.sections.iter().find(|s| s.id == "columns").unwrap();
        assert_eq!(columns.rows[0][0], "PK");
        assert!(v.sections.iter().any(|s| s.id == "ddl" && s.text.is_some()));

        // The parent sees the child's key pointing at it.
        let parts = std::sync::Mutex::new(Vec::new());
        load(
            conn.clone(),
            SelectedObject::Relation {
                schema: "main".into(),
                name: "parent".into(),
                kind: RelationKind::Table,
            },
            |p| parts.lock().unwrap().push(p),
        )
        .await;
        let mut data = Data::Relation(RelationData::default());
        for p in parts.into_inner().unwrap() {
            apply(&mut data, p);
        }
        let Data::Relation(d) = data else { panic!() };
        let v = relation_view("parent", "table", &d, true);
        assert_eq!(
            v.sections
                .iter()
                .find(|s| s.id == "referenced_by")
                .unwrap()
                .rows
                .len(),
            1
        );
    }
}
