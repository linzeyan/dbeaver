//! The connection tab strip as plain data. No Slint types: the UI is a view of this.

use super::navigator::SelectedObject;
use super::query::QueryState;
use super::sessions::SessionId;
use crate::store::connections::SavedConnection;

/// Stable identity of a tab. Never reused within a run, so a stale id from a
/// callback that raced a close finds nothing instead of finding another tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TabId(pub u64);

/// Which of the three panes a tab is showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ViewTab {
    #[default]
    Structure,
    Content,
    Query,
}

/// What a restored tab still has to put back once it is shown or connected. Built from the
/// session file; nothing here has touched a server.
#[derive(Debug, Clone, Default)]
pub struct Restore {
    /// The form to show when this tab becomes active: a saved connection's row, or a draft.
    pub saved: Option<uuid::Uuid>,
    pub draft: Option<SavedConnection>,
    /// Put back as the tab's selection once it has connected.
    pub selected: Option<SelectedObject>,
}

#[derive(Debug)]
pub struct TabState {
    pub id: TabId,
    /// The connection this tab works on. In L2a each tab has its own.
    pub session: SessionId,
    pub view: ViewTab,
    /// The one object selected in the tree. Phase 08 shows a relation's rows.
    pub selected: Option<SelectedObject>,
    /// The Query view's buffers. In memory only until Phase 18.
    pub query: QueryState,
    /// How many staged row changes the Content tab holds. Written by `editing::push_edit`;
    /// read by `AppState::can_redial` and by the quit/close questions.
    pub staged_edits: usize,
    /// Set on a tab rebuilt from the session file, until it has been shown and connected.
    pub restore: Option<Restore>,
}

#[derive(Debug)]
pub struct Tabs {
    tabs: Vec<TabState>,
    /// Always a valid index: there is never zero tabs.
    active: usize,
    next_id: u64,
}

impl Tabs {
    /// One tab on `session`, active.
    pub fn new(session: SessionId) -> Self {
        let mut tabs = Tabs {
            tabs: Vec::new(),
            active: 0,
            next_id: 1,
        };
        tabs.add(session);
        tabs
    }

    /// Appends a tab on `session` and activates it.
    pub fn add(&mut self, session: SessionId) -> TabId {
        let id = TabId(self.next_id);
        self.next_id += 1;
        self.tabs.push(TabState {
            id,
            session,
            view: ViewTab::default(),
            selected: None,
            query: QueryState::new(),
            staged_edits: 0,
            restore: None,
        });
        self.active = self.tabs.len() - 1;
        id
    }

    /// Session restore: replaces the tabs by one fresh tab per session in `sessions` (the caller
    /// passes at least one) and makes `active` the active one (clamped). Returns their ids in order.
    pub fn reset_to(&mut self, sessions: &[SessionId], active: usize) -> Vec<TabId> {
        self.tabs.clear();
        let ids: Vec<TabId> = sessions.iter().map(|s| self.add(*s)).collect();
        self.active = active.min(ids.len() - 1);
        ids
    }

    /// Closes `id`. Refuses (returns `false`) when it is the last tab, and when
    /// no such tab exists. Closing the active tab activates its right neighbour,
    /// or the left one when it was the last in the strip; closing any other tab
    /// leaves the same tab active.
    pub fn close(&mut self, id: TabId) -> bool {
        if self.tabs.len() <= 1 {
            return false;
        }
        let Some(index) = self.index_of(id) else {
            return false;
        };
        self.tabs.remove(index);
        if index < self.active {
            self.active -= 1;
        } else if self.active >= self.tabs.len() {
            // The active tab was the rightmost and has gone: fall back to its left.
            self.active = self.tabs.len() - 1;
        }
        // index == active and not rightmost: the right neighbour slid into `index`.
        true
    }

    /// Makes `id` the active tab; an unknown id changes nothing.
    pub fn activate(&mut self, id: TabId) {
        if let Some(index) = self.index_of(id) {
            self.active = index;
        }
    }

    pub fn next(&mut self) {
        self.active = (self.active + 1) % self.tabs.len();
    }

    pub fn previous(&mut self) {
        self.active = (self.active + self.tabs.len() - 1) % self.tabs.len();
    }

    pub fn active(&self) -> &TabState {
        &self.tabs[self.active]
    }

    pub fn active_mut(&mut self) -> &mut TabState {
        &mut self.tabs[self.active]
    }

    /// The tab `id` names, or `None` if it has been closed since (a result that arrives
    /// for a closed tab finds nothing).
    pub fn get_mut(&mut self, id: TabId) -> Option<&mut TabState> {
        self.tabs.iter_mut().find(|t| t.id == id)
    }

    /// Selects `object` on the active tab. A routine or a sequence has no rows, so choosing one
    /// while on Content moves to Structure; Query stays where it is.
    pub fn select(&mut self, object: SelectedObject) {
        let tab = &mut self.tabs[self.active];
        if tab.view == ViewTab::Content && !matches!(object, SelectedObject::Relation { .. }) {
            tab.view = ViewTab::Structure;
        }
        tab.selected = Some(object);
    }

    /// Sets which pane the active tab shows.
    pub fn set_view(&mut self, view: ViewTab) {
        self.tabs[self.active].view = view;
    }

    pub fn len(&self) -> usize {
        self.tabs.len()
    }

    pub fn iter(&self) -> impl Iterator<Item = &TabState> {
        self.tabs.iter()
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = &mut TabState> {
        self.tabs.iter_mut()
    }

    pub fn get(&self, id: TabId) -> Option<&TabState> {
        self.tabs.iter().find(|t| t.id == id)
    }

    fn index_of(&self, id: TabId) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn new_tabs() -> Tabs {
        Tabs::new(SessionId(1))
    }

    fn add(tabs: &mut Tabs) -> TabId {
        tabs.add(SessionId(tabs.len() as u64 + 100))
    }

    fn sessions(n: u64) -> Vec<SessionId> {
        (0..n).map(SessionId).collect()
    }

    fn ids(tabs: &Tabs) -> Vec<u64> {
        tabs.iter().map(|t| t.id.0).collect()
    }

    #[test]
    fn selecting_a_routine_leaves_content_for_structure_but_not_query() {
        let routine = || SelectedObject::Routine {
            schema: "s".into(),
            id: "f".into(),
        };
        let mut tabs = new_tabs();
        tabs.set_view(ViewTab::Content);
        tabs.select(routine());
        assert_eq!(tabs.active().view, ViewTab::Structure);
        tabs.set_view(ViewTab::Query);
        tabs.select(routine());
        assert_eq!(tabs.active().view, ViewTab::Query);
        tabs.set_view(ViewTab::Content);
        tabs.select(SelectedObject::Relation {
            schema: "s".into(),
            name: "t".into(),
            kind: dbconn::RelationKind::Table,
        });
        assert_eq!(tabs.active().view, ViewTab::Content);
    }

    #[test]
    fn reset_to_builds_the_restored_strip() {
        let mut tabs = new_tabs();
        let ids = tabs.reset_to(&sessions(3), 1);
        assert_eq!(ids.len(), 3);
        assert_eq!(tabs.len(), 3);
        assert_eq!(tabs.active().id, ids[1]);
        let ids = tabs.reset_to(&sessions(2), 9);
        assert_eq!(tabs.active().id, ids[1], "an index past the end is clamped");
        assert_eq!(tabs.reset_to(&sessions(1), 0).len(), 1);
    }

    #[test]
    fn starts_with_one_new_connection_tab() {
        let tabs = new_tabs();
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs.active().view, ViewTab::Structure);
    }

    #[test]
    fn last_tab_refuses_to_close() {
        let mut tabs = new_tabs();
        let only = tabs.active().id;
        assert!(!tabs.close(only));
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs.active().id, only);
    }

    #[test]
    fn closing_an_unknown_id_is_refused() {
        let mut tabs = new_tabs();
        add(&mut tabs);
        assert!(!tabs.close(TabId(999)));
        assert_eq!(tabs.len(), 2);
    }

    #[test]
    fn add_appends_and_activates() {
        let mut tabs = new_tabs();
        let first = tabs.active().id;
        let second = add(&mut tabs);
        assert_ne!(first, second);
        assert_eq!(tabs.active().id, second);
        assert_eq!(ids(&tabs), vec![first.0, second.0]);
    }

    #[test]
    fn ids_are_not_reused_after_close() {
        let mut tabs = new_tabs();
        let b = add(&mut tabs);
        assert!(tabs.close(b));
        let c = add(&mut tabs);
        assert_ne!(b, c);
    }

    #[test]
    fn next_and_previous_wrap() {
        let mut tabs = new_tabs();
        let a = tabs.active().id;
        let b = add(&mut tabs);
        let c = add(&mut tabs);
        assert_eq!(tabs.active().id, c);
        tabs.next();
        assert_eq!(tabs.active().id, a, "next wraps from last to first");
        tabs.previous();
        assert_eq!(tabs.active().id, c, "previous wraps from first to last");
        tabs.previous();
        assert_eq!(tabs.active().id, b);
    }

    #[test]
    fn next_and_previous_with_one_tab_stay_put() {
        let mut tabs = new_tabs();
        let a = tabs.active().id;
        tabs.next();
        assert_eq!(tabs.active().id, a);
        tabs.previous();
        assert_eq!(tabs.active().id, a);
    }

    #[test]
    fn closing_active_tab_activates_right_neighbour() {
        let mut tabs = new_tabs();
        let a = tabs.active().id;
        let b = add(&mut tabs);
        let c = add(&mut tabs);
        tabs.activate(b);
        assert!(tabs.close(b));
        assert_eq!(tabs.active().id, c);
        assert_eq!(ids(&tabs), vec![a.0, c.0]);
    }

    #[test]
    fn closing_active_first_tab_activates_right_neighbour() {
        let mut tabs = new_tabs();
        let a = tabs.active().id;
        let b = add(&mut tabs);
        tabs.activate(a);
        assert!(tabs.close(a));
        assert_eq!(tabs.active().id, b);
    }

    #[test]
    fn closing_active_last_tab_activates_left_neighbour() {
        let mut tabs = new_tabs();
        let _a = tabs.active().id;
        let b = add(&mut tabs);
        let c = add(&mut tabs);
        assert_eq!(tabs.active().id, c);
        assert!(tabs.close(c));
        assert_eq!(tabs.active().id, b);
    }

    #[test]
    fn closing_an_inactive_tab_keeps_the_active_one() {
        let mut tabs = new_tabs();
        let a = tabs.active().id;
        let b = add(&mut tabs);
        let c = add(&mut tabs);
        // Active is c; close one to its left, then (after re-activating) one to its right.
        assert!(tabs.close(a));
        assert_eq!(tabs.active().id, c);
        tabs.activate(b);
        assert!(tabs.close(c));
        assert_eq!(tabs.active().id, b);
    }

    #[test]
    fn activate_unknown_id_changes_nothing() {
        let mut tabs = new_tabs();
        let a = tabs.active().id;
        add(&mut tabs);
        tabs.activate(TabId(999));
        assert_ne!(tabs.active().id, a);
    }

    #[test]
    fn view_is_per_tab() {
        let mut tabs = new_tabs();
        let a = tabs.active().id;
        tabs.set_view(ViewTab::Query);
        add(&mut tabs);
        assert_eq!(tabs.active().view, ViewTab::Structure);
        tabs.activate(a);
        assert_eq!(tabs.active().view, ViewTab::Query);
    }
}
