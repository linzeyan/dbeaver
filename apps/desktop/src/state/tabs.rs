//! The tab strip as plain data. No Slint types: the UI is a view of this.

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

/// What a tab is. The key of each kind lives in `TabState`'s fields rather than in the variants,
/// so the per-tab controllers (content, structure, query, broker) keep keying on `TabId`:
///
/// * `Form`: the connection page; its session is its own and unconnected. `restore` holds the
///   saved id or draft it shows.
/// * `Object`: one relation, routine or sequence of the session, in `selected`; `view` is
///   Content or Structure.
/// * `Query`: one buffer (`query` holds exactly one) run on the session; `view` is Query.
/// * `Broker`: the session's broker pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabKind {
    Form,
    Object,
    Query,
    Broker,
}

/// What a restored tab still has to put back once it is shown. Built from the session file;
/// nothing here has touched a server. The connection it names is dialled when the tab is first
/// shown.
#[derive(Debug, Clone, Default)]
pub struct Restore {
    /// A saved connection's row, or a draft, for the form (and for the dial of a non-Form tab).
    pub saved: Option<uuid::Uuid>,
    pub draft: Option<SavedConnection>,
    /// The database of the saved connection this tab was on (D1: sessions are keyed by it), when
    /// it differs from the connection's own. Only a non-Form tab carries it.
    pub database: Option<String>,
}

impl Restore {
    /// Whether there is something to dial: a saved connection, or a draft with an address. A
    /// saved connection that has since been deleted leaves a blank draft, which is not.
    pub fn dialable(&self) -> bool {
        self.saved.is_some()
            || self
                .draft
                .as_ref()
                .is_some_and(|d| !d.host.is_empty() || !d.path.is_empty())
    }
}

#[derive(Debug)]
pub struct TabState {
    pub id: TabId,
    pub kind: TabKind,
    /// The connection this tab works on. Tabs of one saved connection and database share it.
    pub session: SessionId,
    pub view: ViewTab,
    /// An Object tab's object. `None` on the other kinds.
    pub selected: Option<SelectedObject>,
    /// A Query tab's buffer (exactly one).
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
    /// An index into `tabs` while any is open; meaningless while none is.
    active: usize,
    next_id: u64,
    /// What `active()` answers while no tab is open (the empty state). The controllers all key on
    /// "the active tab" and its session; a stand-in on an unconnected session of its own lets
    /// them see "nothing connected" as they always have, instead of each learning about `None`.
    /// It is never listed, never saved and never closed.
    idle: TabState,
}

fn blank(id: TabId, session: SessionId, kind: TabKind) -> TabState {
    TabState {
        id,
        kind,
        session,
        view: match kind {
            TabKind::Query => ViewTab::Query,
            TabKind::Object => ViewTab::Content,
            _ => ViewTab::Structure,
        },
        selected: None,
        query: QueryState::new(),
        staged_edits: 0,
        restore: None,
    }
}

impl Tabs {
    /// No tab open; `idle_session` is the unconnected session the stand-in sits on.
    pub fn new(idle_session: SessionId) -> Self {
        Tabs {
            tabs: Vec::new(),
            active: 0,
            next_id: 1,
            idle: blank(TabId(0), idle_session, TabKind::Form),
        }
    }

    /// Whether no tab is open (the content area shows the empty state).
    pub fn is_empty(&self) -> bool {
        self.tabs.is_empty()
    }

    /// Points the stand-in at a new session (session restore drops every session).
    pub fn set_idle_session(&mut self, session: SessionId) {
        self.idle.session = session;
    }

    /// Appends a tab of `kind` on `session` and activates it.
    pub fn add(&mut self, session: SessionId, kind: TabKind) -> TabId {
        let id = TabId(self.next_id);
        self.next_id += 1;
        self.tabs.push(blank(id, session, kind));
        self.active = self.tabs.len() - 1;
        id
    }

    /// Session restore: drops every tab; the caller adds the restored ones.
    pub fn clear(&mut self) {
        self.tabs.clear();
    }

    /// Makes the tab at `index` (clamped) the active one.
    pub fn set_active_index(&mut self, index: usize) {
        self.active = index.min(self.tabs.len().saturating_sub(1));
    }

    /// Closes `id`. Refuses (returns `false`) when no such tab exists. Closing the active tab
    /// activates its right neighbour, or the left one when it was the last in the strip; closing
    /// any other tab leaves the same tab active. Closing the last tab leaves the empty state.
    pub fn close(&mut self, id: TabId) -> bool {
        let Some(index) = self.index_of(id) else {
            return false;
        };
        self.tabs.remove(index);
        if index < self.active {
            self.active -= 1;
        } else if self.active >= self.tabs.len() {
            // The active tab was the rightmost and has gone: fall back to its left.
            self.active = self.tabs.len().saturating_sub(1);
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
        if !self.tabs.is_empty() {
            self.active = (self.active + 1) % self.tabs.len();
        }
    }

    pub fn previous(&mut self) {
        if !self.tabs.is_empty() {
            self.active = (self.active + self.tabs.len() - 1) % self.tabs.len();
        }
    }

    /// The tab in front; the idle stand-in while none is open.
    pub fn active(&self) -> &TabState {
        self.tabs.get(self.active).unwrap_or(&self.idle)
    }

    pub fn active_mut(&mut self) -> &mut TabState {
        match self.tabs.get_mut(self.active) {
            Some(t) => t,
            None => &mut self.idle,
        }
    }

    /// The tab `id` names, or `None` if it has been closed since (a result that arrives
    /// for a closed tab finds nothing).
    pub fn get_mut(&mut self, id: TabId) -> Option<&mut TabState> {
        if id == self.idle.id {
            return Some(&mut self.idle);
        }
        self.tabs.iter_mut().find(|t| t.id == id)
    }

    /// Points the active Object tab at `object` (a foreign-key jump moves it in place). A routine
    /// or a sequence has no rows, so choosing one while on Content moves to Structure.
    pub fn select(&mut self, object: SelectedObject) {
        let tab = self.active_mut();
        if tab.view == ViewTab::Content && !matches!(object, SelectedObject::Relation { .. }) {
            tab.view = ViewTab::Structure;
        }
        tab.selected = Some(object);
    }

    /// Sets which pane the active tab shows.
    pub fn set_view(&mut self, view: ViewTab) {
        self.active_mut().view = view;
    }

    /// The Object tab of `session` showing `object`, if one is open.
    pub fn find_object(&self, session: SessionId, object: &SelectedObject) -> Option<TabId> {
        self.tabs
            .iter()
            .find(|t| {
                t.kind == TabKind::Object
                    && t.session == session
                    && t.selected.as_ref() == Some(object)
            })
            .map(|t| t.id)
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
        if id == self.idle.id {
            return Some(&self.idle);
        }
        self.tabs.iter().find(|t| t.id == id)
    }

    /// The Form tab that edits saved connection `saved`, if one is open.
    pub fn find_form(&self, saved: uuid::Uuid) -> Option<TabId> {
        self.tabs
            .iter()
            .find(|t| {
                t.kind == TabKind::Form
                    && t.restore.as_ref().is_some_and(|r| r.saved == Some(saved))
            })
            .map(|t| t.id)
    }

    /// The Broker tab of `session`, if one is open.
    pub fn find_broker(&self, session: SessionId) -> Option<TabId> {
        self.tabs
            .iter()
            .find(|t| t.kind == TabKind::Broker && t.session == session)
            .map(|t| t.id)
    }

    fn index_of(&self, id: TabId) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One Form tab on session 1, the way the tests below want a strip to start from.
    fn new_tabs() -> Tabs {
        let mut tabs = Tabs::new(SessionId(1000));
        tabs.add(SessionId(1), TabKind::Form);
        tabs
    }

    fn add(tabs: &mut Tabs) -> TabId {
        tabs.add(SessionId(tabs.len() as u64 + 100), TabKind::Form)
    }

    fn ids(tabs: &Tabs) -> Vec<u64> {
        tabs.iter().map(|t| t.id.0).collect()
    }

    #[test]
    fn selecting_a_routine_leaves_content_for_structure_but_not_query() {
        let routine = || SelectedObject::Routine {
            schema: "s".into(),
            id: "f".into(),
            name: "f".into(),
            signature: "f()".into(),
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
    fn set_active_index_clamps() {
        let mut tabs = new_tabs();
        let a = tabs.active().id;
        let b = add(&mut tabs);
        tabs.set_active_index(0);
        assert_eq!(tabs.active().id, a);
        tabs.set_active_index(9);
        assert_eq!(tabs.active().id, b);
    }

    #[test]
    fn an_object_is_found_on_its_own_session_only() {
        let obj = SelectedObject::Sequence {
            schema: "s".into(),
            name: "q".into(),
        };
        let mut tabs = new_tabs();
        let t = tabs.add(SessionId(7), TabKind::Object);
        tabs.get_mut(t).unwrap().selected = Some(obj.clone());
        assert_eq!(tabs.find_object(SessionId(7), &obj), Some(t));
        assert_eq!(
            tabs.find_object(SessionId(8), &obj),
            None,
            "the same name on another session is another object"
        );
    }

    #[test]
    fn starts_with_no_tab_and_a_stand_in_for_the_active_one() {
        let tabs = Tabs::new(SessionId(5));
        assert!(tabs.is_empty());
        assert_eq!(tabs.len(), 0, "the stand-in is never listed");
        assert_eq!(tabs.active().session, SessionId(5));
        assert!(tabs.iter().next().is_none());
    }

    /// The empty state is reachable by closing everything (dbx), so the last tab must close, and
    /// the controllers that ask for "the active tab" keep getting an answer.
    #[test]
    fn closing_the_last_tab_leaves_the_empty_state() {
        let mut tabs = new_tabs();
        let only = tabs.active().id;
        assert!(tabs.close(only));
        assert!(tabs.is_empty());
        assert_eq!(tabs.active().session, SessionId(1000));
        tabs.next();
        tabs.previous();
        tabs.set_view(ViewTab::Query);
        assert!(tabs.is_empty(), "navigation on nothing changes nothing");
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
