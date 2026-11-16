//! The Watch pane under the Content tab (etcd): a live table of key events.
//!
//! The same arrangement as the broker pane, and the same table: a watch task pushes into a
//! `Mutex<VecDeque<BrokerMessage>>`, one 100 ms `slint::Timer` on the UI thread drains it into a
//! ring and into the `BrokerMsgRow` model that `MessageLine` draws. Nothing wakes the event loop per
//! event. Stopping is the tab's [`RunningTask`]: the pane's Stop calls its `stop`, and a closed tab
//! stops its watch on the next render.
//!
//! A watch is opened from the Content tab's toolbar on the keys the grid is showing: the relation's
//! key prefix followed by the Custom filter, which `driver_etcd::key_prefix` also uses for the browse.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dbstream::BrokerMessage;
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel};

use crate::app::{AppWindow, BrokerMsgRow, LiveUi, Shell};
use crate::bridge::RunningTask;
use crate::state::TabId;
use crate::state::broker::{RING_CAP, Ring, Stored, count_text, row_preview, time_text};

const DRAIN_EVERY: Duration = Duration::from_millis(100);
const INSERT_LIMIT: usize = 256;

#[derive(Default)]
struct Mailbox {
    inbox: Mutex<VecDeque<BrokerMessage>>,
    errors: Mutex<Vec<String>>,
    /// Set by the task when the stream ends by itself (the server cancelled it, or the connection dropped).
    ended: Mutex<bool>,
}

fn locked<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

struct Watch {
    title: String,
    mailbox: Arc<Mailbox>,
    ring: Ring,
    paused: bool,
    notice: Option<(String, bool)>,
    /// `None` once stopped or ended: the pane stays up showing what arrived.
    task: Option<RunningTask>,
}

impl Watch {
    fn stop(&mut self) {
        if let Some(task) = self.task.take() {
            task.stop();
        }
    }
}

pub(crate) struct Controller {
    tabs: RefCell<HashMap<TabId, Watch>>,
    messages: Rc<VecModel<BrokerMsgRow>>,
    /// Which tab the table currently shows.
    shown: Cell<Option<TabId>>,
    timer: Timer,
}

impl Default for Controller {
    fn default() -> Self {
        Controller {
            tabs: RefCell::new(HashMap::new()),
            messages: Rc::new(VecModel::default()),
            shown: Cell::new(None),
            timer: Timer::default(),
        }
    }
}

/// `PUT` or `DELETE`, from the message's `type` header.
fn event_type(m: &BrokerMessage) -> String {
    m.headers
        .iter()
        .find(|(k, _)| k == "type")
        .map(|(_, v)| String::from_utf8_lossy(v).into_owned())
        .unwrap_or_default()
}

fn row_of(s: &Stored) -> BrokerMsgRow {
    let m = &s.message;
    BrokerMsgRow {
        seq: i32::try_from(s.seq).unwrap_or(i32::MAX),
        time: time_text(m.received_at).into(),
        topic: m.topic.as_str().into(),
        meta: m.offset.map(|r| r.to_string()).unwrap_or_default().into(),
        key: event_type(m).into(),
        preview: if event_type(m) == "DELETE" {
            String::new()
        } else {
            row_preview(&m.payload)
        }
        .into(),
    }
}

fn rebuild(c: &Controller, w: &Watch) {
    let mut rows: Vec<BrokerMsgRow> = w.ring.iter().map(row_of).collect();
    rows.reverse();
    c.messages.set_vec(rows);
}

fn status_text(w: &Watch) -> String {
    let mut text = count_text(w.ring.len(), RING_CAP);
    if w.paused {
        text.push_str(&format!(
            " · paused, {} waiting",
            locked(&w.mailbox.inbox).len()
        ));
    }
    if w.task.is_none() {
        text.push_str(" · stopped");
    }
    text
}

/// The parts of the pane that change as events arrive.
fn toolbar(g: &LiveUi<'_>, w: &Watch) {
    g.set_paused(w.paused);
    g.set_count_text(status_text(w).into());
    match &w.notice {
        Some((text, error)) => {
            g.set_notice(text.as_str().into());
            g.set_notice_is_error(*error);
        }
        None => g.set_notice(SharedString::new()),
    }
}

/// Pushes the active tab's watch into the window. Called from `Shell::render`.
pub(crate) fn push(shell: &Shell, ui: &AppWindow) {
    let c = &shell.live;
    let (id, open_ids): (TabId, Vec<TabId>) = {
        let state = shell.state.borrow();
        (
            state.tabs.active().id,
            state.tabs.iter().map(|t| t.id).collect(),
        )
    };
    // A closed tab leaves nothing running.
    c.tabs.borrow_mut().retain(|tab, w| {
        let keep = open_ids.contains(tab);
        if !keep {
            w.stop();
        }
        keep
    });
    let g = ui.global::<LiveUi>();
    let tabs = c.tabs.borrow();
    let Some(w) = tabs.get(&id) else {
        g.set_open(false);
        c.shown.set(None);
        return;
    };
    g.set_open(true);
    g.set_title(w.title.as_str().into());
    toolbar(&g, w);
    if c.shown.get() != Some(id) {
        rebuild(c, w);
        c.shown.set(Some(id));
    }
}

fn drain(shell: &Rc<Shell>) {
    let active = shell.state.borrow().tabs.active().id;
    let c = &shell.live;
    {
        let mut tabs = c.tabs.borrow_mut();
        for (id, w) in tabs.iter_mut() {
            let mut changed = false;
            if std::mem::take(&mut *locked(&w.mailbox.ended)) {
                w.task = None;
                changed = true;
            }
            if let Some(error) = locked(&w.mailbox.errors).drain(..).next_back() {
                w.notice = Some((error, true));
                changed = true;
            }
            if !w.paused {
                let batch: Vec<BrokerMessage> = locked(&w.mailbox.inbox).drain(..).collect();
                let arrived = batch.len();
                if arrived > 0 {
                    let before = w.ring.len();
                    w.ring.push_all(batch);
                    if *id == active && c.shown.get() == Some(*id) {
                        if arrived > INSERT_LIMIT {
                            rebuild(c, w);
                        } else {
                            let kept = arrived.min(w.ring.len());
                            let evicted = (before + kept).saturating_sub(w.ring.len());
                            for _ in 0..evicted {
                                if c.messages.row_count() > 0 {
                                    c.messages.remove(c.messages.row_count() - 1);
                                }
                            }
                            let newest: Vec<&Stored> =
                                w.ring.iter().skip(w.ring.len() - kept).collect();
                            for s in newest {
                                c.messages.insert(0, row_of(s));
                            }
                        }
                    }
                    changed = true;
                }
            }
            if changed
                && *id == active
                && let Some(ui) = shell.ui.upgrade()
            {
                toolbar(&ui.global::<LiveUi>(), w);
            }
        }
    }
}

/// The Watch button: opens a watch on the active tab's keys, replacing one already running there.
pub(crate) fn start(shell: &Rc<Shell>, schema_relation: Option<(String, String)>, filter: String) {
    let (id, conn) = {
        let state = shell.state.borrow();
        (state.tabs.active().id, state.active_session().conn.clone())
    };
    let (Some(conn), Some((_, relation))) = (conn, schema_relation) else {
        return;
    };
    let Some(etcd) = conn.etcd() else { return };
    let prefix = driver_etcd::key_prefix(&relation, &filter);
    // `(root)` has no prefix of its own, so a watch on it with no filter is a watch on everything.
    let title = if prefix.is_empty() {
        "Watching every key".to_owned()
    } else {
        format!("Watching {prefix}")
    };

    if let Some(old) = shell.live.tabs.borrow_mut().get_mut(&id) {
        old.stop();
    }
    let mailbox: Arc<Mailbox> = Arc::default();
    let (stop_tx, mut stop_rx) = tokio::sync::oneshot::channel::<()>();
    let task_mailbox = mailbox.clone();
    drop(conn);
    dbengine::runtime().spawn(async move {
        // `prefix` of nothing is every key: etcd's `\0` range, which `watch` builds itself.
        let opened = etcd.watch(prefix.as_bytes(), true, None).await;
        let mut subscription = match opened {
            Ok(s) => s,
            Err(e) => {
                locked(&task_mailbox.errors).push(e.to_string());
                *locked(&task_mailbox.ended) = true;
                return;
            }
        };
        loop {
            tokio::select! {
                _ = &mut stop_rx => break,
                item = subscription.messages.recv() => match item {
                    Some(Ok(message)) => {
                        let mut inbox = locked(&task_mailbox.inbox);
                        inbox.push_back(message);
                        while inbox.len() > RING_CAP {
                            inbox.pop_front();
                        }
                    }
                    Some(Err(e)) => locked(&task_mailbox.errors).push(e.to_string()),
                    None => {
                        *locked(&task_mailbox.ended) = true;
                        break;
                    }
                },
            }
        }
        // `subscription` drops here, which closes the watch's connection.
    });
    shell.live.tabs.borrow_mut().insert(
        id,
        Watch {
            title: title.clone(),
            mailbox,
            ring: Ring::new(RING_CAP),
            paused: false,
            notice: None,
            task: Some(RunningTask::new(title, move || {
                let _ = stop_tx.send(());
            })),
        },
    );
    shell.live.shown.set(None);
    shell.render();
}

fn with_active<R>(shell: &Rc<Shell>, f: impl FnOnce(&mut Watch) -> R) -> Option<R> {
    let id = shell.state.borrow().tabs.active().id;
    shell.live.tabs.borrow_mut().get_mut(&id).map(f)
}

pub(crate) fn wire(ui: &AppWindow, shell: &Rc<Shell>) {
    let g = ui.global::<LiveUi>();
    g.set_messages(ModelRc::from(shell.live.messages.clone()));
    g.on_stop({
        let shell = shell.clone();
        // Stopping ends the stream and closes the pane; the events seen are discarded with it.
        move || {
            let id = shell.state.borrow().tabs.active().id;
            if let Some(mut w) = shell.live.tabs.borrow_mut().remove(&id) {
                w.stop();
            }
            shell.live.shown.set(None);
            shell.render();
        }
    });
    g.on_clear({
        let shell = shell.clone();
        move || {
            with_active(&shell, |w| {
                w.ring.clear();
                locked(&w.mailbox.inbox).clear();
                w.notice = None;
            });
            shell.live.shown.set(None);
            shell.render();
        }
    });
    g.on_toggle_pause({
        let shell = shell.clone();
        move || {
            with_active(&shell, |w| w.paused = !w.paused);
            shell.render();
        }
    });
    let weak = Rc::downgrade(shell);
    shell
        .live
        .timer
        .start(TimerMode::Repeated, DRAIN_EVERY, move || {
            if let Some(shell) = weak.upgrade() {
                drain(&shell);
            }
        });
}
