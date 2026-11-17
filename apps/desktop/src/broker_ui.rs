//! The broker pane: a live message table over a [`dbstream::Broker`].
//!
//! A subscription runs as a task on the core's runtime and pushes into an
//! `Arc<Mutex<VecDeque<BrokerMessage>>>`; a single 100 ms `slint::Timer` on the UI thread drains
//! that into a 10,000-message ring and updates the table. Nothing wakes the event loop per
//! message, so a broker sending thousands a second costs ten UI updates a second.
//!
//! Stopping a subscription is the tab's [`RunningTask`]: the chip's × calls its `stop`.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dbstream::{BrokerMessage, Outgoing, StartAt, SubscribeSpec, TopicInfo};
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel};

use crate::app::{AppWindow, BrokerChip, BrokerMsgRow, BrokerTopicRow, BrokerUi, Shell};
use crate::bridge::{self, RunningTask};
use crate::connect_ui::with_shell;
use crate::state::TabId;
use crate::state::broker::{
    DetailMode, RING_CAP, Ring, Stored, count_text, detail_text, guard_write, meta_text,
    row_preview, time_text, topic_tree,
};

/// How often the UI thread looks at what the subscriptions collected.
const DRAIN_EVERY: Duration = Duration::from_millis(100);
/// A batch bigger than this rebuilds the table instead of inserting row by row.
const INSERT_LIMIT: usize = 256;
/// Topics are asked for again at most this often while messages are arriving.
const TOPICS_EVERY: Duration = Duration::from_secs(1);

/// What the subscription tasks hand to the UI thread. Everything here is written off the UI
/// thread, so everything is behind a lock.
#[derive(Default)]
struct Mailbox {
    inbox: Mutex<VecDeque<BrokerMessage>>,
    errors: Mutex<Vec<String>>,
    /// Patterns whose task has finished by itself (a failed subscribe, or the stream closing).
    ended: Mutex<Vec<String>>,
    topics: Mutex<Option<Vec<TopicInfo>>>,
}

fn locked<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

struct Sub {
    pattern: String,
    task: RunningTask,
}

struct BrokerTab {
    mailbox: Arc<Mailbox>,
    ring: Ring,
    subs: Vec<Sub>,
    paused: bool,
    selected: Option<Stored>,
    mode: DetailMode,
    topics: Vec<TopicInfo>,
    /// The broker can list its topics (Kafka). One that cannot (MQTT, core NATS) is shown the topics
    /// of the messages that arrived instead, because asking it again at most once a second can miss
    /// a burst that ends inside that second.
    lists_topics: bool,
    seen: BTreeSet<String>,
    notice: Option<(String, bool)>,
    filter: String,
    topics_asked: Instant,
}

impl BrokerTab {
    fn new() -> Self {
        BrokerTab {
            mailbox: Arc::default(),
            ring: Ring::new(RING_CAP),
            subs: Vec::new(),
            paused: false,
            selected: None,
            mode: DetailMode::Text,
            topics: Vec::new(),
            lists_topics: true,
            seen: BTreeSet::new(),
            notice: None,
            filter: String::new(),
            topics_asked: Instant::now(),
        }
    }

    /// What the topic tree is built from: what the broker listed, and the topics messages came on.
    fn known_topics(&self) -> Vec<TopicInfo> {
        let mut all = self.topics.clone();
        for name in &self.seen {
            if !all.iter().any(|t| &t.name == name) {
                all.push(TopicInfo {
                    name: name.clone(),
                    partitions: None,
                    detail: Some("seen".into()),
                });
            }
        }
        all
    }

    fn stop_all(&mut self) {
        for sub in self.subs.drain(..) {
            sub.task.stop();
        }
    }
}

/// Per-tab broker state plus the models the pane reads. Lives on the UI thread.
pub(crate) struct Controller {
    tabs: RefCell<HashMap<TabId, BrokerTab>>,
    messages: Rc<VecModel<BrokerMsgRow>>,
    topics: Rc<VecModel<BrokerTopicRow>>,
    chips: Rc<VecModel<BrokerChip>>,
    /// Which tab the message table currently shows.
    shown: Cell<Option<TabId>>,
    timer: Timer,
}

impl Default for Controller {
    fn default() -> Self {
        Controller {
            tabs: RefCell::new(HashMap::new()),
            messages: Rc::new(VecModel::default()),
            topics: Rc::new(VecModel::default()),
            chips: Rc::new(VecModel::default()),
            shown: Cell::new(None),
            timer: Timer::default(),
        }
    }
}

fn row_of(s: &Stored) -> BrokerMsgRow {
    let m = &s.message;
    BrokerMsgRow {
        seq: i32::try_from(s.seq).unwrap_or(i32::MAX),
        time: time_text(m.received_at).into(),
        topic: m.topic.as_str().into(),
        meta: meta_text(m).into(),
        key: m
            .key
            .as_deref()
            .map(|k| dbstream::payload_preview(k, 40))
            .unwrap_or_default()
            .into(),
        preview: row_preview(&m.payload).into(),
    }
}

fn notice(tab: &mut BrokerTab, text: impl Into<String>, error: bool) {
    tab.notice = Some((text.into(), error));
}

fn active_id(shell: &Shell) -> TabId {
    shell.state.borrow().tabs.active().id
}

// ---- opening ---------------------------------------------------------------------------------

/// A tab has just connected to a broker: give it its state and ask for the topics seen so far.
pub(crate) fn connected(shell: &Rc<Shell>, tab: TabId) {
    let lists_topics = shell
        .state
        .borrow()
        .session_of(tab)
        .and_then(|s| s.broker.clone())
        .is_none_or(|b| b.broker().capabilities().lists_topics);
    let mut bt = BrokerTab::new();
    bt.lists_topics = lists_topics;
    shell.broker.tabs.borrow_mut().insert(tab, bt);
    ask_topics(shell, tab);
    shell.render();
}

fn ask_topics(shell: &Rc<Shell>, tab: TabId) {
    let Some(conn) = shell
        .state
        .borrow()
        .session_of(tab)
        .and_then(|s| s.broker.clone())
    else {
        return;
    };
    let mailbox = {
        let mut tabs = shell.broker.tabs.borrow_mut();
        let Some(bt) = tabs.get_mut(&tab) else { return };
        bt.topics_asked = Instant::now();
        bt.mailbox.clone()
    };
    dbengine::runtime().spawn(async move {
        match conn.broker().topics().await {
            Ok(topics) => *locked(&mailbox.topics) = Some(topics),
            Err(e) => locked(&mailbox.errors).push(e.to_string()),
        }
    });
}

// ---- projection --------------------------------------------------------------------------------

/// Pushes the active tab's broker state into the window. Called from `Shell::render`.
pub(crate) fn push(shell: &Shell, ui: &AppWindow) {
    let c = &shell.broker;
    let (id, conn, broker_ids): (TabId, _, Vec<TabId>) = {
        let state = shell.state.borrow();
        let t = state.tabs.active();
        (
            t.id,
            state.active_session().broker.clone(),
            state
                .tabs_with_sessions()
                .filter(|(_, s)| s.broker.is_some())
                .map(|(t, _)| t.id)
                .collect(),
        )
    };
    // A closed tab, or one that was reconnected to a database, leaves nothing running.
    c.tabs.borrow_mut().retain(|tab, bt| {
        let keep = broker_ids.contains(tab);
        if !keep {
            bt.stop_all();
        }
        keep
    });
    let g = ui.global::<BrokerUi>();
    let Some(conn) = conn else {
        ui.set_show_broker(false);
        c.shown.set(None);
        return;
    };
    ui.set_show_broker(true);
    let caps = conn.broker().capabilities();
    g.set_has_qos(caps.has_qos);
    g.set_has_key(caps.has_partitions);
    g.set_has_headers(caps.has_headers);
    g.set_replays(caps.replays_from_offset);
    g.set_has_partitions(caps.has_partitions);
    g.set_footer_note(
        if caps.replays_from_offset && caps.has_partitions {
            "Reads partitions directly; no consumer group is joined and no offset is committed."
        } else if !caps.lists_topics && !caps.has_qos {
            "Core NATS has no subject directory and no replay; JetStream consumers are not offered."
        } else {
            ""
        }
        .into(),
    );
    g.set_pattern_hint(
        if caps.replays_from_offset {
            "Topic name"
        } else if !caps.has_qos {
            "Subject (> = everything, * = one token)"
        } else {
            "Topic pattern (# = everything, + = one level)"
        }
        .into(),
    );

    let mut tabs = c.tabs.borrow_mut();
    let Some(bt) = tabs.get_mut(&id) else { return };
    g.set_paused(bt.paused);
    g.set_count_text(paused_count(bt).into());
    g.set_topics_note(topics_note(bt).into());
    match &bt.notice {
        Some((text, error)) => {
            g.set_notice(text.as_str().into());
            g.set_notice_is_error(*error);
        }
        None => g.set_notice(SharedString::new()),
    }
    if g.get_topic_filter().as_str() != bt.filter {
        g.set_topic_filter(bt.filter.as_str().into());
    }
    c.chips.set_vec(
        bt.subs
            .iter()
            .map(|s| BrokerChip {
                pattern: s.pattern.as_str().into(),
            })
            .collect::<Vec<_>>(),
    );
    set_topic_rows(c, bt);
    g.set_detail_mode(match bt.mode {
        DetailMode::Text => 0,
        DetailMode::Json => 1,
        DetailMode::Hex => 2,
    });
    match &bt.selected {
        Some(s) => {
            g.set_has_detail(true);
            g.set_selected_seq(i32::try_from(s.seq).unwrap_or(i32::MAX));
            g.set_detail(detail_text(&s.message, bt.mode).into());
        }
        None => {
            g.set_has_detail(false);
            g.set_selected_seq(-1);
        }
    }
    if c.shown.get() != Some(id) {
        // The default pattern is MQTT's; the other brokers spell "everything" differently.
        if caps.replays_from_offset {
            g.set_pattern(SharedString::new());
        } else if !caps.has_qos {
            g.set_pattern(">".into());
        } else {
            g.set_pattern("#".into());
        }
        rebuild_messages(c, bt);
        c.shown.set(Some(id));
    }
}

fn paused_count(bt: &BrokerTab) -> String {
    let mut text = count_text(bt.ring.len(), RING_CAP);
    if bt.paused {
        let waiting = locked(&bt.mailbox.inbox).len();
        text.push_str(&format!(" · paused, {waiting} waiting"));
    }
    text
}

fn topics_note(bt: &BrokerTab) -> &'static str {
    if bt.lists_topics {
        "Topics on the broker"
    } else if bt.known_topics().is_empty() {
        // Said until the first message gives the tree something to show.
        "This broker cannot list topics — showing topics seen since subscribing"
    } else {
        ""
    }
}

fn set_topic_rows(c: &Controller, bt: &BrokerTab) {
    c.topics.set_vec(
        topic_tree(&bt.known_topics(), &bt.filter)
            .into_iter()
            .map(|n| BrokerTopicRow {
                label: n.label.into(),
                depth: n.depth as i32,
                is_topic: n.is_topic,
            })
            .collect::<Vec<_>>(),
    );
}

/// Newest first, so the live edge is the top of the list and needs no scrolling.
fn rebuild_messages(c: &Controller, bt: &BrokerTab) {
    let rows: Vec<BrokerMsgRow> = bt.ring.iter().map(row_of).collect();
    let mut rows = rows;
    rows.reverse();
    c.messages.set_vec(rows);
}

// ---- the drain ---------------------------------------------------------------------------------

fn drain(shell: &Rc<Shell>) {
    let active = active_id(shell);
    let mut ask = false;
    {
        let c = &shell.broker;
        let mut tabs = c.tabs.borrow_mut();
        for (id, bt) in tabs.iter_mut() {
            let mut changed = false;
            {
                let mut ended = locked(&bt.mailbox.ended);
                for pattern in ended.drain(..) {
                    bt.subs.retain(|s| s.pattern != pattern);
                    changed = true;
                }
            }
            let last_error = locked(&bt.mailbox.errors).drain(..).next_back();
            if let Some(error) = last_error {
                notice(bt, error, true);
                changed = true;
            }
            if let Some(topics) = locked(&bt.mailbox.topics).take() {
                bt.topics = topics;
                changed = true;
            }
            let mut arrived = 0;
            if !bt.paused {
                let batch: Vec<BrokerMessage> = locked(&bt.mailbox.inbox).drain(..).collect();
                arrived = batch.len();
                if !bt.lists_topics {
                    bt.seen.extend(batch.iter().map(|m| m.topic.clone()));
                }
                if arrived > 0 {
                    let before = bt.ring.len();
                    bt.ring.push_all(batch);
                    if *id == active && c.shown.get() == Some(*id) {
                        if arrived > INSERT_LIMIT {
                            rebuild_messages(c, bt);
                        } else {
                            let kept = arrived.min(bt.ring.len());
                            let evicted = (before + kept).saturating_sub(bt.ring.len());
                            for _ in 0..evicted {
                                if c.messages.row_count() > 0 {
                                    c.messages.remove(c.messages.row_count() - 1);
                                }
                            }
                            let newest: Vec<&Stored> =
                                bt.ring.iter().skip(bt.ring.len() - kept).collect();
                            for s in newest {
                                c.messages.insert(0, row_of(s));
                            }
                        }
                    }
                    changed = true;
                }
            }
            if *id == active {
                if arrived > 0 && bt.topics_asked.elapsed() >= TOPICS_EVERY {
                    ask = true;
                }
                if changed && let Some(ui) = shell.ui.upgrade() {
                    let g = ui.global::<BrokerUi>();
                    g.set_count_text(paused_count(bt).into());
                    match &bt.notice {
                        Some((text, error)) => {
                            g.set_notice(text.as_str().into());
                            g.set_notice_is_error(*error);
                        }
                        None => g.set_notice(SharedString::new()),
                    }
                    c.chips.set_vec(
                        bt.subs
                            .iter()
                            .map(|s| BrokerChip {
                                pattern: s.pattern.as_str().into(),
                            })
                            .collect::<Vec<_>>(),
                    );
                    set_topic_rows(c, bt);
                    g.set_topics_note(topics_note(bt).into());
                }
            }
        }
    }
    if ask {
        ask_topics(shell, active);
    }
}

// ---- actions -----------------------------------------------------------------------------------

fn with_tab<R>(shell: &Rc<Shell>, f: impl FnOnce(&mut BrokerTab) -> R) -> Option<R> {
    let id = active_id(shell);
    shell.broker.tabs.borrow_mut().get_mut(&id).map(f)
}

fn subscribe(shell: &Rc<Shell>, pattern: &str, qos: i32) {
    let pattern = pattern.trim().to_owned();
    let id = active_id(shell);
    let Some(conn) = shell.state.borrow().active_session().broker.clone() else {
        return;
    };
    let caps = conn.broker().capabilities();
    {
        let mut tabs = shell.broker.tabs.borrow_mut();
        let Some(bt) = tabs.get_mut(&id) else { return };
        if pattern.is_empty() {
            notice(
                bt,
                "Type a topic pattern to subscribe to, such as # or sensors/+/temp.",
                true,
            );
        } else if bt.subs.iter().any(|s| s.pattern == pattern) {
            notice(bt, format!("Already subscribed to {pattern}."), true);
        } else {
            bt.notice = None;
            let (stop_tx, mut stop_rx) = tokio::sync::oneshot::channel::<()>();
            let mailbox = bt.mailbox.clone();
            let task_mailbox = mailbox.clone();
            let (start, partition) = match shell.ui.upgrade() {
                Some(ui) if caps.replays_from_offset => {
                    let g = ui.global::<BrokerUi>();
                    let value = g.get_start_value();
                    let parsed = value.trim().parse::<i64>();
                    let start = match (g.get_start_mode(), parsed) {
                        (1, _) => Some(StartAt::Earliest),
                        (2, Ok(n)) if n >= 0 => Some(StartAt::Offset(n)),
                        (3, Ok(ms)) if ms >= 0 => Some(StartAt::Timestamp(ms)),
                        (2 | 3, _) => None,
                        _ => Some(StartAt::Latest),
                    };
                    let text = g.get_partition_text();
                    let partition = text.trim().parse::<i32>().ok().filter(|p| *p >= 0);
                    let bad_partition = !text.trim().is_empty() && partition.is_none();
                    (start.filter(|_| !bad_partition), partition)
                }
                _ => (Some(StartAt::Latest), None),
            };
            let Some(start) = start else {
                notice(
                    bt,
                    "Start-at needs a whole number (an offset, or epoch milliseconds), and the partition a whole number or nothing.",
                    true,
                );
                drop(tabs);
                shell.render();
                return;
            };
            let spec = SubscribeSpec {
                pattern: pattern.clone(),
                start,
                partition,
                qos: caps.has_qos.then(|| qos.clamp(0, 2) as u8),
            };
            let name = pattern.clone();
            dbengine::runtime().spawn(async move {
                let result = conn.broker().subscribe(spec).await;
                // Not held for the life of the subscription: closing the tab must be able to
                // drop the connection, and a task holding it would keep it open.
                drop(conn);
                let mut subscription = match result {
                    Ok(s) => s,
                    Err(e) => {
                        locked(&task_mailbox.errors).push(e.to_string());
                        locked(&task_mailbox.ended).push(name);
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
                                // Bounded here as well: a paused pane must not grow without limit.
                                while inbox.len() > RING_CAP {
                                    inbox.pop_front();
                                }
                            }
                            Some(Err(e)) => {
                                let mut errors = locked(&task_mailbox.errors);
                                let said = e.to_string();
                                if errors.last() != Some(&said) {
                                    errors.push(said);
                                }
                            }
                            None => {
                                locked(&task_mailbox.ended).push(name.clone());
                                break;
                            }
                        },
                    }
                }
                // `subscription` drops here, which unsubscribes.
            });
            bt.subs.push(Sub {
                pattern: pattern.clone(),
                task: RunningTask::new(format!("Subscribed to {pattern}"), move || {
                    let _ = stop_tx.send(());
                }),
            });
            drop(tabs);
            shell.render();
            return;
        }
    }
    shell.render();
}

fn unsubscribe_at(shell: &Rc<Shell>, index: usize) {
    with_tab(shell, |bt| {
        if index < bt.subs.len() {
            bt.subs.remove(index).task.stop();
        }
    });
    shell.render();
}

fn publish(shell: &Rc<Shell>, args: PublishArgs) {
    let id = active_id(shell);
    let (conn, read_only) = {
        let state = shell.state.borrow();
        let s = state.active_session();
        (s.broker.clone(), s.safety.read_only)
    };
    let Some(conn) = conn else { return };
    if let Err(sentence) = guard_write(read_only) {
        with_tab(shell, |bt| notice(bt, sentence, true));
        shell.render();
        return;
    }
    if args.topic.trim().is_empty() {
        with_tab(shell, |bt| {
            notice(bt, "Type the topic to publish to.", true)
        });
        shell.render();
        return;
    }
    let caps = conn.broker().capabilities();
    let message = Outgoing {
        topic: args.topic.trim().to_owned(),
        key: (caps.has_partitions && !args.key.is_empty()).then(|| args.key.into_bytes()),
        payload: args.payload.into_bytes(),
        headers: if caps.has_headers {
            parse_headers(&args.headers)
        } else {
            Vec::new()
        },
        qos: caps.has_qos.then(|| args.qos.clamp(0, 2) as u8),
        retain: args.retain && caps.has_qos,
        partition: None,
    };
    let topic = message.topic.clone();
    let Some(ui) = shell.ui.upgrade() else { return };
    bridge::spawn(
        &ui.as_weak(),
        async move {
            conn.broker()
                .publish(message)
                .await
                .map_err(|e| e.to_string())
        },
        move |_ui, result| {
            with_shell(|shell| {
                let mut tabs = shell.broker.tabs.borrow_mut();
                if let Some(bt) = tabs.get_mut(&id) {
                    match &result {
                        Ok(_) => notice(bt, format!("Published to {topic}."), false),
                        Err(e) => notice(bt, e.clone(), true),
                    }
                }
                drop(tabs);
                shell.render();
            })
        },
    );
}

struct PublishArgs {
    topic: String,
    payload: String,
    key: String,
    headers: String,
    qos: i32,
    retain: bool,
}

/// `name=value; name=value`.
fn parse_headers(text: &str) -> Vec<(String, Vec<u8>)> {
    text.split(';')
        .filter_map(|pair| {
            let (name, value) = pair.split_once('=')?;
            let name = name.trim();
            (!name.is_empty()).then(|| (name.to_owned(), value.trim().as_bytes().to_vec()))
        })
        .collect()
}

fn copy_detail(shell: &Rc<Shell>) {
    let Some(text) = with_tab(shell, |bt| {
        bt.selected
            .as_ref()
            .map(|s| detail_text(&s.message, bt.mode))
    })
    .flatten() else {
        return;
    };
    if let Err(e) = arboard::Clipboard::new().and_then(|mut c| c.set_text(text)) {
        eprintln!("dbclient: could not copy the message: {e}");
    }
}

pub(crate) fn wire(ui: &AppWindow, shell: &Rc<Shell>) {
    let g = ui.global::<BrokerUi>();
    g.set_messages(ModelRc::from(shell.broker.messages.clone()));
    g.set_topics(ModelRc::from(shell.broker.topics.clone()));
    g.set_chips(ModelRc::from(shell.broker.chips.clone()));

    g.on_subscribe({
        let shell = shell.clone();
        move |pattern, qos| subscribe(&shell, pattern.as_str(), qos)
    });
    g.on_unsubscribe({
        let shell = shell.clone();
        move |index| unsubscribe_at(&shell, usize::try_from(index).unwrap_or(usize::MAX))
    });
    g.on_unsubscribe_pattern({
        let shell = shell.clone();
        move |pattern| {
            let index = with_tab(&shell, |bt| {
                bt.subs.iter().position(|s| s.pattern == pattern.trim())
            })
            .flatten();
            match index {
                Some(i) => unsubscribe_at(&shell, i),
                None => {
                    with_tab(&shell, |bt| {
                        notice(bt, format!("Not subscribed to {}.", pattern.trim()), true)
                    });
                    shell.render();
                }
            }
        }
    });
    g.on_toggle_pause({
        let shell = shell.clone();
        move || {
            with_tab(&shell, |bt| bt.paused = !bt.paused);
            shell.render();
        }
    });
    g.on_clear({
        let shell = shell.clone();
        move || {
            with_tab(&shell, |bt| {
                bt.ring.clear();
                locked(&bt.mailbox.inbox).clear();
                bt.selected = None;
                bt.notice = None;
            });
            shell.broker.shown.set(None);
            shell.render();
        }
    });
    g.on_select({
        let shell = shell.clone();
        move |seq| {
            with_tab(&shell, |bt| {
                let found = u64::try_from(seq)
                    .ok()
                    .and_then(|s| bt.ring.index_of(s))
                    .and_then(|i| bt.ring.get(i))
                    .cloned();
                if found.is_some() {
                    bt.selected = found;
                }
            });
            shell.render();
        }
    });
    g.on_set_detail_mode({
        let shell = shell.clone();
        move |mode| {
            with_tab(&shell, |bt| bt.mode = DetailMode::from_index(mode));
            shell.render();
        }
    });
    g.on_copy_detail({
        let shell = shell.clone();
        move || copy_detail(&shell)
    });
    g.on_topic_clicked({
        let shell = shell.clone();
        move |index| {
            let pattern = with_tab(&shell, |bt| {
                topic_tree(&bt.known_topics(), &bt.filter)
                    .get(usize::try_from(index).unwrap_or(usize::MAX))
                    .map(|n| n.pattern())
            })
            .flatten();
            if let (Some(pattern), Some(ui)) = (pattern, shell.ui.upgrade()) {
                ui.global::<BrokerUi>().set_pattern(pattern.into());
            }
        }
    });
    g.on_topic_filter_edited({
        let shell = shell.clone();
        move |text| {
            with_tab(&shell, |bt| bt.filter = text.to_string());
            shell.render();
        }
    });
    g.on_refresh_topics({
        let shell = shell.clone();
        move || ask_topics(&shell, active_id(&shell))
    });
    g.on_publish({
        let shell = shell.clone();
        move |topic, payload, key, headers, qos, retain| {
            publish(
                &shell,
                PublishArgs {
                    topic: topic.to_string(),
                    payload: payload.to_string(),
                    key: key.to_string(),
                    headers: headers.to_string(),
                    qos,
                    retain,
                },
            )
        }
    });

    // The one timer. Holds the shell weakly: the shell owns the timer, and a strong reference
    // from the timer's callback would be a cycle.
    let weak = Rc::downgrade(shell);
    shell
        .broker
        .timer
        .start(TimerMode::Repeated, DRAIN_EVERY, move || {
            if let Some(shell) = weak.upgrade() {
                drain(&shell);
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headers_are_name_equals_value_separated_by_semicolons() {
        assert_eq!(
            parse_headers("a=1; b = two ;;=x;novalue"),
            vec![
                ("a".to_owned(), b"1".to_vec()),
                ("b".to_owned(), b"two".to_vec())
            ]
        );
    }
}
