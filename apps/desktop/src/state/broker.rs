//! The broker pane as plain data: the message ring, the topic tree, the detail text.
//! No Slint types; `broker.rs` is the view of this.

use dbstream::{BrokerMessage, TopicInfo, payload_preview};
use std::collections::VecDeque;
use std::time::SystemTime;

/// Messages kept per tab. The oldest go first.
pub const RING_CAP: usize = 10_000;
/// Characters of payload in a table row.
pub const PREVIEW_CHARS: usize = 200;

/// A message and the number it arrived as. The number never repeats within a tab, so a selection
/// can name a message by it and still find it after older ones were evicted.
#[derive(Debug, Clone)]
pub struct Stored {
    pub seq: u64,
    pub message: BrokerMessage,
}

/// The newest `cap` messages.
#[derive(Debug)]
pub struct Ring {
    cap: usize,
    items: VecDeque<Stored>,
    next_seq: u64,
}

impl Ring {
    pub fn new(cap: usize) -> Self {
        Ring {
            cap,
            items: VecDeque::new(),
            next_seq: 0,
        }
    }

    /// Appends `messages` and returns how many of the oldest were evicted to stay within `cap`
    /// (counting messages that were never kept because the batch alone exceeded it).
    pub fn push_all(&mut self, messages: impl IntoIterator<Item = BrokerMessage>) -> usize {
        let mut evicted = 0;
        for message in messages {
            self.items.push_back(Stored {
                seq: self.next_seq,
                message,
            });
            self.next_seq += 1;
            if self.items.len() > self.cap {
                self.items.pop_front();
                evicted += 1;
            }
        }
        evicted
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn clear(&mut self) {
        self.items.clear();
    }

    pub fn iter(&self) -> impl Iterator<Item = &Stored> {
        self.items.iter()
    }

    pub fn get(&self, index: usize) -> Option<&Stored> {
        self.items.get(index)
    }

    /// Where the message numbered `seq` is now, if it is still kept.
    pub fn index_of(&self, seq: u64) -> Option<usize> {
        let first = self.items.front()?.seq;
        let index = usize::try_from(seq.checked_sub(first)?).ok()?;
        (index < self.items.len()).then_some(index)
    }
}

/// `1,234 messages (buffer 10,000)`.
pub fn count_text(kept: usize, cap: usize) -> String {
    let n = |n: usize| crate::content::group_digits(n);
    let noun = if kept == 1 { "message" } else { "messages" };
    format!("{} {noun} (buffer {})", n(kept), n(cap))
}

/// The "no write allowed" sentence, or `Ok` when this connection may publish.
pub fn guard_write(read_only: bool) -> Result<(), String> {
    if read_only {
        Err("This connection is read-only, so publishing is refused. Turn off Read-only in the connection's settings to publish.".into())
    } else {
        Ok(())
    }
}

/// `HH:MM:SS.mmm` in UTC.
pub fn time_text(at: SystemTime) -> String {
    let since = at
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    let secs = since.as_secs() % 86_400;
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        secs / 3600,
        secs / 60 % 60,
        secs % 60,
        since.subsec_millis()
    )
}

/// The QoS/retained or partition/offset column.
pub fn meta_text(m: &BrokerMessage) -> String {
    let mut parts = Vec::new();
    if let Some(q) = m.qos {
        parts.push(format!("QoS {q}"));
    }
    if m.retained {
        parts.push("retained".to_owned());
    }
    match (m.partition, m.offset) {
        (Some(p), Some(o)) => parts.push(format!("{p}/{o}")),
        (Some(p), None) => parts.push(format!("p{p}")),
        (None, Some(o)) => parts.push(format!("@{o}")),
        (None, None) => {}
    }
    parts.join(" · ")
}

/// A payload preview on one line: newlines shown as ⏎ so a row stays one row.
pub fn row_preview(payload: &[u8]) -> String {
    payload_preview(payload, PREVIEW_CHARS).replace(['\n', '\r'], "⏎")
}

/// How the detail pane shows a payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetailMode {
    Text,
    Json,
    Hex,
}

impl DetailMode {
    pub fn from_index(i: i32) -> Self {
        match i {
            1 => DetailMode::Json,
            2 => DetailMode::Hex,
            _ => DetailMode::Text,
        }
    }
}

/// `offset  hex bytes  |ascii|`, sixteen to a line.
pub fn hex_dump(bytes: &[u8]) -> String {
    let mut out = String::new();
    for (line, chunk) in bytes.chunks(16).enumerate() {
        let hex: Vec<String> = chunk.iter().map(|b| format!("{b:02x}")).collect();
        let ascii: String = chunk
            .iter()
            .map(|&b| {
                if (0x20..0x7f).contains(&b) {
                    b as char
                } else {
                    '.'
                }
            })
            .collect();
        out.push_str(&format!(
            "{:08x}  {:<47}  |{ascii}|\n",
            line * 16,
            hex.join(" ")
        ));
    }
    out
}

/// The payload as the detail pane shows it. JSON that does not parse falls back to the text, with
/// a first line saying so, rather than showing nothing.
pub fn payload_text(payload: &[u8], mode: DetailMode) -> String {
    match mode {
        DetailMode::Hex => hex_dump(payload),
        DetailMode::Text => match std::str::from_utf8(payload) {
            Ok(text) => text.to_owned(),
            Err(_) => format!("(not UTF-8, shown as hex)\n{}", hex_dump(payload)),
        },
        DetailMode::Json => match serde_json::from_slice::<serde_json::Value>(payload)
            .and_then(|v| serde_json::to_string_pretty(&v))
        {
            Ok(pretty) => pretty,
            Err(_) => format!(
                "(not JSON, shown as text)\n{}",
                payload_text(payload, DetailMode::Text)
            ),
        },
    }
}

/// The whole detail pane: a header of what the broker said about it, then the payload.
pub fn detail_text(m: &BrokerMessage, mode: DetailMode) -> String {
    let mut out = format!("Topic: {}\n", m.topic);
    let meta = meta_text(m);
    if !meta.is_empty() {
        out.push_str(&format!("{meta}\n"));
    }
    if let Some(key) = &m.key {
        out.push_str(&format!("Key: {}\n", payload_preview(key, PREVIEW_CHARS)));
    }
    for (name, value) in &m.headers {
        out.push_str(&format!(
            "Header {name}: {}\n",
            payload_preview(value, PREVIEW_CHARS)
        ));
    }
    out.push_str(&format!("{} bytes\n\n", m.payload.len()));
    out.push_str(&payload_text(&m.payload, mode));
    out
}

/// One line of the topic tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopicNode {
    /// The last level, shown at `depth`.
    pub label: String,
    pub depth: usize,
    /// The whole topic name for a topic that was seen; for a level that only leads to others,
    /// the prefix, which `pattern` turns into `prefix/#`.
    pub path: String,
    /// Whether `path` is itself a topic that was seen.
    pub is_topic: bool,
}

impl TopicNode {
    /// What clicking this row subscribes to.
    pub fn pattern(&self) -> String {
        if self.is_topic {
            self.path.clone()
        } else {
            format!("{}/#", self.path)
        }
    }
}

/// The tree of `topics`, split on `/`, with every level present and in name order. `filter` keeps
/// the topics containing it (case-insensitively) and the levels leading to them.
pub fn topic_tree(topics: &[TopicInfo], filter: &str) -> Vec<TopicNode> {
    let needle = filter.trim().to_lowercase();
    let mut names: Vec<&str> = topics
        .iter()
        .map(|t| t.name.as_str())
        .filter(|n| needle.is_empty() || n.to_lowercase().contains(&needle))
        .collect();
    // By level, not by string: `a-b` sorts before `a/b` as text and would split `a`'s children.
    names.sort_by(|a, b| a.split('/').cmp(b.split('/')));
    names.dedup();

    let topic_set: std::collections::HashSet<&str> = names.iter().copied().collect();
    let mut nodes: Vec<TopicNode> = Vec::new();
    // Where each path was first emitted, so a shared prefix is one row however many topics hang off it.
    let mut emitted: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for name in &names {
        let mut path = String::new();
        for (depth, level) in name.split('/').enumerate() {
            if depth > 0 {
                path.push('/');
            }
            path.push_str(level);
            if !emitted.contains_key(&path) {
                emitted.insert(path.clone(), nodes.len());
                nodes.push(TopicNode {
                    label: level.to_owned(),
                    depth,
                    path: path.clone(),
                    is_topic: topic_set.contains(path.as_str()),
                });
            }
        }
    }
    nodes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(topic: &str, payload: &[u8]) -> BrokerMessage {
        BrokerMessage {
            received_at: SystemTime::UNIX_EPOCH,
            topic: topic.into(),
            partition: None,
            offset: None,
            key: None,
            payload: payload.to_vec(),
            headers: vec![],
            qos: Some(1),
            retained: false,
        }
    }

    #[test]
    fn the_ring_never_holds_more_than_its_cap_and_drops_the_oldest() {
        let mut ring = Ring::new(3);
        let evicted = ring.push_all((0..5).map(|i| msg(&format!("t/{i}"), b"x")));
        assert_eq!((ring.len(), evicted), (3, 2));
        let topics: Vec<_> = ring.iter().map(|s| s.message.topic.as_str()).collect();
        assert_eq!(topics, ["t/2", "t/3", "t/4"]);
    }

    #[test]
    fn a_message_is_found_by_its_number_until_it_is_evicted() {
        let mut ring = Ring::new(2);
        ring.push_all([msg("a", b""), msg("b", b"")]);
        assert_eq!(ring.index_of(1), Some(1));
        ring.push_all([msg("c", b"")]);
        assert_eq!(ring.index_of(0), None, "evicted");
        assert_eq!(ring.index_of(1), Some(0));
        assert_eq!(ring.index_of(2), Some(1));
        assert_eq!(ring.index_of(3), None, "not yet arrived");
    }

    #[test]
    fn the_real_cap_is_ten_thousand() {
        let mut ring = Ring::new(RING_CAP);
        ring.push_all((0..RING_CAP + 5).map(|_| msg("t", b"")));
        assert_eq!(ring.len(), RING_CAP);
    }

    #[test]
    fn the_count_reads_with_separators() {
        assert_eq!(count_text(1234, 10_000), "1,234 messages (buffer 10,000)");
        assert_eq!(count_text(1, 10_000), "1 message (buffer 10,000)");
    }

    #[test]
    fn a_read_only_connection_refuses_with_a_sentence() {
        assert!(guard_write(false).is_ok());
        let said = guard_write(true).unwrap_err();
        assert!(said.contains("read-only") && said.ends_with('.'), "{said}");
    }

    #[test]
    fn time_is_utc_with_milliseconds() {
        let at = SystemTime::UNIX_EPOCH + std::time::Duration::from_millis(3_723_004);
        assert_eq!(time_text(at), "01:02:03.004");
    }

    #[test]
    fn rows_say_qos_retained_and_partition() {
        let mut m = msg("t", b"");
        m.retained = true;
        assert_eq!(meta_text(&m), "QoS 1 · retained");
        m.qos = None;
        m.retained = false;
        m.partition = Some(2);
        m.offset = Some(40);
        assert_eq!(meta_text(&m), "2/40");
    }

    #[test]
    fn a_preview_stays_on_one_line_and_is_cut() {
        assert_eq!(row_preview(b"a\nb"), "a⏎b");
        assert!(row_preview(&vec![b'x'; 500]).chars().count() <= PREVIEW_CHARS + 1);
    }

    #[test]
    fn the_detail_shows_text_json_and_hex() {
        assert_eq!(payload_text(b"{\"a\":1}", DetailMode::Text), "{\"a\":1}");
        assert_eq!(
            payload_text(b"{\"a\":1}", DetailMode::Json),
            "{\n  \"a\": 1\n}"
        );
        assert!(payload_text(b"nope", DetailMode::Json).starts_with("(not JSON"));
        let hex = payload_text(b"AB", DetailMode::Hex);
        assert!(
            hex.starts_with("00000000  41 42") && hex.contains("|AB|"),
            "{hex}"
        );
        assert!(payload_text(&[0xff], DetailMode::Text).starts_with("(not UTF-8"));
    }

    fn topic(name: &str) -> TopicInfo {
        TopicInfo {
            name: name.into(),
            partitions: None,
            detail: None,
        }
    }

    #[test]
    fn topics_are_a_tree_split_on_slashes() {
        let tree = topic_tree(
            &[topic("a/b"), topic("a/c"), topic("a"), topic("z/y/x")],
            "",
        );
        let shape: Vec<_> = tree
            .iter()
            .map(|n| (n.depth, n.label.as_str(), n.is_topic))
            .collect();
        assert_eq!(
            shape,
            [
                (0, "a", true),
                (1, "b", true),
                (1, "c", true),
                (0, "z", false),
                (1, "y", false),
                (2, "x", true),
            ]
        );
        assert_eq!(tree[0].pattern(), "a");
        assert_eq!(tree[3].pattern(), "z/#");
    }

    #[test]
    fn a_dash_does_not_split_a_levels_children() {
        let tree = topic_tree(&[topic("a/b"), topic("a-b"), topic("a/c")], "");
        let labels: Vec<_> = tree.iter().map(|n| (n.depth, n.label.as_str())).collect();
        assert_eq!(labels, [(0, "a"), (1, "b"), (1, "c"), (0, "a-b")]);
    }

    #[test]
    fn the_filter_keeps_matches_and_the_levels_above_them() {
        let tree = topic_tree(&[topic("a/b"), topic("x/Temp"), topic("x/y")], "temp");
        let labels: Vec<_> = tree.iter().map(|n| n.label.as_str()).collect();
        assert_eq!(labels, ["x", "Temp"]);
    }
}
