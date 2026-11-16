//! What a tab talks to, apart from the tab: the connection, its health, its sidebar tree.
//!
//! In L2a every tab owns exactly one session (created with the tab, dropped with it), which is
//! today's behaviour; sharing one between tabs is a later step. The split exists so the async
//! plumbing can be keyed by what it really belongs to.

use std::collections::HashMap;
use std::sync::Arc;

use super::navigator::NavigatorState;
use crate::store::connections::SavedConnection;

/// Stable identity of a session. Never reused within a run, like `TabId`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SessionId(pub u64);

/// What a connection knows about its link, for the status dot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Link {
    /// Nothing has been asked of a server yet.
    #[default]
    Unasked,
    Connected,
    /// The last Connect or Test failed.
    Failed,
}

/// Whether the connection a session holds still answers. Written by `health.rs`.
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

/// What the connection page says under the form for this session.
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

/// The two flags that change what a connection lets you do. Copied from the saved connection
/// when it connects, so editing the connection afterwards does not loosen an open one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Safety {
    pub read_only: bool,
    pub production: bool,
}

/// What it takes to open this connection again on another database: the settings it was opened
/// with and the two secrets typed or fetched for it. Held for the life of the session and never
/// printed ([`Session`]'s `Debug` leaves it out).
#[derive(Clone)]
pub struct Dial {
    pub settings: SavedConnection,
    pub password: String,
    pub ssh_secret: String,
}

pub struct Session {
    pub id: SessionId,
    /// The saved connection this session was opened from, if it was saved.
    pub saved: Option<uuid::Uuid>,
    /// The connection's name.
    pub title: String,
    /// Index into the connection colours (0 = none).
    pub color: usize,
    pub safety: Safety,
    pub link: Link,
    /// A Test or Connect is in flight.
    pub busy: bool,
    pub notice: Notice,
    /// The open connection; `None` while the form is showing.
    pub conn: Option<Arc<dbengine::Connection>>,
    /// The open broker, when this is connected to one instead of a database. Exactly one of
    /// `conn` and `broker` is set while connected.
    pub broker: Option<Arc<dbengine::BrokerConnection>>,
    /// How to open the connection again; `Some` exactly while `conn` is.
    pub dial: Option<Dial>,
    /// Whether the connection answers (Phase 18).
    pub health: Health,
    /// The sidebar tree belongs to the connection.
    pub nav: NavigatorState,
}

impl Session {
    pub fn new(id: SessionId) -> Self {
        Session {
            id,
            saved: None,
            title: "New Connection".to_string(),
            color: 0,
            safety: Safety::default(),
            link: Link::Unasked,
            busy: false,
            notice: Notice::None,
            conn: None,
            broker: None,
            dial: None,
            health: Health::Unknown,
            nav: NavigatorState::default(),
        }
    }

    /// Whether a transaction is open on the connection.
    pub fn tx_open(&self) -> bool {
        self.conn
            .as_ref()
            .is_some_and(|c| c.session().state(c.driver().as_ref()).open)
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

impl std::fmt::Debug for Session {
    // `Connection` has no `Debug` (it holds a live driver), so say whether there is one.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("id", &self.id)
            .field("title", &self.title)
            .field("connected", &(self.conn.is_some() || self.broker.is_some()))
            .field("saved", &self.saved)
            .field("safety", &self.safety)
            .field("link", &self.link)
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
pub struct Sessions {
    map: HashMap<SessionId, Session>,
    next_id: u64,
}

impl Default for Sessions {
    fn default() -> Self {
        Sessions {
            map: HashMap::new(),
            next_id: 1,
        }
    }
}

impl Sessions {
    /// A fresh, unconnected session.
    pub fn add(&mut self) -> SessionId {
        let id = SessionId(self.next_id);
        self.next_id += 1;
        self.map.insert(id, Session::new(id));
        id
    }

    pub fn remove(&mut self, id: SessionId) {
        self.map.remove(&id);
    }

    /// Drops every session; ids are still never reused.
    pub fn clear(&mut self) {
        self.map.clear();
    }

    pub fn get(&self, id: SessionId) -> Option<&Session> {
        self.map.get(&id)
    }

    pub fn get_mut(&mut self, id: SessionId) -> Option<&mut Session> {
        self.map.get_mut(&id)
    }

    pub fn iter(&self) -> impl Iterator<Item = &Session> {
        self.map.values()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn session_ids_are_not_reused_after_remove() {
        let mut sessions = Sessions::default();
        let a = sessions.add();
        sessions.remove(a);
        let b = sessions.add();
        assert_ne!(a, b);
        assert!(sessions.get(a).is_none(), "a stale id finds nothing");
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
    }
}
