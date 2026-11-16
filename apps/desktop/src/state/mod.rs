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

pub use sessions::{Session, SessionId, Sessions};
pub use tabs::{TabId, Tabs, ViewTab};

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

    /// Appends a tab on a session of its own and activates it.
    pub fn add_tab(&mut self) -> TabId {
        let session = self.sessions.add();
        self.tabs.add(session)
    }

    /// Closes `id` and drops its session (L2a: nothing else uses it). Same refusals as
    /// [`Tabs::close`].
    pub fn close_tab(&mut self, id: TabId) -> bool {
        let Some(session) = self.tabs.get(id).map(|t| t.session) else {
            return false;
        };
        if !self.tabs.close(id) {
            return false;
        }
        self.sessions.remove(session);
        true
    }

    /// Session restore: `count` fresh tabs (at least one), each on a new session; the old
    /// sessions are dropped. Returns the tab ids in order.
    pub fn reset_tabs(&mut self, count: usize, active: usize) -> Vec<TabId> {
        self.sessions.clear();
        let sessions: Vec<SessionId> = (0..count.max(1)).map(|_| self.sessions.add()).collect();
        self.tabs.reset_to(&sessions, active)
    }

    /// Which session `tab` works on, or `None` once the tab has been closed.
    pub fn session_id(&self, tab: TabId) -> Option<SessionId> {
        self.tabs.get(tab).map(|t| t.session)
    }

    /// The session `tab` works on, or `None` once the tab has been closed.
    pub fn session_of(&self, tab: TabId) -> Option<&Session> {
        self.sessions.get(self.tabs.get(tab)?.session)
    }

    pub fn session_of_mut(&mut self, tab: TabId) -> Option<&mut Session> {
        let session = self.tabs.get(tab)?.session;
        self.sessions.get_mut(session)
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
        let gone = state.tabs.active().session;
        assert!(state.close_tab(second));
        assert!(state.sessions.get(gone).is_none());
        assert!(state.session_of(second).is_none());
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
