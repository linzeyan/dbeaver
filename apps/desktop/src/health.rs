//! Connection health (Phase 18): ping, keep-alive, Reconnect.
//!
//! A ping is what `db_ping` does — `driver().server_info()` — bounded by [`PING_TIMEOUT`], and it
//! never queues behind a statement: when one holds the connection's lane the tick is skipped, because a
//! connection that is busy is alive. The result lands in `TabState::health`; the tab's status dot
//! and the status bar follow it, and a down tab offers Reconnect (never done on its own).
//!
//! Keep-alive is one `tokio::time::interval` per connected wire-protocol tab, at the saved
//! connection's own `keep_alive_seconds` or else the setting; `0` means no interval at all.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use dbengine::Connection;
use tokio::task::JoinHandle;

use crate::app::{AppWindow, Shell};
use crate::bridge;
use crate::connect_ui::with_shell;
use crate::state::TabId;
use crate::state::tabs::{Health, Link, Notice, PingResult};

/// How long a ping may take before the connection counts as down.
pub const PING_TIMEOUT: Duration = Duration::from_secs(10);

/// The kinds that are one idle socket a middlebox can drop. Everything else either manages its
/// own heartbeat (the brokers) or has no idle socket (HTTP gateways: Elasticsearch, etcd).
/// The same list as `DriverInfo.supportsKeepAlive` on the Swift side.
const WIRE_SCHEMES: [&str; 7] = [
    "postgres",
    "mysql",
    "singlestore",
    "sqlserver",
    "sqlite",
    "mongodb",
    "redis",
];

pub fn is_wire_scheme(scheme: &str) -> bool {
    WIRE_SCHEMES.contains(&scheme)
}

/// The keep-alive period for a connection, or `None` for no keep-alive at all.
///
/// `saved` is the saved connection's own value, which wins over the setting when it is there;
/// `0` (either one) is off, and so is a negative value nobody should have written.
pub fn keep_alive_period(setting: u32, saved: Option<i64>) -> Option<Duration> {
    let seconds = match saved {
        Some(own) => u64::try_from(own).unwrap_or(0),
        None => u64::from(setting),
    };
    (seconds > 0).then(|| Duration::from_secs(seconds))
}

/// Asks the server who it is, unless a statement holds the connection.
pub async fn ping(conn: &Connection) -> PingResult {
    let Some(_lane) = conn.try_lane() else {
        return PingResult::Skipped;
    };
    match tokio::time::timeout(PING_TIMEOUT, conn.driver().server_info()).await {
        Ok(Ok(_)) => PingResult::Answered,
        Ok(Err(e)) => PingResult::Failed(e.to_string()),
        Err(_) => PingResult::Failed(format!(
            "the database did not answer within {} s",
            PING_TIMEOUT.as_secs()
        )),
    }
}

// ---- keep-alive schedule ------------------------------------------------------------------------

/// One connection that should be kept alive: its tab, which connection (as an address, to notice
/// a swap) and how often.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Want {
    pub tab: TabId,
    pub conn: usize,
    pub period: Duration,
}

/// What to do to turn the timers that run into the ones that should: which tabs lose theirs
/// (closed, disconnected, swapped, period changed or now off) and which start one.
pub fn plan(
    running: &HashMap<TabId, (usize, Duration)>,
    wanted: &[Want],
) -> (Vec<TabId>, Vec<Want>) {
    let mut stop: Vec<TabId> = running
        .iter()
        .filter(|(tab, (conn, period))| {
            !wanted
                .iter()
                .any(|w| w.tab == **tab && w.conn == *conn && w.period == *period)
        })
        .map(|(tab, _)| *tab)
        .collect();
    stop.sort_by_key(|t| t.0);
    let start = wanted
        .iter()
        .filter(|w| running.get(&w.tab) != Some(&(w.conn, w.period)))
        .copied()
        .collect();
    (stop, start)
}

/// A running keep-alive timer: which connection it serves, how often, and its task.
struct Timer {
    conn: usize,
    period: Duration,
    handle: JoinHandle<()>,
}

#[derive(Default)]
pub struct Controller {
    timers: RefCell<HashMap<TabId, Timer>>,
    /// Tabs with a ping in the air: one at a time per tab.
    pinging: RefCell<HashSet<TabId>>,
    /// Tabs being reconnected.
    reconnecting: RefCell<HashSet<TabId>>,
}

impl Controller {
    pub fn is_reconnecting(&self, tab: TabId) -> bool {
        self.reconnecting.borrow().contains(&tab)
    }

    /// How many keep-alive timers run.
    pub fn timer_len(&self) -> usize {
        self.timers.borrow().len()
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        for (_, Timer { handle, .. }) in self.timers.borrow_mut().drain() {
            handle.abort();
        }
    }
}

fn address(conn: &Arc<Connection>) -> usize {
    Arc::as_ptr(conn) as usize
}

/// Makes the running timers match the tabs and the settings. Called at the top of every render:
/// the plan is a comparison of two small lists.
pub(crate) fn sync(shell: &Rc<Shell>) {
    let setting = shell.settings.borrow().keep_alive_seconds;
    let (wanted, conns) = {
        let state = shell.state.borrow();
        let mut wanted = Vec::new();
        let mut conns: HashMap<TabId, Arc<Connection>> = HashMap::new();
        for t in state.tabs.iter() {
            let Some(conn) = &t.conn else { continue };
            if !is_wire_scheme(conn.scheme()) {
                continue;
            }
            // The saved connection's own value, copied into the dial when the tab connected.
            let own = t.dial.as_ref().and_then(|d| d.settings.keep_alive_seconds);
            if let Some(period) = keep_alive_period(setting, own) {
                wanted.push(Want {
                    tab: t.id,
                    conn: address(conn),
                    period,
                });
                conns.insert(t.id, conn.clone());
            }
        }
        (wanted, conns)
    };

    let running: HashMap<TabId, (usize, Duration)> = shell
        .health
        .timers
        .borrow()
        .iter()
        .map(|(tab, t)| (*tab, (t.conn, t.period)))
        .collect();
    let (stop, start) = plan(&running, &wanted);
    for tab in stop {
        if let Some(t) = shell.health.timers.borrow_mut().remove(&tab) {
            t.handle.abort();
        }
    }
    for w in start {
        let Some(conn) = conns.get(&w.tab).cloned() else {
            continue;
        };
        let handle = start_timer(shell, w, conn);
        shell.health.timers.borrow_mut().insert(
            w.tab,
            Timer {
                conn: w.conn,
                period: w.period,
                handle,
            },
        );
    }
}

fn start_timer(shell: &Rc<Shell>, want: Want, conn: Arc<Connection>) -> JoinHandle<()> {
    let ui = shell.ui.clone();
    let tab = want.tab;
    dbengine::runtime().spawn(async move {
        // The first tick would be at once; the connection was only just used.
        let mut tick =
            tokio::time::interval_at(tokio::time::Instant::now() + want.period, want.period);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            let result = ping(&conn).await;
            let conn = conn.clone();
            if ui
                .upgrade_in_event_loop(move |_ui: AppWindow| {
                    with_shell(|shell| record(shell, tab, &conn, result))
                })
                .is_err()
            {
                return;
            }
        }
    })
}

// ---- results ------------------------------------------------------------------------------------

/// Applies a ping's result to `tab` if it is still about the connection the tab holds.
pub(crate) fn record(shell: &Rc<Shell>, tab: TabId, conn: &Arc<Connection>, result: PingResult) {
    shell.health.pinging.borrow_mut().remove(&tab);
    let changed = {
        let mut state = shell.state.borrow_mut();
        let Some(t) = state.tabs.get_mut(tab) else {
            return;
        };
        match &t.conn {
            Some(current) if Arc::ptr_eq(current, conn) => {}
            // Answered for a connection the tab has since replaced.
            _ => return,
        }
        let next = t.health.after(&result);
        let changed = next != t.health;
        t.health = next;
        changed
    };
    if changed {
        shell.render();
    }
}

fn start_ping(shell: &Rc<Shell>, tab: TabId, conn: Arc<Connection>) {
    if !shell.health.pinging.borrow_mut().insert(tab) {
        return;
    }
    bridge::spawn(
        &shell.ui,
        {
            let conn = conn.clone();
            async move { ping(&conn).await }
        },
        move |_ui: AppWindow, result| with_shell(|shell| record(shell, tab, &conn, result)),
    );
}

/// A statement failed on `tab`: ask the server once whether the connection is still there.
pub(crate) fn statement_failed(shell: &Rc<Shell>, tab: TabId) {
    let conn = {
        let state = shell.state.borrow();
        state
            .tabs
            .iter()
            .find(|t| t.id == tab)
            .and_then(|t| t.conn.clone())
    };
    if let Some(conn) = conn {
        start_ping(shell, tab, conn);
    }
}

/// The window was activated again: every connected tab is asked.
pub(crate) fn ping_all(shell: &Rc<Shell>) {
    let conns: Vec<(TabId, Arc<Connection>)> = shell
        .state
        .borrow()
        .tabs
        .iter()
        .filter_map(|t| Some((t.id, t.conn.clone()?)))
        .collect();
    for (tab, conn) in conns {
        start_ping(shell, tab, conn);
    }
}

// ---- projection ---------------------------------------------------------------------------------

/// The sentence the status bar shows in place of anything else while the active tab is down (or
/// being reconnected), and whether Reconnect is offered.
pub(crate) fn status_sentence(title: &str, health: &Health, reconnecting: bool) -> (String, bool) {
    if reconnecting {
        return (format!("{title}: reconnecting…"), false);
    }
    match health {
        Health::Down(message) => {
            let first = message.lines().next().unwrap_or("").trim();
            let why = if first.is_empty() {
                "no answer".to_owned()
            } else {
                first.to_owned()
            };
            (format!("{title}: connection lost — {why}"), true)
        }
        _ => (String::new(), false),
    }
}

/// The tab strip's dot: red for a tab that is down, else what the link says.
pub(crate) fn dot(link: Link, health: &Health) -> i32 {
    if health.is_down() {
        return 2;
    }
    match link {
        Link::Unasked => 0,
        Link::Connected => 1,
        Link::Failed => 2,
    }
}

/// Puts the status bar's down sentence and the Reconnect button into the window.
pub(crate) fn render(shell: &Shell, ui: &AppWindow) {
    let state = shell.state.borrow();
    let t = state.tabs.active();
    let (sentence, can) = if t.conn.is_some() {
        status_sentence(&t.title, &t.health, shell.health.is_reconnecting(t.id))
    } else {
        (String::new(), false)
    };
    ui.set_status_down(sentence.into());
    ui.set_can_reconnect(can);
}

// ---- Reconnect ----------------------------------------------------------------------------------

/// Why Reconnect is refused, or `Ok` when it may go ahead: staged edits would be lost, so they
/// are named.
pub fn reconnect_refusal(staged_edits: usize) -> Result<(), String> {
    match staged_edits {
        0 => Ok(()),
        n => Err(format!(
            "Save or discard the {n} staged change{} before reconnecting.",
            if n == 1 { "" } else { "s" }
        )),
    }
}

/// Reconnect on the active tab: opens the same request again and swaps the connection in.
/// Only offered, and only from here, for a tab that is down.
pub(crate) fn reconnect(shell: &Rc<Shell>) {
    let (tab, dial, staged, down, selected) = {
        let state = shell.state.borrow();
        let t = state.tabs.active();
        (
            t.id,
            t.dial.clone(),
            t.staged_edits,
            t.conn.is_some() && t.health.is_down(),
            t.selected.clone(),
        )
    };
    if !down || shell.health.is_reconnecting(tab) {
        return;
    }
    if let Err(message) = reconnect_refusal(staged) {
        crate::editing::say(shell, message, true);
        return;
    }
    let Some(dial) = dial else { return };
    let request = match crate::navigator::dial_request(&dial, &dial.settings.database) {
        Ok(request) => request,
        Err(message) => {
            crate::editing::say(shell, message, true);
            return;
        }
    };
    shell.health.reconnecting.borrow_mut().insert(tab);
    shell.render();
    bridge::spawn(
        &shell.ui,
        crate::navigator::open(request),
        move |_ui: AppWindow, result| with_shell(|shell| reconnected(shell, tab, selected, result)),
    );
}

fn reconnected(
    shell: &Rc<Shell>,
    tab: TabId,
    selected: Option<crate::state::navigator::SelectedObject>,
    result: Result<Arc<Connection>, String>,
) {
    shell.health.reconnecting.borrow_mut().remove(&tab);
    match result {
        Err(message) => shell.update(|s| {
            if let Some(t) = s.tabs.get_mut(tab) {
                t.health = Health::Down(format!("reconnecting failed: {message}"));
            }
        }),
        Ok(conn) => {
            let alive = shell.state.borrow().tabs.iter().any(|t| t.id == tab);
            if !alive {
                return;
            }
            shell.update(|s| {
                if let Some(t) = s.tabs.get_mut(tab) {
                    t.conn = Some(conn);
                    t.link = Link::Connected;
                    t.health = Health::Up;
                    t.notice = Notice::None;
                    t.staged_edits = 0;
                }
            });
            // The tree starts over on the new connection; the object the tab was looking at
            // stays selected.
            crate::navigator::connected(shell, tab);
            shell.update(|s| {
                if let Some(t) = s.tabs.get_mut(tab) {
                    t.selected = selected;
                    // `connected` starts a connection's health over; this one has just answered.
                    t.health = Health::Up;
                }
            });
        }
    }
}

pub fn wire(ui: &AppWindow, shell: &Rc<Shell>) {
    ui.on_reconnect({
        let shell = shell.clone();
        move || reconnect(&shell)
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn keep_alive_zero_is_no_interval_at_all() {
        assert_eq!(keep_alive_period(0, None), None, "the setting says off");
        assert_eq!(
            keep_alive_period(60, Some(0)),
            None,
            "the connection says off"
        );
        assert_eq!(
            keep_alive_period(60, Some(-5)),
            None,
            "nonsense is off, not 0 s"
        );
        assert_eq!(keep_alive_period(60, None), Some(secs(60)));
        assert_eq!(
            keep_alive_period(60, Some(15)),
            Some(secs(15)),
            "the connection wins"
        );
        assert_eq!(
            keep_alive_period(0, Some(30)),
            Some(secs(30)),
            "even over an off setting"
        );
    }

    #[test]
    fn a_plan_with_nothing_wanted_starts_nothing_and_stops_what_runs() {
        let mut running = HashMap::new();
        let (stop, start) = plan(&running, &[]);
        assert!(stop.is_empty() && start.is_empty());
        running.insert(TabId(3), (0xA, secs(60)));
        let (stop, start) = plan(&running, &[]);
        assert_eq!(stop, vec![TabId(3)]);
        assert!(start.is_empty());
    }

    #[test]
    fn a_plan_restarts_only_what_changed() {
        let mut running = HashMap::new();
        running.insert(TabId(1), (0xA, secs(60)));
        running.insert(TabId(2), (0xB, secs(60)));
        running.insert(TabId(3), (0xC, secs(60)));
        let wanted = [
            Want {
                tab: TabId(1),
                conn: 0xA,
                period: secs(60),
            },
            // A new connection on tab 2 (switched database).
            Want {
                tab: TabId(2),
                conn: 0xBB,
                period: secs(60),
            },
            // A new period on tab 3.
            Want {
                tab: TabId(3),
                conn: 0xC,
                period: secs(30),
            },
            // A new tab.
            Want {
                tab: TabId(4),
                conn: 0xD,
                period: secs(60),
            },
        ];
        let (stop, start) = plan(&running, &wanted);
        assert_eq!(stop, vec![TabId(2), TabId(3)]);
        let started: Vec<u64> = start.iter().map(|w| w.tab.0).collect();
        assert_eq!(started, vec![2, 3, 4]);
    }

    #[test]
    fn only_wire_schemes_are_kept_alive() {
        for scheme in [
            "postgres",
            "mysql",
            "singlestore",
            "sqlserver",
            "sqlite",
            "mongodb",
            "redis",
        ] {
            assert!(is_wire_scheme(scheme), "{scheme}");
        }
        for scheme in ["elasticsearch", "etcd", "mqtt", "kafka", "nats", ""] {
            assert!(!is_wire_scheme(scheme), "{scheme}");
        }
    }

    #[test]
    fn down_text_names_the_tab_and_the_driver_sentence() {
        let (text, can) = status_sentence("Prod", &Health::Down("broken pipe\nmore".into()), false);
        assert_eq!(text, "Prod: connection lost — broken pipe");
        assert!(can);
        let (text, can) = status_sentence("Prod", &Health::Down("x".into()), true);
        assert_eq!(text, "Prod: reconnecting…");
        assert!(!can, "no second Reconnect while one is running");
        assert_eq!(
            status_sentence("Prod", &Health::Up, false),
            (String::new(), false)
        );
        assert_eq!(
            status_sentence("Prod", &Health::Unknown, false),
            (String::new(), false)
        );
    }

    #[test]
    fn the_dot_goes_red_when_down_whatever_the_link_says() {
        assert_eq!(dot(Link::Connected, &Health::Up), 1);
        assert_eq!(dot(Link::Connected, &Health::Unknown), 1);
        assert_eq!(dot(Link::Connected, &Health::Down("x".into())), 2);
        assert_eq!(dot(Link::Unasked, &Health::Unknown), 0);
        assert_eq!(dot(Link::Failed, &Health::Unknown), 2);
    }

    #[test]
    fn reconnect_refuses_while_edits_are_staged_and_names_the_count() {
        assert_eq!(reconnect_refusal(0), Ok(()));
        let one = reconnect_refusal(1).unwrap_err();
        assert!(
            one.contains("1 staged change ") || one.contains("1 staged change b"),
            "{one}"
        );
        let three = reconnect_refusal(3).unwrap_err();
        assert!(three.contains("3 staged changes"), "{three}");
    }

    fn sqlite_conn(dir: &std::path::Path) -> Arc<Connection> {
        let path = dir.join("h.db");
        std::fs::write(&path, b"").unwrap();
        dbengine::runtime().block_on(async {
            Arc::new(
                Connection::open(dbengine::ConnectRequest {
                    url: format!("sqlite://{}", path.display()),
                    bastion: None,
                    timeout: None,
                })
                .await
                .expect("sqlite opens"),
            )
        })
    }

    #[test]
    fn a_ping_answers_on_a_free_connection_and_skips_a_busy_one() {
        let dir = tempfile::tempdir().unwrap();
        let conn = sqlite_conn(dir.path());
        let rt = dbengine::runtime();
        assert_eq!(rt.block_on(ping(&conn)), PingResult::Answered);
        let held = rt.block_on(conn.lane());
        assert_eq!(
            rt.block_on(ping(&conn)),
            PingResult::Skipped,
            "a statement holds the lane: the tick is skipped, not queued"
        );
        drop(held);
        assert_eq!(rt.block_on(ping(&conn)), PingResult::Answered);
    }
}
