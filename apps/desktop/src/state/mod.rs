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
    /// One tab on one fresh session.
    pub fn new() -> Self {
        let mut sessions = Sessions::default();
        let first = sessions.add();
        AppState {
            tabs: Tabs::new(first),
            sessions,
            show_system: false,
        }
    }

    /// Whether "Close Tab" can do anything: the last tab is never closed.
    pub fn can_close_tab(&self) -> bool {
        self.tabs.len() > 1
    }

    /// File ▸ New Connection Tab: a Form tab on a session of its own, active.
    pub fn add_tab(&mut self) -> TabId {
        let session = self.sessions.add();
        self.tabs.add(session, TabKind::Form)
    }

    /// Closes `id`. Same refusals as [`Tabs::close`]. The session goes with its last tab, and
    /// never before: closing one of several tabs on a connection leaves the connection open.
    pub fn close_tab(&mut self, id: TabId) -> bool {
        let Some(session) = self.tabs.get(id).map(|t| t.session) else {
            return false;
        };
        if !self.tabs.close(id) {
            return false;
        }
        if !self.tabs.iter().any(|t| t.session == session) {
            self.sessions.remove(session);
        }
        true
    }

    /// Whether `tab` is the only one left on its session: closing it closes the connection.
    pub fn is_last_on_session(&self, tab: TabId) -> bool {
        let Some(t) = self.tabs.get(tab) else {
            return false;
        };
        self.tabs
            .iter()
            .filter(|o| o.session == t.session)
            .all(|o| o.id == tab)
    }

    /// The Object tab of `object` on the active tab's session: focused if open, else opened
    /// (Content for a relation, Structure for a routine or a sequence, spec §3).
    pub fn open_object(&mut self, object: SelectedObject) -> TabId {
        let session = self.tabs.active().session;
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

    /// ⌘T: a new Query tab on the active tab's session.
    pub fn new_query_tab_on_active(&mut self) -> TabId {
        let session = self.tabs.active().session;
        self.new_query_tab(session)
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
        if !self.tabs.iter().any(|t| t.session == old) {
            self.sessions.remove(old);
        }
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
                (o.name().to_owned(), format!("{} @ {}", o.schema(), s.title))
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

    /// Whether `tab` may drop its session for a new one on another database.
    ///
    /// Refuses while the session has an open transaction or any tab on it has unsaved edits,
    /// because swapping the connection would lose both.
    pub fn can_redial(&self, tab: TabId) -> Result<(), String> {
        let Some(t) = self.tabs.get(tab) else {
            return Ok(());
        };
        let staged: usize = self
            .tabs
            .iter()
            .filter(|o| o.session == t.session)
            .map(|o| o.staged_edits)
            .sum();
        let tx_open = self.sessions.get(t.session).is_some_and(Session::tx_open);
        sessions::redial_refusal(staged, tx_open)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_tab_is_unavailable_on_the_last_tab_only() {
        let mut state = AppState::new();
        assert!(!state.can_close_tab());
        state.add_tab();
        assert!(state.can_close_tab());
    }

    #[test]
    fn a_new_tab_has_its_own_unconnected_session_and_closing_drops_it() {
        let mut state = AppState::new();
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
        let mut state = AppState::new();
        let a = state.open_object(table("customers"));
        let b = state.open_object(table("orders"));
        assert_ne!(a, b);
        assert_eq!(state.open_object(table("customers")), a);
        assert_eq!(state.tabs.active().id, a, "reopening focuses the open tab");
        assert_eq!(state.tabs.len(), 3, "the Form tab and two Object tabs");
        // The same name on another session is another object.
        let other = state.add_tab();
        let c = state.open_object(table("customers"));
        assert_ne!(c, a);
        assert_ne!(c, other);
    }

    #[test]
    fn relations_open_on_content_and_routines_on_structure() {
        let mut state = AppState::new();
        let t = state.open_object(table("t"));
        assert_eq!(state.tabs.get(t).unwrap().view, ViewTab::Content);
        let r = state.open_object(SelectedObject::Routine {
            schema: "main".into(),
            id: "f(int)".into(),
        });
        assert_eq!(state.tabs.get(r).unwrap().view, ViewTab::Structure);
    }

    #[test]
    fn closing_one_of_two_tabs_keeps_the_session_and_the_last_drops_it() {
        let mut state = AppState::new();
        let first = state.tabs.active().id;
        let session = state.tabs.active().session;
        let object = state.open_object(table("t"));
        let query = state.new_query_tab(session);
        assert!(!state.is_last_on_session(object));
        assert!(state.close_tab(object));
        assert!(state.sessions.get(session).is_some());
        assert!(state.close_tab(query));
        assert!(
            state.sessions.get(session).is_some(),
            "the Form tab remains"
        );
        assert!(state.is_last_on_session(first));
    }

    #[test]
    fn query_tabs_are_numbered_per_session_and_title_says_which_connection() {
        let mut state = AppState::new();
        state.active_session_mut().title = "Shop".into();
        let session = state.tabs.active().session;
        let a = state.new_query_tab(session);
        let b = state.new_query_tab(session);
        let label = |state: &AppState, id| state.tab_label(state.tabs.get(id).unwrap());
        assert_eq!(label(&state, a).0, "Query 1 · Shop");
        assert_eq!(label(&state, b).0, "Query 2 · Shop");
        let o = state.open_object(table("customers"));
        assert_eq!(
            label(&state, o),
            ("customers".to_owned(), "main @ Shop".to_owned())
        );
    }

    #[test]
    fn query_shortcut_opens_a_tab_unless_one_is_already_in_front() {
        let mut state = AppState::new();
        let o = state.open_object(table("t"));
        let q = state.show_query();
        assert_ne!(q, o);
        assert_eq!(state.tabs.get(q).unwrap().kind, TabKind::Query);
        assert_eq!(state.show_query(), q, "already on a Query tab: nothing new");
        assert_eq!(state.tabs.len(), 3);
        assert_ne!(state.new_query_tab_on_active(), q, "⌘T always opens one");
    }

    #[test]
    fn a_form_tab_becomes_a_query_tab_on_connect_and_others_stay() {
        let mut state = AppState::new();
        let form = state.tabs.active().id;
        state.connected_tab(form);
        let t = state.tabs.get(form).unwrap();
        assert_eq!((t.kind, t.view), (TabKind::Query, ViewTab::Query));
        let o = state.open_object(table("t"));
        state.connected_tab(o);
        assert_eq!(state.tabs.get(o).unwrap().kind, TabKind::Object);
    }

    #[test]
    fn joining_a_session_drops_the_forms_own_empty_one() {
        let mut state = AppState::new();
        let open = state.tabs.active().session;
        let form = state.add_tab();
        let own = state.tabs.get(form).unwrap().session;
        state.join_session(form, open);
        assert_eq!(state.tabs.get(form).unwrap().session, open);
        assert!(state.sessions.get(own).is_none());
        assert_eq!(state.tabs.get(form).unwrap().kind, TabKind::Query);
    }

    #[test]
    fn redial_is_refused_for_staged_edits_on_any_tab_of_the_session() {
        let mut state = AppState::new();
        let tab = state.tabs.active().id;
        assert!(state.can_redial(tab).is_ok());
        state.tabs.active_mut().staged_edits = 1;
        assert!(state.can_redial(tab).is_err());
    }
}
