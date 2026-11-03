//! Message brokers, which are not databases.
//!
//! A broker has no finite result set. Putting one behind `dbconn::ResultStream`
//! would make the grid, export and transfer believe it ends, so brokers get their
//! own trait, [`Broker`], and the app gives them their own pane.

use std::time::SystemTime;
use tokio::sync::{mpsc, oneshot};

pub use dbconn::{DbError, DbResult, ServerInfo};

/// What a broker can do, so the pane shows only controls that mean something.
#[derive(Clone, Debug, Default)]
pub struct BrokerCapabilities {
    /// Kafka yes; MQTT and core NATS cannot list topics, they only observe them.
    pub lists_topics: bool,
    pub has_partitions: bool,
    pub replays_from_offset: bool,
    pub has_qos: bool,
    pub has_headers: bool,
}

#[derive(Clone, Debug)]
pub struct TopicInfo {
    pub name: String,
    pub partitions: Option<u32>,
    pub detail: Option<String>,
}

#[derive(Clone, Debug)]
pub enum StartAt {
    Latest,
    Earliest,
    Offset(i64),
    Timestamp(i64),
}

#[derive(Clone, Debug)]
pub struct SubscribeSpec {
    pub pattern: String,
    pub start: StartAt,
    pub partition: Option<i32>,
    pub qos: Option<u8>,
}

#[derive(Clone, Debug)]
pub struct BrokerMessage {
    pub received_at: SystemTime,
    pub topic: String,
    pub partition: Option<i32>,
    pub offset: Option<i64>,
    pub key: Option<Vec<u8>>,
    pub payload: Vec<u8>,
    pub headers: Vec<(String, Vec<u8>)>,
    pub qos: Option<u8>,
    pub retained: bool,
}

#[derive(Clone, Debug)]
pub struct Outgoing {
    pub topic: String,
    pub key: Option<Vec<u8>>,
    pub payload: Vec<u8>,
    pub headers: Vec<(String, Vec<u8>)>,
    pub qos: Option<u8>,
    pub retain: bool,
    pub partition: Option<i32>,
}

#[derive(Clone, Debug)]
pub struct PublishReceipt {
    pub partition: Option<i32>,
    pub offset: Option<i64>,
}

/// A live subscription: messages arrive on `messages` until it is stopped or dropped.
pub struct Subscription {
    pub messages: mpsc::Receiver<DbResult<BrokerMessage>>,
    stop: Option<oneshot::Sender<()>>,
}

impl Subscription {
    pub fn new(
        messages: mpsc::Receiver<DbResult<BrokerMessage>>,
        stop: oneshot::Sender<()>,
    ) -> Self {
        Subscription {
            messages,
            stop: Some(stop),
        }
    }

    /// Stops the subscription. Dropping it does the same.
    pub fn stop(mut self) {
        self.signal();
    }

    fn signal(&mut self) {
        if let Some(stop) = self.stop.take() {
            // The receiver being gone means the producer already finished.
            let _ = stop.send(());
        }
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.signal();
    }
}

#[async_trait::async_trait]
pub trait Broker: Send + Sync {
    async fn server_info(&self) -> DbResult<ServerInfo>;
    fn capabilities(&self) -> BrokerCapabilities;
    async fn topics(&self) -> DbResult<Vec<TopicInfo>>;
    async fn subscribe(&self, spec: SubscribeSpec) -> DbResult<Subscription>;
    async fn publish(&self, message: Outgoing) -> DbResult<PublishReceipt>;
    async fn close(&self) -> DbResult<()>;
}

/// The payload as text when it is valid UTF-8 (cut at `max` characters, with an
/// ellipsis), otherwise as `0x…` hex of the first `max` bytes.
pub fn payload_preview(bytes: &[u8], max: usize) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => {
            let mut chars = text.chars();
            let head: String = chars.by_ref().take(max).collect();
            if chars.next().is_some() {
                format!("{head}…")
            } else {
                head
            }
        }
        Err(_) => {
            let mut out = String::from("0x");
            for byte in bytes.iter().take(max) {
                out.push_str(&format!("{byte:02x}"));
            }
            if bytes.len() > max {
                out.push('…');
            }
            out
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_utf8_is_shown_as_it_is() {
        assert_eq!(payload_preview("héllo".as_bytes(), 200), "héllo");
        assert_eq!(payload_preview(b"", 10), "");
    }

    #[test]
    fn long_text_is_cut_on_a_character_boundary() {
        assert_eq!(payload_preview("ééééé".as_bytes(), 2), "éé…");
        assert_eq!(payload_preview(b"abc", 3), "abc");
    }

    #[test]
    fn binary_is_hex() {
        assert_eq!(payload_preview(&[0xff, 0x00, 0x10], 10), "0xff0010");
        assert_eq!(payload_preview(&[0xff, 0xfe, 0xfd], 2), "0xfffe…");
    }

    #[tokio::test]
    async fn dropping_a_subscription_signals_stop() {
        let (_tx, rx) = mpsc::channel(1);
        let (stop_tx, stop_rx) = oneshot::channel();
        drop(Subscription::new(rx, stop_tx));
        assert!(stop_rx.await.is_ok());
    }
}
