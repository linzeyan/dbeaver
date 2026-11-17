//! Application state. Plain Rust: the `.slint` side only ever sees a projection of it.

pub mod broker;
pub mod clipboard_fmt;
pub mod ddl;
pub mod edits;
pub mod find;
pub mod history_nav;
pub mod navigator;
pub mod plan;
pub mod query;
pub mod quickopen;
pub mod restore;
pub mod safety;
pub mod sessions;
pub mod structure;
pub mod tabs;
pub mod transfer;

use navigator::SelectedObject;
use query::QueryState;
pub use sessions::{Session, SessionId, Sessions};
pub use tabs::{TabId, TabKind, Tabs, ViewTab};

#[derive(Debug)]
pub struct AppState {
    pub tabs: Tabs,
    pub sessions: Sessions,
    /// Whether the navigator draws the engine's own schemas. View ▸ Show System Schemas.
    pub show_system: bool,
}

impl Default for AppState {
    fn default() -> Self {
        Self::new()
    }
}

impl AppState {
    /// No tab open (the empty state); the one session is the idle stand-in's.
    pub fn new() -> Self {
        let mut sessions = Sessions::default();
        let first = sessions.add();
        AppState {
            tabs: Tabs::new(first),
            sessions,
            show_system: false,
        }
    }

    /// Whether "Close Tab" can do anything: there is a tab to close.
    pub fn can_close_tab(&self) -> bool {
        !self.tabs.is_empty()
    }

    /// File ▸ New Connection Tab: a Form tab on a session of its own, active.
    pub fn add_tab(&mut self) -> TabId {
        let session = self.sessions.add();
        self.tabs.add(session, TabKind::Form)
    }

    /// Closes `id`. Same refusals as [`Tabs::close`]. An open connection outlives its tabs (D7):
    /// it is a row of the sidebar, closed by Disconnect. A session that never connected (a Form
    /// tab's own) goes with its last tab.
    pub fn close_tab(&mut self, id: TabId) -> bool {
        let Some(session) = self.tabs.get(id).map(|t| t.session) else {
            return false;
        };
        if !self.tabs.close(id) {
            return false;
        }
        self.drop_session_if_unused(session);
        true
    }

    pub(crate) fn drop_session_if_unused(&mut self, session: SessionId) {
        if self.tabs.iter().any(|t| t.session == session) {
            return;
        }
        if self.sessions.get(session).is_some_and(Session::is_open) {
            return;
        }
        self.sessions.remove(session);
    }

    /// Disconnect: closes every tab on `session` and the session itself. The caller has already
    /// asked about staged edits and the open transaction.
    pub fn close_session(&mut self, session: SessionId) {
        let ids: Vec<TabId> = self
            .tabs
            .iter()
            .filter(|t| t.session == session)
            .map(|t| t.id)
            .collect();
        for id in ids {
            self.tabs.close(id);
        }
        self.sessions.remove(session);
    }

    /// The Object tab of `object` on `session`: focused if open, else opened (Content for a
    /// relation, Structure for a routine or a sequence, spec §3). The session is the one whose
    /// tree the click was in, not the active tab's.
    pub fn open_object(&mut self, session: SessionId, object: SelectedObject) -> TabId {
        if let Some(id) = self.tabs.find_object(session, &object) {
            self.tabs.activate(id);
            return id;
        }
        let id = self.tabs.add(session, TabKind::Object);
        if let Some(t) = self.tabs.get_mut(id) {
            t.view = if matches!(object, SelectedObject::Relation { .. }) {
                ViewTab::Content
            } else {
                ViewTab::Structure
            };
            t.selected = Some(object);
        }
        id
    }

    /// A new Query tab on `session`, active, with the next `Query N` name.
    pub fn new_query_tab(&mut self, session: SessionId) -> TabId {
        let name = self
            .sessions
            .get_mut(session)
            .map_or_else(|| "Query 1".to_owned(), Session::query_name);
        let id = self.tabs.add(session, TabKind::Query);
        if let Some(t) = self.tabs.get_mut(id) {
            t.query = QueryState::named(&name, "");
        }
        id
    }

    /// A Query tab that has no connection yet (D2's `session?`): it sits on an unconnected session
    /// of its own with no title, which is what the tab strip and the picker read as "unbound". Run
    /// stays disabled until the picker binds it ([`AppState::rebind_query_tab`]).
    pub fn new_unbound_query_tab(&mut self) -> TabId {
        // Each unbound tab has a throwaway session, and the strip shows its name with no connection
        // after it: number it after every unbound tab already open, or two would both read `Query 1`.
        let unbound: Vec<String> = self
            .tabs_with_sessions()
            .filter(|(t, s)| t.kind == TabKind::Query && s.title.is_empty())
            .map(|(t, _)| t.query.active().name.clone())
            .collect();
        let session = self.sessions.add();
        if let Some(s) = self.sessions.get_mut(session) {
            s.title.clear();
            for name in &unbound {
                s.saw_query_name(name);
            }
        }
        self.new_query_tab(session)
    }

    /// ⌘T: a new Query tab on the active tab's session; with no tab, or an active session that
    /// holds no database connection (a form, a broker, a restored tab not yet dialled), an unbound
    /// one.
    pub fn new_query_tab_on_active(&mut self) -> TabId {
        if !self.tabs.is_empty() && self.active_session().conn.is_some() {
            let session = self.tabs.active().session;
            self.new_query_tab(session)
        } else {
            self.new_unbound_query_tab()
        }
    }

    /// Points the Query tab `tab` at `session`. The buffer, its history and its results are the
    /// tab's and stay; the session it leaves is not closed (D7), except an unconnected one nothing
    /// else uses (an unbound tab's own).
    pub fn rebind_query_tab(&mut self, tab: TabId, session: SessionId) {
        let Some(t) = self.tabs.get(tab) else { return };
        let (old, name) = (t.session, t.query.active().name.clone());
        if t.kind != TabKind::Query || old == session {
            return;
        }
        // An unbound tab was numbered by its own throwaway session, so its `Query 1` can already
        // belong to a tab of the session it lands on. Take the next number of that session's one
        // counter then, so a title is never shown twice; otherwise the new session just continues
        // after the name the tab brought.
        let taken = self
            .tabs
            .iter()
            .any(|o| o.id != tab && o.session == session && o.query.active().name == name);
        let renamed = if taken {
            self.sessions.get_mut(session).map(Session::query_name)
        } else {
            if let Some(s) = self.sessions.get_mut(session) {
                s.saw_query_name(&name);
            }
            None
        };
        if let (Some(new), Some(t)) = (renamed, self.tabs.get_mut(tab)) {
            t.query.active_mut().name = new;
        }
        if let Some(t) = self.tabs.get_mut(tab) {
            t.session = session;
            // A restored tab's pending dial was for the session it has just left.
            t.restore = None;
        }
        self.drop_session_if_unused(old);
    }

    /// Whether `tab` is the only tab on its session: leaving it leaves the session without a view.
    pub fn is_last_tab_of_session(&self, tab: TabId) -> bool {
        let Some(session) = self.session_id(tab) else {
            return false;
        };
        self.tabs.iter().filter(|t| t.session == session).count() == 1
    }

    /// View ▸ Query (⌘3): a Query tab on the active session; the active tab itself when it
    /// already is one.
    pub fn show_query(&mut self) -> TabId {
        if self.tabs.active().kind == TabKind::Query {
            return self.tabs.active().id;
        }
        self.new_query_tab_on_active()
    }

    /// A Form tab whose session has just connected becomes the first Query tab on it (or the
    /// broker's tab). Other kinds are left as they are: a restored Object tab stays an Object tab.
    pub fn connected_tab(&mut self, tab: TabId) {
        let Some(t) = self.tabs.get(tab) else { return };
        if t.kind != TabKind::Form {
            return;
        }
        let session = t.session;
        let broker = self
            .sessions
            .get(session)
            .is_some_and(|s| s.broker.is_some());
        let name = self.sessions.get_mut(session).map(Session::query_name);
        if let Some(t) = self.tabs.get_mut(tab) {
            t.restore = None;
            if broker {
                t.kind = TabKind::Broker;
            } else {
                t.kind = TabKind::Query;
                t.view = ViewTab::Query;
                t.query = QueryState::named(&name.unwrap_or_else(|| "Query 1".into()), "");
            }
        }
    }

    /// Puts `tab` on `session`, which already holds the connection it was about to dial, and
    /// drops the tab's own unused session (D1).
    pub fn join_session(&mut self, tab: TabId, session: SessionId) {
        let Some(old) = self.tabs.get(tab).map(|t| t.session) else {
            return;
        };
        if let Some(t) = self.tabs.get_mut(tab) {
            t.session = session;
        }
        self.drop_session_if_unused(old);
        self.connected_tab(tab);
    }

    /// What the tab strip says: the title, and the line under it (`main @ Shop` for an object,
    /// empty for the rest).
    pub fn tab_label(&self, t: &tabs::TabState) -> (String, String) {
        let Some(s) = self.sessions.get(t.session) else {
            return (String::new(), String::new());
        };
        match (t.kind, &t.selected) {
            (TabKind::Object, Some(o)) => {
                // Two Object tabs with one name (the same table on two connections) cannot be told
                // apart by the strip, so both name their connection; a unique title stays plain.
                let clash = self.tabs.iter().any(|u| {
                    u.id != t.id
                        && u.kind == TabKind::Object
                        && u.selected.as_ref().is_some_and(|x| x.name() == o.name())
                });
                let title = if clash {
                    format!("{} · {}", o.name(), s.title)
                } else {
                    o.name().to_owned()
                };
                (title, o.scope(&s.title))
            }
            // An unbound tab has no connection to name.
            (TabKind::Query, _) if s.title.is_empty() => {
                (t.query.active().name.clone(), String::new())
            }
            (TabKind::Query, _) => (
                format!("{} · {}", t.query.active().name, s.title),
                String::new(),
            ),
            _ => (s.title.clone(), String::new()),
        }
    }

    /// Which session `tab` works on, or `None` once the tab has been closed.
    pub fn session_id(&self, tab: TabId) -> Option<SessionId> {
        self.tabs.get(tab).map(|t| t.session)
    }

    /// The session `tab` works on, or `None` once the tab has been closed.
    pub fn session_of(&self, tab: TabId) -> Option<&Session> {
        self.sessions.get(self.tabs.get(tab)?.session)
    }

    /// The active tab's session. Every tab has one, so this cannot be absent.
    pub fn active_session(&self) -> &Session {
        self.session_of(self.tabs.active().id)
            .expect("every tab has a session")
    }

    pub fn active_session_mut(&mut self) -> &mut Session {
        let id = self.tabs.active().session;
        self.sessions.get_mut(id).expect("every tab has a session")
    }

    /// Every tab in strip order, with its session.
    pub fn tabs_with_sessions(&self) -> impl Iterator<Item = (&tabs::TabState, &Session)> {
        self.tabs
            .iter()
            .filter_map(|t| Some((t, self.sessions.get(t.session)?)))
    }

    /// A tab and its session together, both mutable (they are separate fields, which the two
    /// accessors above cannot express).
    pub fn tab_and_session_mut(
        &mut self,
        tab: TabId,
    ) -> Option<(&mut tabs::TabState, &mut Session)> {
        let t = self.tabs.get_mut(tab)?;
        let s = self.sessions.get_mut(t.session)?;
        Some((t, s))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A state with one Form tab, the shape most tests below start from.
    fn with_form() -> AppState {
        let mut state = AppState::new();
        state.add_tab();
        state
    }

    #[test]
    fn close_tab_is_available_while_a_tab_is_open() {
        let mut state = AppState::new();
        assert!(
            !state.can_close_tab(),
            "the empty state has nothing to close"
        );
        let tab = state.add_tab();
        assert!(state.can_close_tab());
        assert!(state.close_tab(tab));
        assert!(!state.can_close_tab());
    }

    #[test]
    fn a_new_tab_has_its_own_unconnected_session_and_closing_drops_it() {
        let mut state = with_form();
        let first = state.tabs.active().id;
        let second = state.add_tab();
        assert_ne!(
            state.session_of(first).unwrap().id,
            state.session_of(second).unwrap().id
        );
        assert_eq!(state.session_of(second).unwrap().title, "New Connection");
        assert_eq!(state.tabs.active().kind, TabKind::Form);
        let gone = state.tabs.active().session;
        assert!(state.close_tab(second));
        assert!(state.sessions.get(gone).is_none());
        assert!(state.session_of(second).is_none());
    }

    fn table(name: &str) -> SelectedObject {
        SelectedObject::Relation {
            schema: "main".into(),
            name: name.into(),
            kind: dbconn::RelationKind::Table,
        }
    }

    #[test]
    fn an_object_opens_once_per_session_and_is_then_focused() {
        let mut state = with_form();
        let s1 = state.tabs.active().session;
        let a = state.open_object(s1, table("customers"));
        let b = state.open_object(s1, table("orders"));
        assert_ne!(a, b);
        assert_eq!(state.open_object(s1, table("customers")), a);
        assert_eq!(state.tabs.active().id, a, "reopening focuses the open tab");
        assert_eq!(state.tabs.len(), 3, "the Form tab and two Object tabs");
        // The same name on another session is another object, whichever tab is in front.
        let other = state.add_tab();
        let s2 = state.tabs.get(other).unwrap().session;
        let c = state.open_object(s2, table("customers"));
        assert_ne!(c, a);
        assert_ne!(c, other);
        state.tabs.activate(a);
        assert_eq!(
            state.open_object(s2, table("customers")),
            c,
            "a click in B's tree opens on B's session while A's tab is in front"
        );
        assert_eq!(state.tabs.get(c).unwrap().session, s2);
    }

    #[test]
    fn relations_open_on_content_and_routines_on_structure() {
        let mut state = with_form();
        let s = state.tabs.active().session;
        let t = state.open_object(s, table("t"));
        assert_eq!(state.tabs.get(t).unwrap().view, ViewTab::Content);
        let r = state.open_object(
            s,
            SelectedObject::Routine {
                schema: "main".into(),
                id: "f(int)".into(),
                name: "f".into(),
                signature: "f(int)".into(),
            },
        );
        assert_eq!(state.tabs.get(r).unwrap().view, ViewTab::Structure);
    }

    /// A routine's id is an oid on PostgreSQL: the tab must carry the name, and the signature
    /// (which tells overloads apart) goes in the subtitle, not the title.
    #[test]
    fn a_routine_tab_is_titled_by_its_name_not_its_id() {
        let mut state = with_form();
        let s = state.tabs.active().session;
        let r = state.open_object(
            s,
            SelectedObject::Routine {
                schema: "public".into(),
                id: "16389".into(),
                name: "shots_order_total".into(),
                signature: "shots_order_total(integer)".into(),
            },
        );
        let (title, subtitle) = state.tab_label(state.tabs.get(r).unwrap());
        assert_eq!(title, "shots_order_total");
        assert!(
            subtitle.starts_with("shots_order_total(integer) · public @ "),
            "{subtitle}"
        );
        assert!(!title.contains("16389") && !subtitle.contains("16389"));
    }

    /// D7: only Disconnect closes a connection. Closing its tabs, even the last, leaves the
    /// session (and with it the tree and an open transaction) where the sidebar shows it.
    #[test]
    fn an_open_session_outlives_its_tabs_and_disconnect_takes_them_all() {
        let mut state = with_form();
        let form = state.tabs.active().id;
        let session = state.tabs.active().session;
        // Stand in for a connection: `is_open` reads the link.
        state.sessions.get_mut(session).unwrap().link = sessions::Link::Connected;
        let object = state.open_object(session, table("t"));
        let query = state.new_query_tab(session);
        assert!(state.close_tab(object));
        assert!(state.close_tab(query));
        assert!(state.close_tab(form));
        assert!(state.tabs.is_empty());
        assert!(
            state.sessions.get(session).is_some(),
            "the last tab closing does not disconnect"
        );
        let q = state.new_query_tab(session);
        state.close_session(session);
        assert!(state.tabs.get(q).is_none(), "Disconnect closes its tabs");
        assert!(state.sessions.get(session).is_none());
    }

    #[test]
    fn query_tabs_are_numbered_per_session_and_title_says_which_connection() {
        let mut state = with_form();
        state.active_session_mut().title = "Shop".into();
        let session = state.tabs.active().session;
        let a = state.new_query_tab(session);
        let b = state.new_query_tab(session);
        let label = |state: &AppState, id| state.tab_label(state.tabs.get(id).unwrap());
        assert_eq!(label(&state, a).0, "Query 1 · Shop");
        assert_eq!(label(&state, b).0, "Query 2 · Shop");
        let o = state.open_object(session, table("customers"));
        assert_eq!(
            label(&state, o),
            ("customers".to_owned(), "main @ Shop".to_owned())
        );
    }

    /// F3 item 7: the strip must not show two tabs both called `customers`; the connection is
    /// added to both, and comes off again when the other one closes.
    #[test]
    fn same_name_object_tabs_name_their_connection_only_while_they_clash() {
        let mut state = AppState::new();
        let a = state.sessions.add();
        let b = state.sessions.add();
        state.sessions.get_mut(a).unwrap().title = "Shop".into();
        state.sessions.get_mut(b).unwrap().title = "Archive".into();
        let label = |state: &AppState, id| state.tab_label(state.tabs.get(id).unwrap()).0;
        let t1 = state.open_object(a, table("customers"));
        let other = state.open_object(a, table("orders"));
        assert_eq!(label(&state, t1), "customers");
        let t2 = state.open_object(b, table("customers"));
        assert_eq!(label(&state, t1), "customers · Shop");
        assert_eq!(label(&state, t2), "customers · Archive");
        assert_eq!(label(&state, other), "orders", "a unique title stays plain");
        assert!(state.close_tab(t2));
        assert_eq!(
            label(&state, t1),
            "customers",
            "recomputed when a tab closes"
        );
    }

    #[test]
    fn query_shortcut_opens_a_tab_unless_one_is_already_in_front() {
        let mut state = with_form();
        let s = state.tabs.active().session;
        let o = state.open_object(s, table("t"));
        let q = state.show_query();
        assert_ne!(q, o);
        assert_eq!(state.tabs.get(q).unwrap().kind, TabKind::Query);
        assert_eq!(state.show_query(), q, "already on a Query tab: nothing new");
        assert_eq!(state.tabs.len(), 3);
        assert_ne!(state.new_query_tab_on_active(), q, "⌘T always opens one");
    }

    #[test]
    fn a_form_tab_becomes_a_query_tab_on_connect_and_others_stay() {
        let mut state = with_form();
        let form = state.tabs.active().id;
        let s = state.tabs.active().session;
        state.connected_tab(form);
        let t = state.tabs.get(form).unwrap();
        assert_eq!((t.kind, t.view), (TabKind::Query, ViewTab::Query));
        let o = state.open_object(s, table("t"));
        state.connected_tab(o);
        assert_eq!(state.tabs.get(o).unwrap().kind, TabKind::Object);
    }

    #[test]
    fn joining_a_session_drops_the_forms_own_empty_one() {
        let mut state = with_form();
        let open = state.tabs.active().session;
        let form = state.add_tab();
        let own = state.tabs.get(form).unwrap().session;
        state.join_session(form, open);
        assert_eq!(state.tabs.get(form).unwrap().session, open);
        assert!(state.sessions.get(own).is_none());
        assert_eq!(state.tabs.get(form).unwrap().kind, TabKind::Query);
    }

    /// L2c: the buffer is the tab's, the connection is the session's. Rebinding moves the tab and
    /// nothing else, and only an unconnected session of nobody's goes away.
    #[test]
    fn rebinding_a_query_tab_keeps_its_buffer_and_leaves_the_old_session_open() {
        let mut state = AppState::new();
        let a = state.sessions.add();
        let b = state.sessions.add();
        for s in [a, b] {
            state.sessions.get_mut(s).unwrap().link = sessions::Link::Connected;
        }
        state.sessions.get_mut(a).unwrap().title = "Shop".into();
        state.sessions.get_mut(b).unwrap().title = "Archive".into();
        let tab = state.new_query_tab(a);
        state.tabs.get_mut(tab).unwrap().query.active_mut().text = "SELECT 1".into();
        assert!(state.is_last_tab_of_session(tab));
        state.rebind_query_tab(tab, b);
        let t = state.tabs.get(tab).unwrap();
        assert_eq!(t.session, b);
        assert_eq!(t.query.active().text, "SELECT 1");
        assert_eq!(
            state.tab_label(t).0,
            "Query 1 · Archive",
            "the title follows"
        );
        assert!(state.sessions.get(a).is_some(), "D7: the old session stays");
        // The next tab on Archive does not reuse the name the rebound tab brought.
        let next = state.new_query_tab(b);
        assert_eq!(state.tabs.get(next).unwrap().query.active().name, "Query 2");
    }

    #[test]
    fn an_unbound_query_tab_has_no_connection_in_its_title_and_loses_its_session_when_bound() {
        let mut state = AppState::new();
        let tab = state.new_unbound_query_tab();
        let own = state.tabs.get(tab).unwrap().session;
        assert_eq!(state.tab_label(state.tabs.get(tab).unwrap()).0, "Query 1");
        assert!(state.session_of(tab).unwrap().conn.is_none());
        let open = state.sessions.add();
        state.sessions.get_mut(open).unwrap().link = sessions::Link::Connected;
        state.rebind_query_tab(tab, open);
        assert!(state.sessions.get(own).is_none(), "its empty session goes");
        // ⌘T on an active tab with no connection makes another unbound tab, not a tab on nothing.
        let form = state.add_tab();
        state.tabs.activate(form);
        let q = state.new_query_tab_on_active();
        assert!(state.session_of(q).unwrap().title.is_empty());
    }

    /// L3b: an unbound tab brings a `Query 1` from its own throwaway session; bound to a session that
    /// already shows a `Query 1`, it must not repeat that title.
    #[test]
    fn binding_an_unbound_tab_never_repeats_a_title_of_the_session() {
        let mut state = AppState::new();
        let shop = state.sessions.add();
        state.sessions.get_mut(shop).unwrap().link = sessions::Link::Connected;
        state.sessions.get_mut(shop).unwrap().title = "Shop".into();
        let first = state.new_query_tab(shop);
        let unbound = state.new_unbound_query_tab();
        assert_eq!(
            state.tabs.get(unbound).unwrap().query.active().name,
            "Query 1"
        );
        state.rebind_query_tab(unbound, shop);
        let titles: Vec<String> = [first, unbound]
            .iter()
            .map(|t| state.tab_label(state.tabs.get(*t).unwrap()).0)
            .collect();
        assert_eq!(titles, ["Query 1 · Shop", "Query 2 · Shop"]);
        let next = state.new_query_tab(shop);
        assert_eq!(state.tabs.get(next).unwrap().query.active().name, "Query 3");
    }

    /// Unbound tabs show no connection after their name, so two of them must not share a number.
    #[test]
    fn unbound_tabs_never_share_a_title() {
        let mut state = AppState::new();
        let a = state.new_unbound_query_tab();
        let b = state.new_unbound_query_tab();
        let titles: Vec<String> = [a, b]
            .iter()
            .map(|t| state.tab_label(state.tabs.get(*t).unwrap()).0)
            .collect();
        assert_eq!(titles, ["Query 1", "Query 2"]);
    }
}
