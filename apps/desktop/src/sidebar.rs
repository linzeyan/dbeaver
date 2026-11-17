//! The sidebar: every saved connection as a tree (D3), and what its rows do.
//!
//! Folders hold saved connections; a connection that has a session shows that session's own tree
//! (databases, schemas, kind groups, objects) under it, so several can be open at once. A
//! connection that was connected from a form without being saved has no saved id to hang on, so it
//! is listed after the saved ones, keyed by its session.
//!
//! The rules for one session's tree live in `state::navigator`; the loads that fill it are in
//! `navigator`. This file only decides which rows exist and what a click, a double-click or a menu
//! item on each means.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use slint::{ComponentHandle, SharedString};
use uuid::Uuid;

use crate::app::{AppWindow, EmptyUi, NavRow, NavState, RecentRow, Shell};
use crate::connect_ui::After;
use crate::navigator::kind_code;
use crate::state::navigator::{Node, NodeKind, container_noun};
use crate::state::tabs::Restore;
use crate::state::{AppState, SessionId, TabId, TabKind};

/// What a connection row stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ConnKey {
    Saved(Uuid),
    /// Connected from a form without being saved: only its session identifies it.
    Adhoc(SessionId),
}

/// What a sidebar row stands for, index-aligned with `NavState.rows`, so a click on row `i`
/// finds it.
#[derive(Clone, Debug)]
pub(crate) enum SideNode {
    Folder(String),
    Conn(ConnKey),
    /// A sentence under a connection: why it did not connect, or what its tree lacks.
    Note,
    Nav {
        session: SessionId,
        node: Node,
    },
}

#[derive(Default)]
struct Inner {
    /// Connections whose tree is open. A connection with no session is never in the sidebar's
    /// expanded state, whatever this says.
    expanded: HashSet<ConnKey>,
    /// The row the user last chose: what New Query and Refresh act on.
    selected: Option<ConnKey>,
    /// Why a connect from the tree failed (and why a Delete was refused), shown under the row.
    errors: HashMap<Uuid, String>,
    /// The tab last revealed, so a re-render does not undo a collapse the user just made.
    revealed: Option<TabId>,
}

#[derive(Default)]
pub struct Side {
    inner: RefCell<Inner>,
}

impl Side {
    pub(crate) fn set_error(&self, saved: Option<Uuid>, message: String) {
        if let Some(id) = saved {
            self.inner.borrow_mut().errors.insert(id, message);
        }
    }

    pub(crate) fn clear_error(&self, saved: Option<Uuid>) {
        if let Some(id) = saved {
            self.inner.borrow_mut().errors.remove(&id);
        }
    }

    fn selected(&self) -> Option<ConnKey> {
        self.inner.borrow().selected
    }

    fn expand(&self, key: ConnKey) {
        self.inner.borrow_mut().expanded.insert(key);
    }
}

/// The key a session is listed under.
fn key_of_session(state: &AppState, session: SessionId) -> Option<ConnKey> {
    let s = state.sessions.get(session)?;
    Some(match s.saved {
        Some(id) => ConnKey::Saved(id),
        None => ConnKey::Adhoc(session),
    })
}

/// The connection a tab belongs to: a Form tab's is the one it edits (when saved).
fn key_of_tab(state: &AppState, tab: TabId) -> Option<ConnKey> {
    let t = state.tabs.get(tab)?;
    if t.kind == TabKind::Form {
        return t.restore.as_ref().and_then(|r| r.saved).map(ConnKey::Saved);
    }
    key_of_session(state, t.session)
}

/// The open session of saved connection `id`: the lowest id when it is open on several databases.
/// That one lists the databases; the others only supply the tree of their own ([`key_tree`]).
pub(crate) fn open_session(state: &AppState, id: Uuid) -> Option<SessionId> {
    state
        .sessions
        .iter()
        .filter(|s| s.saved == Some(id) && s.is_open())
        .map(|s| s.id)
        .min_by_key(|s| s.0)
}

fn session_of_key(state: &AppState, key: ConnKey) -> Option<SessionId> {
    match key {
        ConnKey::Saved(id) => open_session(state, id),
        ConnKey::Adhoc(s) => state.sessions.get(s).filter(|s| s.is_open()).map(|s| s.id),
    }
}

/// Every open session of a connection, lowest id first. A saved connection open on several
/// databases has one session per database (D1).
fn sessions_of_key(state: &AppState, key: ConnKey) -> Vec<SessionId> {
    match key {
        ConnKey::Saved(id) => {
            let mut v: Vec<SessionId> = state
                .sessions
                .iter()
                .filter(|s| s.saved == Some(id) && s.is_open())
                .map(|s| s.id)
                .collect();
            v.sort_by_key(|s| s.0);
            v
        }
        ConnKey::Adhoc(_) => session_of_key(state, key).into_iter().collect(),
    }
}

fn is_broker(state: &AppState, session: SessionId) -> bool {
    state
        .sessions
        .get(session)
        .is_some_and(|s| s.broker.is_some())
}

// ---- projection ------------------------------------------------------------------------------

fn plain(label: &str, depth: i32, kind: i32) -> NavRow {
    NavRow {
        label: label.into(),
        depth,
        kind,
        expanded: false,
        expandable: false,
        selected: false,
        count: 0,
        badge: SharedString::new(),
        color: 0,
        read_only: false,
        production: false,
        connected: false,
        ops: false,
    }
}

/// A session's tree under `filter`: the nodes, and the sentence to show when there are none.
fn tree(state: &AppState, session: SessionId, filter: &str) -> (Vec<Node>, Option<String>) {
    let Some(s) = state.sessions.get(session) else {
        return (Vec::new(), None);
    };
    let Some(conn) = &s.conn else {
        return (Vec::new(), None);
    };
    let caps = conn.driver().capabilities();
    let nodes = s
        .nav
        .rows(filter, state.show_system, &caps, conn.dialect().is_some());
    let message = s
        .nav
        .empty_message(filter, state.show_system, &caps, nodes.len());
    (nodes, message)
}

/// The rows under a connection, each with the session whose tree it belongs to. The lowest
/// session lists the databases; every other open session of the connection (D1: one per database)
/// replaces its own database's flat row with its own expanded tree, so each open database shows what
/// is in it and a click on an object opens it on that database's session.
fn key_tree(
    state: &AppState,
    sessions: &[SessionId],
    filter: &str,
) -> (Vec<(SessionId, Node)>, Option<String>) {
    let Some((&first, rest)) = sessions.split_first() else {
        return (Vec::new(), None);
    };
    let (nodes, message) = tree(state, first, filter);
    let mut out: Vec<(SessionId, Node)> = nodes.into_iter().map(|n| (first, n)).collect();
    for &other in rest {
        let (theirs, _) = tree(state, other, filter);
        let Some(at) = theirs
            .iter()
            .position(|n| matches!(n.kind, NodeKind::Database { current: true }))
        else {
            continue;
        };
        let segment: Vec<(SessionId, Node)> = theirs[at..]
            .iter()
            .enumerate()
            .take_while(|(i, n)| *i == 0 || n.depth > 0)
            .map(|(_, n)| (other, n.clone()))
            .collect();
        let name = &segment[0].1.name;
        if let Some(pos) = out.iter().position(|(_, n)| {
            matches!(n.kind, NodeKind::Database { current: false }) && n.name == *name
        }) {
            out.splice(pos..=pos, segment);
        }
    }
    (out, message)
}

/// Projects the sidebar into the window.
pub(crate) fn render(shell: &Shell, ui: &AppWindow) {
    let state = shell.state.borrow();
    let page = shell.page.borrow();
    let side = shell.side.inner.borrow();
    let tab = state.tabs.active();
    let session = state.active_session();
    let g = ui.global::<NavState>();

    // The menu item names the level this connection calls it.
    let noun = session
        .conn
        .as_ref()
        .map(|c| container_noun(&c.driver().capabilities(), true))
        .unwrap_or("schemas");
    let mut chars = noun.chars();
    let noun = chars
        .next()
        .map(|c| c.to_uppercase().collect::<String>() + chars.as_str())
        .unwrap_or_default();
    ui.set_system_label(format!("Show System {noun}").into());
    ui.set_show_system(state.show_system);

    let filter = page.filter.clone();
    let filtering = !filter.trim().is_empty();
    let mut rows: Vec<NavRow> = Vec::new();
    let mut nodes: Vec<SideNode> = Vec::new();

    // One connection row, then (open) its tree.
    let push_conn = |rows: &mut Vec<NavRow>,
                     nodes: &mut Vec<SideNode>,
                     key: ConnKey,
                     depth: i32,
                     title: &str,
                     badge: String,
                     color: i32,
                     flags: (bool, bool),
                     name_hit: bool| {
        let all = sessions_of_key(&state, key);
        let open = all.first().copied();
        let broker = open.is_some_and(|s| is_broker(&state, s));
        // A name that matches shows the whole tree; otherwise the filter narrows it.
        let (list, message) = match open {
            Some(_) if !broker => key_tree(&state, &all, if name_hit { "" } else { &filter }),
            _ => (Vec::new(), None),
        };
        let expanded = open.is_some()
            && !broker
            && (side.expanded.contains(&key) || (filtering && !name_hit && !list.is_empty()));
        let in_object_tab = tab.kind == TabKind::Object && all.contains(&tab.session);
        let mut row = plain(title, depth, 21);
        row.badge = badge.into();
        row.color = color;
        row.read_only = flags.0;
        row.production = flags.1;
        row.connected = open.is_some();
        row.expandable = open.is_some() && !broker;
        row.expanded = expanded;
        row.selected = side.selected == Some(key) && !in_object_tab;
        rows.push(row);
        nodes.push(SideNode::Conn(key));
        if let ConnKey::Saved(id) = key
            && open.is_none()
            && let Some(message) = side.errors.get(&id)
        {
            let mut note = plain(message, depth + 1, 22);
            note.connected = false;
            rows.push(note);
            nodes.push(SideNode::Note);
        }
        let (Some(sid), true) = (open, expanded) else {
            return;
        };
        if let Some(s) = state.sessions.get(sid) {
            if let Some(message) = &s.nav.error {
                rows.push(plain(message, depth + 1, 22));
                nodes.push(SideNode::Note);
            }
            if s.nav.busy() && list.is_empty() {
                rows.push(plain("Loading…", depth + 1, 23));
                nodes.push(SideNode::Note);
            } else if let Some(message) = message
                && list.is_empty()
            {
                rows.push(plain(&message, depth + 1, 23));
                nodes.push(SideNode::Note);
            }
        }
        for (of, n) in list {
            let mut r = plain(&n.label, depth + 1 + i32::from(n.depth), kind_code(&n.kind));
            r.count = n.count as i32;
            r.expanded = n.expanded;
            r.expandable = n.expandable();
            r.ops = of == tab.session;
            r.selected = n.object().is_some()
                && tab.kind == TabKind::Object
                && tab.session == of
                && n.object() == tab.selected;
            rows.push(r);
            nodes.push(SideNode::Nav {
                session: of,
                node: n,
            });
        }
    };

    let entries = page.entries(&|c| {
        open_session(&state, c.id).is_some_and(|s| !tree(&state, s, &filter).0.is_empty())
    });
    let mut in_folder = false;
    for e in &entries {
        if e.kind == 0 {
            in_folder = true;
            let mut r = plain(&e.title, 0, 20);
            r.expanded = e.expanded;
            r.expandable = true;
            r.count = e.count;
            rows.push(r);
            nodes.push(SideNode::Folder(e.id.clone()));
            continue;
        }
        let Ok(id) = Uuid::parse_str(&e.id) else {
            continue;
        };
        let hit = page.saved_by_id(&id).is_some_and(|c| page.name_matches(c));
        push_conn(
            &mut rows,
            &mut nodes,
            ConnKey::Saved(id),
            i32::from(in_folder),
            &e.title,
            e.badge.clone(),
            e.color,
            (e.read_only, e.production),
            hit || !filtering,
        );
    }
    // Connected without being saved: after the saved ones, in the order they were opened.
    let mut adhoc: Vec<SessionId> = state
        .sessions
        .iter()
        .filter(|s| s.saved.is_none() && s.is_open())
        .map(|s| s.id)
        .collect();
    adhoc.sort_by_key(|s| s.0);
    for sid in adhoc {
        let Some(s) = state.sessions.get(sid) else {
            continue;
        };
        let scheme = s.dial.as_ref().map_or("", |d| d.settings.scheme.as_str());
        let hit = s
            .title
            .to_lowercase()
            .contains(&filter.trim().to_lowercase());
        if filtering && !hit && tree(&state, sid, &filter).0.is_empty() {
            continue;
        }
        push_conn(
            &mut rows,
            &mut nodes,
            ConnKey::Adhoc(sid),
            0,
            &s.title,
            crate::page::badge(scheme),
            s.color as i32,
            (s.safety.read_only, s.safety.production),
            hit || !filtering,
        );
    }

    // What the active session allows (the header icons and the row menus read these; a row of
    // another session has `ops` off).
    if let Some(conn) = &session.conn {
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
    } else {
        g.set_can_write(false);
        g.set_can_change_relations(false);
        g.set_can_change_databases(false);
        g.set_schema_is_database(false);
        g.set_can_drop_selected(false);
    }
    if g.get_filter().as_str() != page.filter {
        g.set_filter(page.filter.as_str().into());
    }

    let e = ui.global::<EmptyUi>();
    e.set_recent(slint::ModelRc::new(slint::VecModel::from(
        page.in_tree_order()
            .into_iter()
            .take(5)
            .map(|c| RecentRow {
                id: c.id.to_string().into(),
                title: c.title().into(),
                badge: crate::page::badge(&c.scheme).into(),
                color: crate::store::connections::color_index(&c.color) as i32,
            })
            .collect::<Vec<_>>(),
    )));

    drop((state, page, side));
    *shell.nav_nodes.borrow_mut() = nodes;
    shell.nav_rows.set_vec(rows);
}

// ---- following the tabs ----------------------------------------------------------------------

/// Called on every render: when the tab in front changes, its connection is revealed (opened, if
/// it is open at all) and highlighted. Once per change, so collapsing the row afterwards sticks.
pub(crate) fn follow_active_tab(shell: &Rc<Shell>) {
    let (id, key) = {
        let state = shell.state.borrow();
        if state.tabs.is_empty() {
            (None, None)
        } else {
            let id = state.tabs.active().id;
            (Some(id), key_of_tab(&state, id))
        }
    };
    let mut side = shell.side.inner.borrow_mut();
    if side.revealed == id {
        return;
    }
    side.revealed = id;
    if id.is_none() {
        return;
    }
    side.selected = key;
    if let Some(key) = key {
        side.expanded.insert(key);
    }
}

/// A session just connected (from a form, a restored tab or the tree): its row opens.
pub(crate) fn expand_session(shell: &Rc<Shell>, session: SessionId) {
    let key = key_of_session(&shell.state.borrow(), session);
    if let Some(key) = key {
        shell.side.expand(key);
        shell.side.clear_error(match key {
            ConnKey::Saved(id) => Some(id),
            ConnKey::Adhoc(_) => None,
        });
    }
}

/// A session is about to be closed by Disconnect: its row collapses.
pub(crate) fn disconnected(shell: &Rc<Shell>, session: SessionId) {
    let key = key_of_session(&shell.state.borrow(), session);
    if let Some(key) = key {
        shell.side.inner.borrow_mut().expanded.remove(&key);
    }
}

// ---- events ----------------------------------------------------------------------------------

fn node_at(shell: &Shell, index: i32) -> Option<SideNode> {
    shell
        .nav_nodes
        .borrow()
        .get(usize::try_from(index).ok()?)
        .cloned()
}

/// A single click: selects. A folder opens or closes, an object opens its tab, a broker opens
/// its pane (it has no tree to expand).
fn clicked(shell: &Rc<Shell>, index: i32) {
    match node_at(shell, index) {
        Some(SideNode::Folder(f)) => {
            shell.page.borrow_mut().toggle_folder(&f);
            shell.render();
        }
        Some(SideNode::Conn(key)) => {
            shell.side.inner.borrow_mut().selected = Some(key);
            let broker = session_of_key(&shell.state.borrow(), key)
                .is_some_and(|s| is_broker(&shell.state.borrow(), s));
            let broker_kind = match key {
                ConnKey::Saved(id) => shell
                    .page
                    .borrow()
                    .saved_by_id(&id)
                    .is_some_and(|c| dbengine::kind_of(&c.scheme) == dbengine::Kind::Broker),
                ConnKey::Adhoc(_) => false,
            };
            if broker || broker_kind {
                open_broker(shell, key);
            } else {
                shell.render();
            }
        }
        Some(SideNode::Nav { session, node }) => {
            let key = key_of_session(&shell.state.borrow(), session);
            shell.side.inner.borrow_mut().selected = key;
            // Databases, schemas and groups are not objects: clicking one opens nothing. An
            // object has a tab of its own, so nothing staged in the tab in front is at risk.
            match node.object() {
                Some(object) => shell.update(|s| {
                    s.open_object(session, object);
                }),
                None => shell.render(),
            }
        }
        Some(SideNode::Note) | None => {}
    }
}

/// A double-click or the disclosure triangle: opens or closes. On an unconnected connection that
/// means connecting it.
fn toggled(shell: &Rc<Shell>, index: i32) {
    match node_at(shell, index) {
        Some(SideNode::Folder(_)) => clicked(shell, index),
        Some(SideNode::Conn(key)) => {
            shell.side.inner.borrow_mut().selected = Some(key);
            let open = session_of_key(&shell.state.borrow(), key);
            match open {
                Some(s) if is_broker(&shell.state.borrow(), s) => open_broker(shell, key),
                Some(_) => {
                    {
                        let mut side = shell.side.inner.borrow_mut();
                        if !side.expanded.remove(&key) {
                            side.expanded.insert(key);
                        }
                    }
                    shell.render();
                }
                None => connect(shell, key, After::Nothing),
            }
        }
        Some(SideNode::Nav { session, node }) => crate::navigator::toggled(shell, session, &node),
        Some(SideNode::Note) | None => {}
    }
}

/// Connects the saved connection `key` stands for. Brokers get their own tab afterwards.
pub(crate) fn connect(shell: &Rc<Shell>, key: ConnKey, after: After) {
    if let ConnKey::Saved(id) = key {
        crate::connect_ui::connect_saved(shell, id, after);
    }
}

/// Opens or focuses the Broker tab of `key`'s session (connecting first when it has none).
fn open_broker(shell: &Rc<Shell>, key: ConnKey) {
    let session = session_of_key(&shell.state.borrow(), key);
    let Some(session) = session else {
        connect(shell, key, After::Broker);
        return;
    };
    let existing = shell.state.borrow().tabs.find_broker(session);
    match existing {
        Some(tab) => shell.update(|s| s.tabs.activate(tab)),
        None => {
            let tab = {
                let mut state = shell.state.borrow_mut();
                state.tabs.add(session, TabKind::Broker)
            };
            crate::broker_ui::connected(shell, tab);
            shell.render();
        }
    }
}

/// Opens or focuses the Form tab that edits saved connection `id`.
pub(crate) fn open_form(shell: &Rc<Shell>, id: Uuid) {
    shell.update(|s| {
        if let Some(tab) = s.tabs.find_form(id) {
            s.tabs.activate(tab);
            return;
        }
        let tab = s.add_tab();
        if let Some(t) = s.tabs.get_mut(tab) {
            t.restore = Some(Restore {
                saved: Some(id),
                ..Restore::default()
            });
        }
    });
}

/// New Query on `key`: a Query tab on its session, connecting first when it has none.
pub(crate) fn new_query(shell: &Rc<Shell>, key: ConnKey) {
    let session = session_of_key(&shell.state.borrow(), key);
    match session {
        Some(s) if is_broker(&shell.state.borrow(), s) => {}
        Some(s) => shell.update(|st| {
            st.new_query_tab(s);
        }),
        None => connect(shell, key, After::NewQuery),
    }
}

/// The empty state's New Query: on the connection selected in the tree when that is a database
/// connection, otherwise a Query tab with no connection, whose picker chooses one.
fn new_query_selected(shell: &Rc<Shell>) {
    let on_database = shell.side.selected().filter(|key| {
        let state = shell.state.borrow();
        match session_of_key(&state, *key) {
            Some(s) => !is_broker(&state, s),
            None => match key {
                ConnKey::Saved(id) => shell
                    .page
                    .borrow()
                    .saved_by_id(id)
                    .is_some_and(|c| dbengine::kind_of(&c.scheme) != dbengine::Kind::Broker),
                ConnKey::Adhoc(_) => false,
            },
        }
    });
    match on_database {
        Some(key) => new_query(shell, key),
        None => shell.update(|s| {
            s.new_unbound_query_tab();
        }),
    }
}

/// A connection row's context menu.
fn conn_action(shell: &Rc<Shell>, index: i32, action: &str) {
    let Some(SideNode::Conn(key)) = node_at(shell, index) else {
        return;
    };
    shell.side.inner.borrow_mut().selected = Some(key);
    let open = session_of_key(&shell.state.borrow(), key);
    match action {
        "connect" => match open {
            Some(_) => {
                shell.side.expand(key);
                shell.render();
            }
            None => connect(shell, key, After::Nothing),
        },
        "disconnect" => {
            if let Some(session) = open {
                crate::editing::request_disconnect(shell, session);
            }
        }
        "edit" => {
            if let ConnKey::Saved(id) = key {
                open_form(shell, id);
            }
        }
        "new-query" => new_query(shell, key),
        "delete" => {
            if let ConnKey::Saved(id) = key {
                crate::connect_ui::ask_delete(shell, id);
            }
        }
        _ => {}
    }
}

fn refresh(shell: &Rc<Shell>) {
    let session = {
        let state = shell.state.borrow();
        shell
            .side
            .selected()
            .and_then(|k| session_of_key(&state, k))
            .or_else(|| Some(state.tabs.active().session))
    };
    if let Some(session) = session {
        crate::navigator::load_roots(shell, session, true);
    }
}

pub fn wire(ui: &AppWindow, shell: &Rc<Shell>) {
    let g = ui.global::<NavState>();
    g.set_rows(slint::ModelRc::from(shell.nav_rows.clone()));
    g.on_row_clicked({
        let shell = shell.clone();
        move |index| clicked(&shell, index)
    });
    g.on_row_toggled({
        let shell = shell.clone();
        move |index| toggled(&shell, index)
    });
    g.on_row_double_clicked({
        let shell = shell.clone();
        move |index| match node_at(&shell, index) {
            Some(SideNode::Nav { session, node }) => {
                crate::navigator::double_clicked(&shell, session, &node)
            }
            _ => toggled(&shell, index),
        }
    });
    g.on_switch_to({
        let shell = shell.clone();
        move |index| {
            if let Some(SideNode::Nav { session, node }) = node_at(&shell, index) {
                crate::navigator::switch_to(&shell, session, &node);
            }
        }
    });
    g.on_filter_edited({
        let shell = shell.clone();
        move |text| {
            shell.page.borrow_mut().filter = text.to_string();
            shell.render();
        }
    });
    g.on_refresh({
        let shell = shell.clone();
        move || refresh(&shell)
    });
    g.on_conn_action({
        let shell = shell.clone();
        move |index, action| conn_action(&shell, index, action.as_str())
    });
    g.on_collapse_all({
        let shell = shell.clone();
        move || {
            shell.side.inner.borrow_mut().expanded.clear();
            shell.page.borrow_mut().collapse_folders();
            shell.render();
        }
    });
    g.on_new_connection({
        let ui = ui.as_weak();
        move || {
            if let Some(ui) = ui.upgrade() {
                ui.invoke_new_tab();
            }
        }
    });

    let e = ui.global::<EmptyUi>();
    e.on_new_connection({
        let ui = ui.as_weak();
        move || {
            if let Some(ui) = ui.upgrade() {
                ui.invoke_new_tab();
            }
        }
    });
    e.on_new_query({
        let shell = shell.clone();
        move || new_query_selected(&shell)
    });
    e.on_open_recent({
        let shell = shell.clone();
        move |id| {
            let Ok(id) = Uuid::parse_str(id.as_str()) else {
                return;
            };
            let key = ConnKey::Saved(id);
            shell.side.inner.borrow_mut().selected = Some(key);
            let open = session_of_key(&shell.state.borrow(), key);
            match open {
                Some(_) => shell.render(),
                None => connect(&shell, key, After::Nothing),
            }
        }
    });
}
