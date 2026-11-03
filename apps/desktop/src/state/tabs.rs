//! The connection tab strip as plain data. No Slint types: the UI is a view of this.

use super::navigator::{NavigatorState, SelectedObject};
use super::query::QueryState;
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

/// What a connection tab knows about its link, for the status dot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Link {
    /// Nothing has been asked of a server yet.
    #[default]
    Unasked,
    Connected,
    /// The last Connect or Test failed.
    Failed,
}

/// Whether the connection a tab holds still answers. Written by `health.rs`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Health {
    /// Nothing has asked yet (just connected, or not connected).
    #[default]
    Unknown,
    Up,
    /// The last ping or statement failed; the text is the driver's own sentence.
    Down(String),
}

/// What one ping found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PingResult {
    Answered,
    Failed(String),
    /// A statement holds the lane. A busy connection is alive, so this says nothing new.
    Skipped,
}

impl Health {
    /// The state after `result`: a skipped tick changes nothing.
    pub fn after(&self, result: &PingResult) -> Health {
        match result {
            PingResult::Answered => Health::Up,
            PingResult::Failed(message) => Health::Down(message.clone()),
            PingResult::Skipped => self.clone(),
        }
    }

    pub fn is_down(&self) -> bool {
        matches!(self, Health::Down(_))
    }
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

/// What the connection page says under the form for this tab.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Notice {
    #[default]
    None,
    Progress(String),
    /// Neutral news that is not progress: a restored tab saying what it is.
    Note(String),
    Success(String),
    Error(String),
}

/// The two flags that change what a tab lets you do. Copied from the saved connection
/// when the tab connects, so editing the connection afterwards does not loosen an open tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Safety {
    pub read_only: bool,
    pub production: bool,
}

/// What it takes to open this tab's connection again on another database: the settings it
/// was opened with and the two secrets typed or fetched for it. Held for the life of the tab
/// and never printed ([`TabState`]'s `Debug` leaves it out).
#[derive(Clone)]
pub struct Dial {
    pub settings: SavedConnection,
    pub password: String,
    pub ssh_secret: String,
}

pub struct TabState {
    pub id: TabId,
    pub title: String,
    pub view: ViewTab,
    /// The open connection; `None` while the tab shows the connection page.
    pub conn: Option<std::sync::Arc<dbengine::Connection>>,
    /// The saved connection this tab was opened from, if it was saved.
    pub saved: Option<uuid::Uuid>,
    pub safety: Safety,
    /// Index into the connection colours (0 = none).
    pub color: usize,
    pub link: Link,
    /// A Test or Connect is in flight for this tab.
    pub busy: bool,
    pub notice: Notice,
    /// How to open the connection again; `Some` exactly while `conn` is.
    pub dial: Option<Dial>,
    /// The sidebar tree of this connection.
    pub nav: NavigatorState,
    /// The one object selected in the tree. Phase 08 shows a relation's rows.
    pub selected: Option<SelectedObject>,
    /// The Query view's buffers. In memory only until Phase 18.
    pub query: QueryState,
    /// The open broker, when this tab is connected to one instead of a database. Exactly one
    /// of `conn` and `broker` is set while connected; a broker tab shows the broker pane.
    pub broker: Option<std::sync::Arc<dbengine::BrokerConnection>>,
    /// How many staged row changes the Content tab holds. Written by `editing::push_edit`;
    /// read by [`TabState::can_redial`] and by the quit/close questions.
    pub staged_edits: usize,
    /// Whether the connection answers (Phase 18).
    pub health: Health,
    /// Set on a tab rebuilt from the session file, until it has been shown and connected.
    pub restore: Option<Restore>,
}

impl TabState {
    /// Whether this tab may drop its session for a new one on another database.
    ///
    /// Refuses while the tab has unsaved edits or an open transaction, because swapping the
    /// connection would lose both.
    pub fn can_redial(&self) -> Result<(), String> {
        let tx_open = self
            .conn
            .as_ref()
            .is_some_and(|c| c.session().state(c.driver().as_ref()).open);
        redial_refusal(self.staged_edits, tx_open)
    }
}

/// The sentence for a refused redial, or `Ok` when nothing would be lost.
pub fn redial_refusal(staged_edits: usize, tx_open: bool) -> Result<(), String> {
    let what = match (staged_edits > 0, tx_open) {
        (false, false) => return Ok(()),
        (true, false) => "unsaved edits",
        (false, true) => "an open transaction",
        (true, true) => "unsaved edits and an open transaction",
    };
    Err(format!(
        "This tab has {what}, which switching connection would lose. Save or discard them, or use \"Open in New Tab\"."
    ))
}

impl std::fmt::Debug for TabState {
    // `Connection` has no `Debug` (it holds a live driver), so say whether there is one.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TabState")
            .field("id", &self.id)
            .field("title", &self.title)
            .field("view", &self.view)
            .field("connected", &(self.conn.is_some() || self.broker.is_some()))
            .field("saved", &self.saved)
            .field("safety", &self.safety)
            .field("link", &self.link)
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
pub struct Tabs {
    tabs: Vec<TabState>,
    /// Always a valid index: there is never zero tabs.
    active: usize,
    next_id: u64,
}

impl Default for Tabs {
    fn default() -> Self {
        Self::new()
    }
}

impl Tabs {
    /// One "New Connection" tab, active.
    pub fn new() -> Self {
        let mut tabs = Tabs {
            tabs: Vec::new(),
            active: 0,
            next_id: 1,
        };
        tabs.add();
        tabs
    }

    /// Appends a "New Connection" tab and activates it.
    pub fn add(&mut self) -> TabId {
        let id = TabId(self.next_id);
        self.next_id += 1;
        self.tabs.push(TabState {
            id,
            title: "New Connection".to_string(),
            view: ViewTab::default(),
            conn: None,
            saved: None,
            safety: Safety::default(),
            color: 0,
            link: Link::Unasked,
            busy: false,
            notice: Notice::None,
            dial: None,
            nav: NavigatorState::default(),
            selected: None,
            query: QueryState::new(),
            broker: None,
            staged_edits: 0,
            health: Health::Unknown,
            restore: None,
        });
        self.active = self.tabs.len() - 1;
        id
    }

    /// Session restore: replaces the tabs by `count` fresh ones (at least one) and makes
    /// `active` the active one (clamped). Returns their ids in order.
    pub fn reset_to(&mut self, count: usize, active: usize) -> Vec<TabId> {
        self.tabs.clear();
        let ids: Vec<TabId> = (0..count.max(1)).map(|_| self.add()).collect();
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

    fn index_of(&self, id: TabId) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(tabs: &Tabs) -> Vec<u64> {
        tabs.iter().map(|t| t.id.0).collect()
    }

    #[test]
    fn selecting_a_routine_leaves_content_for_structure_but_not_query() {
        let routine = || SelectedObject::Routine {
            schema: "s".into(),
            id: "f".into(),
        };
        let mut tabs = Tabs::new();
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
    fn health_follows_the_pings_and_a_skipped_tick_changes_nothing() {
        let h = Health::Unknown;
        let h = h.after(&PingResult::Skipped);
        assert_eq!(h, Health::Unknown, "a busy connection says nothing yet");
        let h = h.after(&PingResult::Answered);
        assert_eq!(h, Health::Up);
        let h = h.after(&PingResult::Failed("connection reset".into()));
        assert_eq!(h, Health::Down("connection reset".into()));
        assert!(h.is_down());
        let h = h.after(&PingResult::Skipped);
        assert!(h.is_down(), "a skipped tick does not heal a down tab");
        assert_eq!(h.after(&PingResult::Answered), Health::Up);
    }

    #[test]
    fn reset_to_builds_the_restored_strip() {
        let mut tabs = Tabs::new();
        let ids = tabs.reset_to(3, 1);
        assert_eq!(ids.len(), 3);
        assert_eq!(tabs.len(), 3);
        assert_eq!(tabs.active().id, ids[1]);
        let ids = tabs.reset_to(2, 9);
        assert_eq!(tabs.active().id, ids[1], "an index past the end is clamped");
        assert_eq!(tabs.reset_to(0, 0).len(), 1, "never zero tabs");
    }

    #[test]
    fn starts_with_one_new_connection_tab() {
        let tabs = Tabs::new();
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs.active().title, "New Connection");
        assert_eq!(tabs.active().view, ViewTab::Structure);
    }

    #[test]
    fn last_tab_refuses_to_close() {
        let mut tabs = Tabs::new();
        let only = tabs.active().id;
        assert!(!tabs.close(only));
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs.active().id, only);
    }

    #[test]
    fn closing_an_unknown_id_is_refused() {
        let mut tabs = Tabs::new();
        tabs.add();
        assert!(!tabs.close(TabId(999)));
        assert_eq!(tabs.len(), 2);
    }

    #[test]
    fn add_appends_and_activates() {
        let mut tabs = Tabs::new();
        let first = tabs.active().id;
        let second = tabs.add();
        assert_ne!(first, second);
        assert_eq!(tabs.active().id, second);
        assert_eq!(ids(&tabs), vec![first.0, second.0]);
    }

    #[test]
    fn ids_are_not_reused_after_close() {
        let mut tabs = Tabs::new();
        let b = tabs.add();
        assert!(tabs.close(b));
        let c = tabs.add();
        assert_ne!(b, c);
    }

    #[test]
    fn next_and_previous_wrap() {
        let mut tabs = Tabs::new();
        let a = tabs.active().id;
        let b = tabs.add();
        let c = tabs.add();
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
        let mut tabs = Tabs::new();
        let a = tabs.active().id;
        tabs.next();
        assert_eq!(tabs.active().id, a);
        tabs.previous();
        assert_eq!(tabs.active().id, a);
    }

    #[test]
    fn closing_active_tab_activates_right_neighbour() {
        let mut tabs = Tabs::new();
        let a = tabs.active().id;
        let b = tabs.add();
        let c = tabs.add();
        tabs.activate(b);
        assert!(tabs.close(b));
        assert_eq!(tabs.active().id, c);
        assert_eq!(ids(&tabs), vec![a.0, c.0]);
    }

    #[test]
    fn closing_active_first_tab_activates_right_neighbour() {
        let mut tabs = Tabs::new();
        let a = tabs.active().id;
        let b = tabs.add();
        tabs.activate(a);
        assert!(tabs.close(a));
        assert_eq!(tabs.active().id, b);
    }

    #[test]
    fn closing_active_last_tab_activates_left_neighbour() {
        let mut tabs = Tabs::new();
        let _a = tabs.active().id;
        let b = tabs.add();
        let c = tabs.add();
        assert_eq!(tabs.active().id, c);
        assert!(tabs.close(c));
        assert_eq!(tabs.active().id, b);
    }

    #[test]
    fn closing_an_inactive_tab_keeps_the_active_one() {
        let mut tabs = Tabs::new();
        let a = tabs.active().id;
        let b = tabs.add();
        let c = tabs.add();
        // Active is c; close one to its left, then (after re-activating) one to its right.
        assert!(tabs.close(a));
        assert_eq!(tabs.active().id, c);
        tabs.activate(b);
        assert!(tabs.close(c));
        assert_eq!(tabs.active().id, b);
    }

    #[test]
    fn activate_unknown_id_changes_nothing() {
        let mut tabs = Tabs::new();
        let a = tabs.active().id;
        tabs.add();
        tabs.activate(TabId(999));
        assert_ne!(tabs.active().id, a);
    }

    #[test]
    fn view_is_per_tab() {
        let mut tabs = Tabs::new();
        let a = tabs.active().id;
        tabs.set_view(ViewTab::Query);
        tabs.add();
        assert_eq!(tabs.active().view, ViewTab::Structure);
        tabs.activate(a);
        assert_eq!(tabs.active().view, ViewTab::Query);
    }

    #[test]
    fn redial_is_refused_for_staged_edits_or_an_open_transaction() {
        assert!(redial_refusal(0, false).is_ok());
        let m = redial_refusal(2, false).unwrap_err();
        assert!(
            m.contains("unsaved edits") && m.contains("Open in New Tab"),
            "{m}"
        );
        assert!(
            redial_refusal(0, true)
                .unwrap_err()
                .contains("open transaction")
        );
        let mut tabs = Tabs::new();
        assert!(tabs.active().can_redial().is_ok());
        tabs.active_mut().staged_edits = 1;
        assert!(tabs.active().can_redial().is_err());
    }
}
