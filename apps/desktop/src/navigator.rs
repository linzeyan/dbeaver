//! The sidebar tree of the active tab: loads through the bridge and pushes rows to Slint.
//!
//! The rules (what is visible, how the filter narrows, what a stale result is) live in
//! `state::navigator` and are unit tested there. This file only starts the loads, applies
//! their answers on the UI thread, and projects the result into `NavState`.
//!
//! The tree belongs to the connection, so loads are keyed by `SessionId`. A result is applied
//! only if its ticket is still the latest for what it loads, and only if its session still exists: a newer expand, a Refresh, a database switch or a closed tab each
//! make an older answer find nothing to apply to.

use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use dbconn::{Capabilities, DatabaseInfo, RelationInfo, RoutineInfo, SchemaInfo, SequenceInfo};
use dbengine::{ConnectRequest, Connection};
use slint::{ComponentHandle, SharedString};

use crate::app::{AppWindow, NavRow, NavState, Shell};
use crate::bridge;
use crate::connect_ui::{self, Action, with_shell};
use crate::state::SessionId;
use crate::state::navigator::{Loaded, Node, NodeKind, Ticket, container_noun, load_failed};
use crate::state::sessions::{Dial, Link, Notice};
use crate::store::connections as store;
use crate::store::paths;
use dbconn::RelationKind;

type Roots = (Option<Vec<DatabaseInfo>>, Vec<SchemaInfo>);

/// What a row looks like to the `.slint` side. Kept in step with `icon()` there.
fn kind_code(kind: &NodeKind) -> i32 {
    match kind {
        NodeKind::Database { current: true } => 0,
        NodeKind::Database { current: false } => 1,
        NodeKind::Schema => 2,
        NodeKind::Relation(RelationKind::View) => 4,
        NodeKind::Relation(RelationKind::MaterializedView) => 5,
        NodeKind::Relation(_) => 3,
        NodeKind::RoutineGroup => 6,
        NodeKind::Routine => 7,
        NodeKind::SequenceGroup => 8,
        NodeKind::Sequence => 9,
        NodeKind::TableGroup => 10,
        NodeKind::ViewGroup => 11,
    }
}

fn capitalised(word: &str) -> String {
    let mut chars = word.chars();
    chars
        .next()
        .map(|c| c.to_uppercase().collect::<String>() + chars.as_str())
        .unwrap_or_default()
}

fn count_text(count: usize) -> String {
    if count == 1 {
        "1 object".into()
    } else {
        format!("{count} objects")
    }
}

/// Projects the active tab's tree into the window.
pub(crate) fn render(shell: &Shell, ui: &AppWindow) {
    let state = shell.state.borrow();
    let tab = state.tabs.active();
    let session = state.active_session();
    let g = ui.global::<NavState>();
    // The menu item names the level this connection calls it.
    let noun = session
        .conn
        .as_ref()
        .map(|c| container_noun(&c.driver().capabilities(), true))
        .unwrap_or("schemas");
    ui.set_system_label(format!("Show System {}", capitalised(noun)).into());
    ui.set_show_system(state.show_system);
    let Some(conn) = &session.conn else {
        shell.nav_nodes.borrow_mut().clear();
        shell.nav_rows.set_vec(Vec::<NavRow>::new());
        g.set_message(SharedString::new());
        g.set_error(SharedString::new());
        g.set_count_text(SharedString::new());
        g.set_busy(false);
        g.set_can_write(false);
        g.set_can_change_relations(false);
        g.set_can_change_databases(false);
        g.set_schema_is_database(false);
        g.set_can_drop_selected(false);
        return;
    };
    let caps = conn.driver().capabilities();
    let surface = conn.surface();
    g.set_can_write(surface.writes_statements);
    g.set_can_change_relations(surface.writes_statements && surface.changes_relations);
    g.set_can_change_databases(surface.writes_statements && surface.changes_databases);
    g.set_schema_is_database(caps.schema_is_the_database);
    g.set_can_drop_selected(
        surface.changes_relations
            && matches!(
                tab.selected,
                Some(crate::state::navigator::SelectedObject::Relation { .. })
            ),
    );
    let show = state.show_system;
    let nodes = session.nav.rows(
        &session.nav.filter,
        show,
        &caps,
        session.conn.as_ref().is_some_and(|c| c.dialect().is_some()),
    );
    let rows: Vec<NavRow> = nodes
        .iter()
        .map(|n| NavRow {
            label: n.label.as_str().into(),
            depth: n.depth as i32,
            kind: kind_code(&n.kind),
            count: n.count as i32,
            expanded: n.expanded,
            expandable: n.expandable(),
            selected: n.object().is_some() && n.object() == tab.selected,
        })
        .collect();
    g.set_message(
        session
            .nav
            .empty_message(&session.nav.filter, show, &caps, nodes.len())
            .unwrap_or_default()
            .into(),
    );
    g.set_error(session.nav.error.clone().unwrap_or_default().into());
    g.set_count_text(count_text(session.nav.object_count(show)).into());
    g.set_busy(session.nav.busy());
    if g.get_filter().as_str() != session.nav.filter {
        g.set_filter(session.nav.filter.as_str().into());
    }
    *shell.nav_nodes.borrow_mut() = nodes;
    shell.nav_rows.set_vec(rows);
}

// ---- loading --------------------------------------------------------------------------------

async fn fetch_roots(conn: Arc<Connection>, forget: bool) -> Result<Roots, String> {
    if forget {
        conn.names().forget().await;
    }
    let driver = conn.driver();
    let dbs = driver.databases().await.map_err(|e| e.to_string())?;
    let schemas = driver.schemas().await.map_err(|e| e.to_string())?;
    Ok((dbs, schemas))
}

/// Loads the database and schema lists of `session`, then reloads whatever schemas were open.
/// `forget` also clears the completion cache (Refresh).
pub(crate) fn load_roots(shell: &Rc<Shell>, session: SessionId, forget: bool) {
    let started = {
        let mut state = shell.state.borrow_mut();
        state.sessions.get_mut(session).and_then(|t| {
            let conn = t.conn.clone()?;
            Some((conn, t.nav.begin_roots()))
        })
    };
    let Some((conn, ticket)) = started else {
        return;
    };
    shell.render();
    let Some(ui) = shell.ui.upgrade() else { return };
    bridge::spawn(
        &ui.as_weak(),
        fetch_roots(conn, forget),
        move |_ui, result: Result<Roots, String>| {
            with_shell(|shell| roots_arrived(shell, session, ticket, result));
        },
    );
}

fn roots_arrived(
    shell: &Rc<Shell>,
    session: SessionId,
    ticket: Ticket,
    result: Result<Roots, String>,
) {
    let reload = {
        let mut state = shell.state.borrow_mut();
        // A closed tab's session is gone: the answer is dropped.
        let Some(t) = state.sessions.get_mut(session) else {
            return;
        };
        match result {
            Ok((dbs, schemas)) => {
                if !t.nav.finish_roots(ticket, dbs, schemas) {
                    return;
                }
                t.nav.expanded_schemas()
            }
            Err(message) => {
                t.nav.fail_roots(ticket, message);
                Vec::new()
            }
        }
    };
    for schema in &reload {
        load_schema(shell, session, schema);
    }
    shell.render();
}

struct Fetched {
    relations: Result<Vec<RelationInfo>, String>,
    routines: Result<Vec<RoutineInfo>, String>,
    sequences: Result<Vec<SequenceInfo>, String>,
}

/// One schema's relations, routines and sequences in one go. Routines and sequences are
/// only asked for when the connection says it reports them.
async fn fetch_children(conn: Arc<Connection>, schema: String, caps: Capabilities) -> Fetched {
    let driver = conn.driver();
    let relations = driver.relations(&schema).await.map_err(|e| e.to_string());
    let routines = if caps.reports_routines {
        driver.routines(&schema).await.map_err(|e| e.to_string())
    } else {
        Ok(Vec::new())
    };
    let sequences = if caps.reports_sequences {
        driver.sequences(&schema).await.map_err(|e| e.to_string())
    } else {
        Ok(Vec::new())
    };
    Fetched {
        relations,
        routines,
        sequences,
    }
}

/// Loads `schema`'s children for `session`. A newer call for the same schema supersedes this one.
pub(crate) fn load_schema(shell: &Rc<Shell>, session: SessionId, schema: &str) {
    let started = {
        let mut state = shell.state.borrow_mut();
        state.sessions.get_mut(session).and_then(|t| {
            let conn = t.conn.clone()?;
            Some((conn, t.nav.begin_load(schema)))
        })
    };
    let Some((conn, ticket)) = started else {
        return;
    };
    let caps = conn.driver().capabilities();
    shell.render();
    let Some(ui) = shell.ui.upgrade() else { return };
    let name = schema.to_owned();
    bridge::spawn(
        &ui.as_weak(),
        fetch_children(conn, name.clone(), caps),
        move |_ui, fetched: Fetched| {
            with_shell(|shell| children_arrived(shell, session, ticket, &name, caps, fetched));
        },
    );
}

fn children_arrived(
    shell: &Rc<Shell>,
    session: SessionId,
    ticket: Ticket,
    schema: &str,
    caps: Capabilities,
    fetched: Fetched,
) {
    {
        let mut state = shell.state.borrow_mut();
        let Some(t) = state.sessions.get_mut(session) else {
            return;
        };
        let Fetched {
            relations,
            routines,
            sequences,
        } = fetched;
        match relations {
            Err(message) => {
                t.nav
                    .fail_load(ticket, schema, load_failed(&caps, schema, &message));
            }
            Ok(relations) => {
                // The relations are what the tree is for; a routines or sequences failure
                // does not hide them, it is said above the tree instead.
                let mut problem = None;
                let routines = routines.unwrap_or_else(|m| {
                    problem = Some(m);
                    Vec::new()
                });
                let sequences = sequences.unwrap_or_else(|m| {
                    problem = Some(m);
                    Vec::new()
                });
                let loaded: Loaded = (relations, routines, sequences);
                if t.nav.finish_load(ticket, schema, loaded)
                    && let Some(message) = problem
                {
                    t.nav.error = Some(load_failed(&caps, schema, &message));
                }
            }
        }
    }
    shell.render();
}

/// Called when a session has just got a connection: starts it with an empty tree and loads it.
pub(crate) fn connected(shell: &Rc<Shell>, session: SessionId) {
    let conn = {
        let mut state = shell.state.borrow_mut();
        let show = state.show_system;
        let Some(s) = state.sessions.get_mut(session) else {
            return;
        };
        s.nav.reset();
        // A connection that is new has not been asked anything yet.
        s.health = crate::state::sessions::Health::Unknown;
        let conn = s.conn.clone().map(|c| (c, show));
        // A restored tab gets back the object it had selected; nothing else is restored.
        for t in state.tabs.iter_mut().filter(|t| t.session == session) {
            t.selected = t.restore.take().and_then(|r| r.selected);
        }
        conn
    };
    if let Some((conn, true)) = conn {
        // The completion cache starts out hiding system schemas; this tab's is told otherwise.
        dbengine::runtime().spawn(async move { conn.names().set_include_system(true).await });
    }
    load_roots(shell, session, false);
}

// ---- events ---------------------------------------------------------------------------------

pub(crate) fn node_at(shell: &Shell, index: i32) -> Option<Node> {
    shell
        .nav_nodes
        .borrow()
        .get(usize::try_from(index).ok()?)
        .cloned()
}

fn toggle_node(shell: &Rc<Shell>, node: &Node) {
    let (session, load) = {
        let mut state = shell.state.borrow_mut();
        let t = state.active_session_mut();
        let opened = t.nav.toggle(&node.path);
        let load = opened && node.kind == NodeKind::Schema && !t.nav.is_loaded(&node.name);
        (t.id, load)
    };
    if load {
        load_schema(shell, session, &node.name);
    } else {
        shell.render();
    }
}

fn select(shell: &Rc<Shell>, index: i32) {
    let Some(node) = node_at(shell, index) else {
        return;
    };
    // Databases, schemas and groups are not objects: clicking one leaves the selection be.
    if let Some(object) = node.object() {
        // Another table would drop the staged rows of this one without asking.
        let differs = shell.state.borrow().tabs.active().selected.as_ref() != Some(&object);
        if differs && let Some(message) = crate::editing::selection_refusal(shell) {
            crate::editing::say(shell, message, true);
            return;
        }
        shell.update(|s| s.tabs.select(object));
    }
}

fn double_click(shell: &Rc<Shell>, index: i32) {
    let Some(node) = node_at(shell, index) else {
        return;
    };
    match node.kind {
        NodeKind::Database { current: false } => switch_to(shell, &node),
        _ if node.expandable() => toggle_node(shell, &node),
        _ => {}
    }
}

pub(crate) fn dial_request(dial: &Dial, database: &str) -> Result<ConnectRequest, String> {
    let mut settings = dial.settings.clone();
    settings.database = database.to_owned();
    let bastion = if settings.is_file() {
        None
    } else {
        let known_hosts = paths::known_hosts();
        match store::ssh_fields(&settings, &dial.ssh_secret, &known_hosts) {
            None => None,
            Some(fields) => Some(dbengine::ssh::bastion(&fields)?),
        }
    };
    let timeout = u64::try_from(settings.timeout_seconds)
        .ok()
        .filter(|s| *s > 0)
        .map(Duration::from_secs);
    Ok(ConnectRequest {
        url: store::connection_url(&settings, &dial.password),
        bastion,
        timeout,
    })
}

pub(crate) fn say(shell: &Rc<Shell>, session: SessionId, message: String) {
    shell.update(|s| {
        if let Some(t) = s.sessions.get_mut(session) {
            t.nav.error = Some(message);
        }
    });
}

/// "Switch to X": moves the session where the driver can, and otherwise opens the same saved
/// settings on the other database and swaps the tab's connection.
fn switch_to(shell: &Rc<Shell>, node: &Node) {
    let NodeKind::Database { current: false } = node.kind else {
        return;
    };
    let database = node.name.clone();
    let prepared = {
        let state = shell.state.borrow();
        let t = state.active_session();
        t.conn.clone().zip(t.dial.clone()).map(|(c, d)| {
            let caps = c.driver().capabilities();
            (t.id, c, d, caps, state.can_redial(state.tabs.active().id))
        })
    };
    let Some((session, conn, dial, caps, can_redial)) = prepared else {
        return;
    };
    let Some(ui) = shell.ui.upgrade() else { return };

    if caps.switches_database {
        let number = {
            let mut state = shell.state.borrow_mut();
            let Some(t) = state.sessions.get_mut(session) else {
                return;
            };
            t.nav.begin_redial()
        };
        let name = database.clone();
        bridge::spawn(
            &ui.as_weak(),
            async move {
                conn.driver()
                    .use_database(&name)
                    .await
                    .map_err(|e| e.to_string())
            },
            move |_ui, result: Result<(), String>| {
                with_shell(|shell| moved(shell, session, number, &database, result))
            },
        );
        return;
    }

    if let Err(message) = can_redial {
        say(shell, session, message);
        return;
    }
    let request = match dial_request(&dial, &database) {
        Ok(request) => request,
        Err(message) => return say(shell, session, message),
    };
    let number = {
        let mut state = shell.state.borrow_mut();
        let Some(t) = state.sessions.get_mut(session) else {
            return;
        };
        t.nav.error = None;
        t.nav.begin_redial()
    };
    shell.render();
    bridge::spawn(
        &ui.as_weak(),
        open(request),
        move |_ui, result: Result<Arc<Connection>, String>| {
            with_shell(|shell| redialed(shell, session, number, dial, &database, result))
        },
    );
}

pub(crate) async fn open(request: ConnectRequest) -> Result<Arc<Connection>, String> {
    Connection::open(request)
        .await
        .map(Arc::new)
        .map_err(|e| e.to_string())
}

/// `use_database` answered: the session is on the new database, the tree starts over.
fn moved(
    shell: &Rc<Shell>,
    session: SessionId,
    number: u64,
    database: &str,
    result: Result<(), String>,
) {
    {
        let mut state = shell.state.borrow_mut();
        let Some(t) = state.sessions.get_mut(session) else {
            return;
        };
        if !t.nav.redial_is_current(number) {
            return;
        }
        match result {
            Err(message) => t.nav.error = Some(message),
            Ok(()) => {
                if let Some(dial) = &mut t.dial {
                    dial.settings.database = database.to_owned();
                }
                t.nav.reset();
                clear_selection(&mut state, session);
            }
        }
    }
    shell.render();
    load_roots(shell, session, true);
}

/// The tree starts over, so what was selected in it is no longer there.
fn clear_selection(state: &mut crate::state::AppState, session: SessionId) {
    for t in state.tabs.iter_mut().filter(|t| t.session == session) {
        t.selected = None;
    }
}

/// The new connection is open: it replaces the session's, and the old one is dropped with it.
fn redialed(
    shell: &Rc<Shell>,
    session: SessionId,
    number: u64,
    mut dial: Dial,
    database: &str,
    result: Result<Arc<Connection>, String>,
) {
    {
        let mut state = shell.state.borrow_mut();
        let show = state.show_system;
        let Some(t) = state.sessions.get_mut(session) else {
            return;
        };
        if !t.nav.redial_is_current(number) {
            return;
        }
        match result {
            Err(message) => t.nav.error = Some(message),
            Ok(conn) => {
                if show {
                    let names = conn.clone();
                    dbengine::runtime()
                        .spawn(async move { names.names().set_include_system(true).await });
                }
                dial.settings.database = database.to_owned();
                t.dial = Some(dial);
                t.conn = Some(conn);
                t.health = crate::state::sessions::Health::Unknown;
                t.nav.reset();
                clear_selection(&mut state, session);
            }
        }
    }
    shell.render();
    load_roots(shell, session, false);
}

/// "Open in New Tab": the same settings on `node`'s database, in a tab of its own.
fn open_in_new_tab(shell: &Rc<Shell>, node: &Node) {
    let NodeKind::Database { .. } = node.kind else {
        return;
    };
    let database = node.name.clone();
    let source = {
        let state = shell.state.borrow();
        let t = state.active_session();
        t.dial
            .clone()
            .map(|d| (d, t.title.clone(), t.color, t.safety, t.saved))
    };
    let Some((dial, title, color, safety, saved)) = source else {
        return;
    };
    let request = match dial_request(&dial, &database) {
        Ok(request) => request,
        Err(message) => return say(shell, shell.state.borrow().active_session().id, message),
    };
    let Some(ui) = shell.ui.upgrade() else { return };
    let session = {
        let mut state = shell.state.borrow_mut();
        let id = state.add_tab();
        if let Some(t) = state.session_of_mut(id) {
            t.busy = true;
            t.title = title;
            t.color = color;
            t.safety = safety;
            t.saved = saved;
            t.notice = Notice::Progress("Connecting…".into());
            t.id
        } else {
            return;
        }
    };
    shell.render();
    let mut dial = dial;
    dial.settings.database = database;
    bridge::spawn(
        &ui.as_weak(),
        open(request),
        move |_ui, result: Result<Arc<Connection>, String>| {
            with_shell(|shell| match result {
                Err(message) => connect_ui::fail(shell, session, Action::Connect, message),
                Ok(conn) => {
                    shell.update(|s| {
                        if let Some(t) = s.sessions.get_mut(session) {
                            t.busy = false;
                            t.conn = Some(conn);
                            t.dial = Some(dial);
                            t.link = Link::Connected;
                            t.notice = Notice::None;
                        }
                    });
                    connected(shell, session);
                }
            })
        },
    );
}

/// View ▸ Show System Schemas: flips the Sidebar setting (saved, and told to every connection's
/// completion cache, which keeps its own copy).
pub(crate) fn toggle_show_system(shell: &Rc<Shell>) {
    let show = !shell.settings.borrow().show_system_schemas;
    crate::settings_ui::set_show_system(shell, show);
}

pub fn wire(ui: &AppWindow, shell: &Rc<Shell>) {
    let g = ui.global::<NavState>();
    g.set_rows(slint::ModelRc::from(shell.nav_rows.clone()));
    g.on_row_clicked({
        let shell = shell.clone();
        move |index| select(&shell, index)
    });
    g.on_row_toggled({
        let shell = shell.clone();
        move |index| {
            if let Some(node) = node_at(&shell, index) {
                toggle_node(&shell, &node);
            }
        }
    });
    g.on_row_double_clicked({
        let shell = shell.clone();
        move |index| double_click(&shell, index)
    });
    g.on_switch_to({
        let shell = shell.clone();
        move |index| {
            if let Some(node) = node_at(&shell, index) {
                switch_to(&shell, &node);
            }
        }
    });
    g.on_open_in_new_tab({
        let shell = shell.clone();
        move |index| {
            if let Some(node) = node_at(&shell, index) {
                open_in_new_tab(&shell, &node);
            }
        }
    });
    g.on_filter_edited({
        let shell = shell.clone();
        move |text| shell.update(|s| s.active_session_mut().nav.filter = text.to_string())
    });
    g.on_refresh({
        let shell = shell.clone();
        move || {
            let session = shell.state.borrow().active_session().id;
            load_roots(&shell, session, true);
        }
    });
    ui.on_toggle_show_system({
        let shell = shell.clone();
        move || toggle_show_system(&shell)
    });
}

// ---- headless probe -------------------------------------------------------------------------

/// `dbclient --probe-navigator <url>`: connects, loads databases, schemas and the first
/// schema's children through the same state the window uses, and returns
/// `schemas=<n> relations=<n>`. System schemas are not counted, as in the tree's default;
/// the key stays `schemas` even where the engine calls them databases, so scripts can parse it.
pub fn probe(url: &str) -> Result<String, String> {
    use crate::state::navigator::NavigatorState;

    dbengine::runtime().block_on(async {
        let conn = Arc::new(
            Connection::open(ConnectRequest {
                url: url.to_owned(),
                bastion: None,
                timeout: Some(Duration::from_secs(10)),
            })
            .await
            .map_err(|e| e.to_string())?,
        );
        let caps = conn.driver().capabilities();
        let mut nav = NavigatorState::default();
        let ticket = nav.begin_roots();
        let (dbs, schemas) = fetch_roots(conn.clone(), false).await?;
        nav.finish_roots(ticket, dbs, schemas);

        let mut relation_count = 0;
        if let Some(schema) = nav.first_visible_schema(false).map(str::to_owned) {
            let ticket = nav.begin_load(&schema);
            let fetched = fetch_children(conn.clone(), schema.clone(), caps).await;
            let relations = fetched
                .relations
                .map_err(|m| load_failed(&caps, &schema, &m))?;
            relation_count = relations.len();
            let routines = fetched.routines.unwrap_or_default();
            let sequences = fetched.sequences.unwrap_or_default();
            nav.finish_load(ticket, &schema, (relations, routines, sequences));
        }
        Ok(format!(
            "schemas={} relations={relation_count}",
            nav.visible_schema_count(false)
        ))
    })
}
