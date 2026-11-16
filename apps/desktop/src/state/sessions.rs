//! What a tab talks to, apart from the tab: the connection, its health, its sidebar tree.
//!
//! A Form tab owns an unconnected session of its own; connecting turns the tab into a Query tab
//! and, when the same saved connection is already open on the same database, joins that
//! session instead of dialling a second one (D1). Object and Query tabs of one session share the
//! connection, so a Manual Commit transaction is the session's, not a tab's. A session goes when
//! its last tab does.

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
    /// The number the next Query tab on this session is named with.
    next_query: u64,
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
            next_query: 1,
        }
    }

    /// `Query N` for a new Query tab on this session; each name is used once.
    pub fn query_name(&mut self) -> String {
        let name = format!("Query {}", self.next_query);
        self.next_query += 1;
        name
    }

    /// A Query tab restored as `name` was numbered by an earlier run: new ones continue after it.
    pub fn saw_query_name(&mut self, name: &str) {
        if let Some(n) = name
            .strip_prefix("Query ")
            .and_then(|n| n.parse::<u64>().ok())
        {
            self.next_query = self.next_query.max(n + 1);
        }
    }

    /// The database this session is open on (what D1 keys on besides the saved id).
    pub fn database(&self) -> Option<&str> {
        self.dial.as_ref().map(|d| d.settings.database.as_str())
    }

    /// Whether this session holds a connection (to a database or a broker). `link` is set in
    /// the same step that stores the connection, so it can be read where the connection cannot.
    pub fn is_open(&self) -> bool {
        self.link == Link::Connected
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
        "This connection has {what}, which switching database would lose. Save or discard them first."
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

    /// The connected session opened from saved connection `saved` on `database`, if any (D1).
    /// A connection that was not saved has no identity to share on, and a broker's pane is a
    /// tab's own state, so brokers are not shared.
    pub fn find_open(&self, saved: Option<uuid::Uuid>, database: &str) -> Option<SessionId> {
        let saved = saved?;
        self.map
            .values()
            .find(|s| s.saved == Some(saved) && s.conn.is_some() && s.database() == Some(database))
            .map(|s| s.id)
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
            m.contains("unsaved edits") && m.contains("switching database"),
            "{m}"
        );
        assert!(
            redial_refusal(0, true)
                .unwrap_err()
                .contains("open transaction")
        );
    }
}
