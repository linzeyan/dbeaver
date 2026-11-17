//! The Query tab's execution target (L2c): the `connection ▾ database ▾` pickers on its toolbar
//! and what choosing in them does.
//!
//! A Query tab holds one buffer and is bound to one session, which D1 keys by (saved connection,
//! database). Rebinding therefore never switches a connection in place: it finds the session open
//! for the new key or opens one, then points the tab at it. The buffer, the tab's history and its
//! results are the tab's and stay; the session it leaves is not closed (D7), so the sidebar still
//! shows it. A tab with no connection at all (D2's `session?`) sits on an unconnected session of
//! its own with an empty title, and Run stays disabled until the picker binds it.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use dbengine::{Connection, Kind};
use slint::{ComponentHandle, ModelRc, VecModel};
use uuid::Uuid;

use crate::app::{AppWindow, QueryUi, Shell, TargetRow};
use crate::bridge;
use crate::connect_ui::{After, connect_saved, with_shell};
use crate::state::sessions::{Dial, Link, Safety, Session};
use crate::state::{SessionId, TabId, TabKind};
use crate::store::connections::color_index;

/// What the user picked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Target {
    /// Another saved connection, on its own default database.
    Connection(Uuid),
    /// Another database of the connection the tab is on now.
    Database(String),
}

#[derive(Default)]
pub struct Controller {
    /// Tabs with a connect in flight: a second choice meanwhile would race the first.
    pending: RefCell<HashSet<TabId>>,
    /// Why the last rebind of a tab failed. The tab stays on its old session, so the sentence has
    /// to be said somewhere the user is looking.
    errors: RefCell<HashMap<TabId, String>>,
}

/// Kinds with more than one database to open a connection on: PostgreSQL and SQL Server list them
/// (`databases()`), MySQL and SingleStore call their schemas databases (`schemas()`). Decided by
/// the kind and not by what the sidebar has loaded, so the menu is there as soon as the tab is.
fn has_database_menu(scheme: &str) -> bool {
    matches!(scheme, "postgres" | "sqlserver" | "mysql" | "singlestore")
}

/// The database a session is on, as the picker says it. SQLite's only one is `main`.
fn database_label(s: &Session, restored: Option<&str>, scheme: &str) -> String {
    s.database()
        .filter(|d| !d.is_empty())
        .or(restored.filter(|d| !d.is_empty() && s.dial.is_none()))
        .map(str::to_owned)
        .or_else(|| s.nav.current_database().map(str::to_owned))
        .or_else(|| (scheme == "sqlite").then(|| "main".to_owned()))
        .unwrap_or_default()
}

// ---- projection -------------------------------------------------------------------------------

/// Pushes the active Query tab's target into the window.
pub(crate) fn push(shell: &Rc<Shell>) {
    let Some(ui) = shell.ui.upgrade() else { return };
    let g = ui.global::<QueryUi>();
    let state = shell.state.borrow();
    let tab = state.tabs.active();
    let Some(s) = state
        .sessions
        .get(tab.session)
        .filter(|_| !state.tabs.is_empty() && tab.kind == TabKind::Query)
    else {
        g.set_target_menu(0);
        return;
    };
    let page = shell.page.borrow();
    let scheme = s
        .dial
        .as_ref()
        .map(|d| d.settings.scheme.clone())
        .or_else(|| {
            s.saved
                .and_then(|id| page.saved_by_id(&id).map(|c| c.scheme.clone()))
        })
        .unwrap_or_default();
    let restored = tab.restore.as_ref().and_then(|r| r.database.as_deref());
    g.set_target_connection(s.title.as_str().into());
    g.set_target_badge(if s.title.is_empty() {
        "".into()
    } else {
        crate::page::badge(&scheme).into()
    });
    g.set_target_color(s.color as i32);
    g.set_target_database(database_label(s, restored, &scheme).into());
    g.set_target_database_menu(s.conn.is_some() && s.dial.is_some() && has_database_menu(&scheme));
    g.set_target_enabled(!shell.target.pending.borrow().contains(&tab.id));
    g.set_target_error(
        shell
            .target
            .errors
            .borrow()
            .get(&tab.id)
            .cloned()
            .unwrap_or_default()
            .into(),
    );
}

// ---- the menus --------------------------------------------------------------------------------

fn active_query_tab(shell: &Rc<Shell>) -> Option<TabId> {
    let state = shell.state.borrow();
    let t = state.tabs.active();
    (!state.tabs.is_empty() && t.kind == TabKind::Query).then_some(t.id)
}

/// The names of the databases `conn` can be opened on.
async fn list_databases(conn: Arc<Connection>) -> Result<Vec<String>, String> {
    let driver = conn.driver();
    if let Some(dbs) = driver.databases().await.map_err(|e| e.to_string())? {
        return Ok(dbs.into_iter().map(|d| d.name).collect());
    }
    Ok(driver
        .schemas()
        .await
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|s| !s.is_system)
        .map(|s| s.name)
        .collect())
}

fn open_menu(shell: &Rc<Shell>, menu: i32) {
    let Some(tab) = active_query_tab(shell) else {
        return;
    };
    if crate::query::tab_running(shell, tab) || shell.target.pending.borrow().contains(&tab) {
        return;
    }
    let Some(ui) = shell.ui.upgrade() else { return };
    let g = ui.global::<QueryUi>();
    match menu {
        1 => {
            let current = shell.state.borrow().session_of(tab).and_then(|s| s.saved);
            let rows: Vec<TargetRow> = shell
                .page
                .borrow()
                .in_tree_order()
                .into_iter()
                .filter(|c| dbengine::kind_of(&c.scheme) != Kind::Broker)
                .map(|c| TargetRow {
                    key: c.id.to_string().into(),
                    title: c.title().into(),
                    badge: crate::page::badge(&c.scheme).into(),
                    color: color_index(&c.color) as i32,
                    current: current == Some(c.id),
                })
                .collect();
            g.set_target_conns(ModelRc::new(VecModel::from(rows)));
            g.set_target_menu(1);
        }
        2 => {
            let conn = shell
                .state
                .borrow()
                .session_of(tab)
                .and_then(|s| s.conn.clone());
            let Some(conn) = conn else { return };
            g.set_target_dbs(ModelRc::new(VecModel::default()));
            g.set_target_loading(true);
            g.set_target_menu(2);
            bridge::spawn(
                &ui.as_weak(),
                list_databases(conn),
                move |_ui, result: Result<Vec<String>, String>| {
                    with_shell(|shell| databases_arrived(shell, tab, result))
                },
            );
        }
        _ => {}
    }
}

fn databases_arrived(shell: &Rc<Shell>, tab: TabId, result: Result<Vec<String>, String>) {
    let Some(ui) = shell.ui.upgrade() else { return };
    let g = ui.global::<QueryUi>();
    // The menu was closed or the tab changed while the list was on its way.
    if g.get_target_menu() != 2 || active_query_tab(shell) != Some(tab) {
        return;
    }
    g.set_target_loading(false);
    match result {
        Ok(names) => {
            let current = g.get_target_database();
            let rows: Vec<TargetRow> = names
                .into_iter()
                .map(|name| TargetRow {
                    key: name.as_str().into(),
                    current: current.as_str() == name,
                    title: name.into(),
                    badge: "".into(),
                    color: 0,
                })
                .collect();
            g.set_target_dbs(ModelRc::new(VecModel::from(rows)));
        }
        Err(message) => {
            g.set_target_menu(0);
            failed(shell, tab, message);
        }
    }
}

/// An item of a menu was clicked.
fn chosen(shell: &Rc<Shell>, menu: i32, key: &str) {
    if let Some(ui) = shell.ui.upgrade() {
        ui.global::<QueryUi>().set_target_menu(0);
    }
    let Some(tab) = active_query_tab(shell) else {
        return;
    };
    let target = match menu {
        1 => match Uuid::parse_str(key) {
            Ok(id) => Target::Connection(id),
            Err(_) => return,
        },
        _ => Target::Database(key.to_owned()),
    };
    choose(shell, tab, target);
}

// ---- rebinding --------------------------------------------------------------------------------

/// Whether the tab's session already is what `target` names.
fn is_current(shell: &Rc<Shell>, tab: TabId, target: &Target) -> bool {
    let state = shell.state.borrow();
    let Some(s) = state.session_of(tab) else {
        return false;
    };
    match target {
        Target::Database(name) => s.database() == Some(name.as_str()),
        Target::Connection(id) => {
            let default = shell
                .page
                .borrow()
                .saved_by_id(id)
                .map(|c| c.database.clone());
            s.saved == Some(*id) && default.as_deref() == Some(s.database().unwrap_or(""))
        }
    }
}

/// Moves `tab` to `target`. A tab that is running a statement does not move. Leaving a session's
/// last tab with a transaction open asks first, as Disconnect does (D7); Cancel keeps the binding.
pub(crate) fn choose(shell: &Rc<Shell>, tab: TabId, target: Target) {
    if crate::query::tab_running(shell, tab) || shell.target.pending.borrow().contains(&tab) {
        return;
    }
    shell.target.errors.borrow_mut().remove(&tab);
    if is_current(shell, tab, &target) {
        shell.render();
        return;
    }
    let ask = {
        let state = shell.state.borrow();
        let Some(t) = state.tabs.get(tab).filter(|t| t.kind == TabKind::Query) else {
            return;
        };
        let leaving = t.session;
        (state.is_last_tab_of_session(tab)
            && state.sessions.get(leaving).is_some_and(Session::tx_open))
        .then_some(leaving)
    };
    match ask {
        Some(session) => crate::editing::ask_rebind_transaction(shell, session, tab, target),
        None => apply(shell, tab, target),
    }
}

/// Binds `tab` to the session for `target`, opening it if need be.
pub(crate) fn apply(shell: &Rc<Shell>, tab: TabId, target: Target) {
    match target {
        Target::Connection(id) => {
            let default = shell
                .page
                .borrow()
                .saved_by_id(&id)
                .map(|c| c.database.clone());
            let Some(default) = default else { return };
            let open = shell.state.borrow().sessions.find_open(Some(id), &default);
            match open {
                Some(session) => bind(shell, tab, session),
                None => {
                    shell.target.pending.borrow_mut().insert(tab);
                    // The password question and a failure come back through `After::Rebind`.
                    if !connect_saved(shell, id, After::Rebind(tab)) {
                        shell.target.pending.borrow_mut().remove(&tab);
                    }
                    shell.render();
                }
            }
        }
        Target::Database(name) => open_database(shell, tab, name),
    }
}

/// What a new session of the same connection takes over from the one the tab is leaving.
struct Origin {
    saved: Option<Uuid>,
    title: String,
    color: usize,
    safety: Safety,
    dial: Dial,
}

pub(crate) fn open_database(shell: &Rc<Shell>, tab: TabId, name: String) {
    let origin = {
        let state = shell.state.borrow();
        let Some(s) = state.session_of(tab) else {
            return;
        };
        s.dial.clone().map(|dial| Origin {
            saved: s.saved,
            title: s.title.clone(),
            color: s.color,
            safety: s.safety,
            dial,
        })
    };
    let Some(origin) = origin else { return };
    let open = shell.state.borrow().sessions.find_open(origin.saved, &name);
    if let Some(session) = open {
        bind(shell, tab, session);
        return;
    }
    let request = match crate::navigator::dial_request(&origin.dial, &name) {
        Ok(request) => request,
        Err(message) => return failed(shell, tab, message),
    };
    let Some(ui) = shell.ui.upgrade() else { return };
    shell.target.pending.borrow_mut().insert(tab);
    shell.render();
    bridge::spawn(
        &ui.as_weak(),
        crate::navigator::open(request),
        move |_ui, result: Result<Arc<Connection>, String>| {
            with_shell(|shell| opened(shell, tab, origin, name, result))
        },
    );
}

fn opened(
    shell: &Rc<Shell>,
    tab: TabId,
    origin: Origin,
    database: String,
    result: Result<Arc<Connection>, String>,
) {
    let conn = match result {
        Ok(conn) => conn,
        Err(message) => return failed(shell, tab, message),
    };
    // A tab closed while connecting finds nothing here, and the connection is dropped.
    if shell.state.borrow().tabs.get(tab).is_none() {
        shell.target.pending.borrow_mut().remove(&tab);
        return;
    }
    let session = {
        let mut state = shell.state.borrow_mut();
        let session = state.sessions.add();
        if let Some(s) = state.sessions.get_mut(session) {
            let mut dial = origin.dial;
            dial.settings.database = database;
            s.saved = origin.saved;
            s.title = origin.title;
            s.color = origin.color;
            s.safety = origin.safety;
            s.dial = Some(dial);
            s.conn = Some(conn);
            s.link = Link::Connected;
        }
        session
    };
    bind(shell, tab, session);
    crate::navigator::connected(shell, session);
}

/// `tab` goes to `session`, which is open.
fn bind(shell: &Rc<Shell>, tab: TabId, session: SessionId) {
    shell.update(|s| s.rebind_query_tab(tab, session));
    bound(shell, tab);
}

/// The tab is on its new session: the connect is over, and what the completion was working out
/// was for the old one.
pub(crate) fn bound(shell: &Rc<Shell>, tab: TabId) {
    done(shell, tab);
    shell.editor.rebound();
    shell.render();
}

/// The connect for `tab` has ended without a binding to report (the password question was
/// cancelled), or has just been reported.
pub(crate) fn done(shell: &Rc<Shell>, tab: TabId) {
    shell.target.pending.borrow_mut().remove(&tab);
    shell.target.errors.borrow_mut().remove(&tab);
}

/// The tab could not move: it stays where it was, and says why.
pub(crate) fn failed(shell: &Rc<Shell>, tab: TabId, message: String) {
    shell.target.pending.borrow_mut().remove(&tab);
    shell.target.errors.borrow_mut().insert(tab, message);
    shell.render();
}

pub fn wire(ui: &AppWindow, shell: &Rc<Shell>) {
    let g = ui.global::<QueryUi>();
    g.on_target_open({
        let shell = shell.clone();
        move |menu| open_menu(&shell, menu)
    });
    g.on_target_choose({
        let shell = shell.clone();
        move |menu, key| chosen(&shell, menu, key.as_str())
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_kinds_with_several_databases_get_a_database_menu() {
        for scheme in ["postgres", "sqlserver", "mysql", "singlestore"] {
            assert!(has_database_menu(scheme), "{scheme}");
        }
        // One database (SQLite's `main`), or a level the connection cannot choose.
        for scheme in ["sqlite", "mongodb", "redis", "etcd", "elasticsearch"] {
            assert!(!has_database_menu(scheme), "{scheme}");
        }
    }

    #[test]
    fn sqlite_says_main_and_a_dialled_database_says_its_name() {
        let mut s = Session::new(SessionId(1));
        assert_eq!(database_label(&s, None, "sqlite"), "main");
        assert_eq!(database_label(&s, None, "postgres"), "");
        s.dial = Some(Dial {
            settings: crate::store::connections::SavedConnection {
                database: "archive".into(),
                ..Default::default()
            },
            password: String::new(),
            ssh_secret: String::new(),
        });
        assert_eq!(database_label(&s, None, "postgres"), "archive");
        // A restored tab that has not dialled yet says where it will.
        let bare = Session::new(SessionId(2));
        assert_eq!(
            database_label(&bare, Some("archive"), "postgres"),
            "archive"
        );
    }
}
