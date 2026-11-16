//! MQTT 3.1.1 as a [`dbstream::Broker`], over `rumqttc`.
//!
//! MQTT cannot list topics, so `topics()` answers with the ones *observed* since
//! connecting. One task polls the `EventLoop` for the life of the connection and
//! fans each incoming publish out to the subscriptions whose filter matches.

use dbstream::{
    Broker, BrokerCapabilities, BrokerMessage, DbError, DbResult, Outgoing, PublishReceipt,
    ServerInfo, SubscribeSpec, Subscription, TopicInfo,
};
use rumqttc::{AsyncClient, Event, MqttOptions, Packet, QoS, TlsConfiguration, Transport};
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};
use tokio::sync::{mpsc, oneshot};

/// Observed topics kept at most, so a firehose of unique topics cannot grow without bound.
const MAX_OBSERVED: usize = 10_000;
/// Messages queued per subscription before the poll task starts dropping for it.
const SUBSCRIPTION_BUFFER: usize = 4096;

/// Whether `topic` matches the subscription `filter` (MQTT 3.1.1 §4.7).
///
/// `+` is one level, `#` is the rest (and the parent: `a/#` matches `a`). A topic
/// starting with `$` is not matched by a filter whose first level is a wildcard.
pub fn topic_matches(filter: &str, topic: &str) -> bool {
    if topic.starts_with('$') && (filter.starts_with('#') || filter.starts_with('+')) {
        return false;
    }
    let mut f = filter.split('/');
    let mut t = topic.split('/');
    loop {
        match (f.next(), t.next()) {
            (Some("#"), _) => return true,
            (Some("+"), Some(_)) => {}
            (Some(a), Some(b)) if a == b => {}
            (None, None) => return true,
            _ => return false,
        }
    }
}

struct Entry {
    id: u64,
    filter: String,
    tx: mpsc::Sender<DbResult<BrokerMessage>>,
}

#[derive(Default)]
struct State {
    subs: Vec<Entry>,
    observed: BTreeSet<String>,
    next_id: u64,
}

struct Shared {
    state: Mutex<State>,
    connected: AtomicBool,
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }
}

pub struct MqttBroker {
    client: AsyncClient,
    shared: Arc<Shared>,
    /// Dropping this ends the poll task.
    _shutdown: oneshot::Sender<()>,
}

struct Target {
    host: String,
    port: u16,
    tls: bool,
    user: Option<String>,
    password: Option<String>,
    client_id: String,
}

fn parse(url: &str) -> DbResult<Target> {
    // Errors never carry the string: it holds a password.
    let parsed = url::Url::parse(url)
        .map_err(|_| DbError::new("that is not an MQTT URL (mqtt://user:pass@host:1883)"))?;
    let tls = match parsed.scheme() {
        "mqtt" => false,
        "mqtts" => true,
        other => return Err(DbError::new(format!("{other}:// is not an MQTT scheme"))),
    };
    let host = parsed
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| DbError::new("that MQTT URL names no host"))?
        .trim_matches(['[', ']'])
        .to_owned();
    let decode = |s: &str| {
        percent_encoding::percent_decode_str(s)
            .decode_utf8_lossy()
            .into_owned()
    };
    let user = (!parsed.username().is_empty()).then(|| decode(parsed.username()));
    let password = parsed.password().map(decode);
    let client_id = parsed
        .query_pairs()
        .find(|(k, _)| k == "client_id")
        .map(|(_, v)| v.into_owned())
        .unwrap_or_else(|| {
            let nanos = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map_or(0, |d| d.subsec_nanos());
            format!("dbclient-{}-{nanos:x}", std::process::id())
        });
    Ok(Target {
        host,
        port: parsed.port().unwrap_or(if tls { 8883 } else { 1883 }),
        tls,
        user,
        password,
        client_id,
    })
}

fn tls_config() -> DbResult<Arc<rustls::ClientConfig>> {
    // Named provider, not the process default: see crates/drivers/postgres/src/tls.rs.
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| DbError::new(format!("TLS setup failed: {e}")))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

fn qos_of(level: Option<u8>) -> QoS {
    match level {
        Some(2) => QoS::ExactlyOnce,
        Some(1) => QoS::AtLeastOnce,
        _ => QoS::AtMostOnce,
    }
}

fn level_of(qos: QoS) -> u8 {
    qos as u8
}

impl MqttBroker {
    /// Connects and waits for the CONNACK, so a wrong host or refused login fails here.
    pub async fn connect(url: &str) -> DbResult<MqttBroker> {
        let target = parse(url)?;
        let mut options = MqttOptions::new(target.client_id, target.host, target.port);
        options.set_keep_alive(Duration::from_secs(30));
        if let Some(user) = target.user {
            options.set_credentials(user, target.password.unwrap_or_default());
        }
        if target.tls {
            options.set_transport(Transport::tls_with_config(TlsConfiguration::Rustls(
                tls_config()?,
            )));
        }
        let (client, mut eventloop) = AsyncClient::new(options, 256);
        let shared = Arc::new(Shared {
            state: Mutex::new(State::default()),
            connected: AtomicBool::new(false),
        });
        let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
        let (ready_tx, ready_rx) = oneshot::channel::<DbResult<()>>();

        let task_shared = shared.clone();
        let task_client = client.clone();
        tokio::spawn(async move {
            let mut ready = Some(ready_tx);
            loop {
                let event = tokio::select! {
                    _ = &mut shutdown_rx => {
                        // The connection was dropped (a closed tab): say goodbye with a
                        // DISCONNECT, so the broker sees a client leaving and not one that
                        // vanished (it would log the latter, and publish a will message).
                        // The packet is written by the event loop, so poll it until it has been
                        // — bounded, a dead socket must not keep this task alive.
                        if task_client.try_disconnect().is_ok() {
                            let _ = tokio::time::timeout(Duration::from_secs(1), async {
                                // Stop at the DISCONNECT itself: requests queued behind it (a
                                // subscription's UNSUBSCRIBE on drop) must not follow it onto the
                                // wire — Mosquitto answers those with a protocol error.
                                while let Ok(event) = eventloop.poll().await {
                                    if matches!(
                                        event,
                                        Event::Outgoing(rumqttc::Outgoing::Disconnect)
                                    ) {
                                        break;
                                    }
                                }
                            })
                            .await;
                        }
                        break;
                    }
                    event = eventloop.poll() => event,
                };
                match event {
                    Ok(Event::Incoming(Packet::ConnAck(_))) => {
                        task_shared.connected.store(true, Ordering::SeqCst);
                        if let Some(ready) = ready.take() {
                            let _ = ready.send(Ok(()));
                        }
                        // A reconnect starts a clean session: ask for the filters again.
                        let filters: Vec<String> = {
                            let state = task_shared.lock();
                            let mut f: Vec<String> =
                                state.subs.iter().map(|e| e.filter.clone()).collect();
                            f.sort();
                            f.dedup();
                            f
                        };
                        for filter in filters {
                            let _ = task_client.try_subscribe(filter, QoS::AtMostOnce);
                        }
                    }
                    Ok(Event::Incoming(Packet::Publish(p))) => {
                        let message = BrokerMessage {
                            received_at: SystemTime::now(),
                            topic: p.topic.clone(),
                            partition: None,
                            offset: None,
                            key: None,
                            payload: p.payload.to_vec(),
                            headers: Vec::new(),
                            qos: Some(level_of(p.qos)),
                            retained: p.retain,
                        };
                        let mut state = task_shared.lock();
                        if state.observed.len() < MAX_OBSERVED || state.observed.contains(&p.topic)
                        {
                            state.observed.insert(p.topic.clone());
                        }
                        for entry in state
                            .subs
                            .iter()
                            .filter(|e| topic_matches(&e.filter, &p.topic))
                        {
                            // Full means the consumer is behind; dropping beats
                            // stalling the socket that every subscription shares.
                            let _ = entry.tx.try_send(Ok(message.clone()));
                        }
                    }
                    Ok(_) => {}
                    Err(error) => {
                        task_shared.connected.store(false, Ordering::SeqCst);
                        let message = format!("MQTT connection error: {error}");
                        if let Some(ready) = ready.take() {
                            let _ = ready.send(Err(DbError::new(message)));
                            break;
                        }
                        {
                            let state = task_shared.lock();
                            for entry in &state.subs {
                                let _ = entry.tx.try_send(Err(DbError::new(message.clone())));
                            }
                        }
                        // poll() reconnects on the next call; do not spin on a dead broker.
                        tokio::select! {
                            _ = &mut shutdown_rx => break,
                            _ = tokio::time::sleep(Duration::from_secs(2)) => {}
                        }
                    }
                }
            }
        });

        match ready_rx.await {
            Ok(Ok(())) => Ok(MqttBroker {
                client,
                shared,
                _shutdown: shutdown_tx,
            }),
            Ok(Err(e)) => Err(e),
            Err(_) => Err(DbError::new(
                "the MQTT connection task ended before connecting",
            )),
        }
    }

    /// Whether the last poll succeeded.
    pub fn is_connected(&self) -> bool {
        self.shared.connected.load(Ordering::SeqCst)
    }
}

#[async_trait::async_trait]
impl Broker for MqttBroker {
    async fn server_info(&self) -> DbResult<ServerInfo> {
        // MQTT has no version query; this is the protocol level we speak.
        Ok(ServerInfo::new("MQTT broker", "3.1.1 (protocol)"))
    }

    fn capabilities(&self) -> BrokerCapabilities {
        BrokerCapabilities {
            has_qos: true,
            ..Default::default()
        }
    }

    async fn topics(&self) -> DbResult<Vec<TopicInfo>> {
        Ok(self
            .shared
            .lock()
            .observed
            .iter()
            .map(|name| TopicInfo {
                name: name.clone(),
                partitions: None,
                detail: Some("observed".into()),
            })
            .collect())
    }

    async fn subscribe(&self, spec: SubscribeSpec) -> DbResult<Subscription> {
        let (tx, rx) = mpsc::channel(SUBSCRIPTION_BUFFER);
        let (stop_tx, stop_rx) = oneshot::channel::<()>();
        // Registered before the SUBSCRIBE goes out, so a retained message that
        // arrives straight after the SUBACK is not missed.
        let id = {
            let mut state = self.shared.lock();
            state.next_id += 1;
            let id = state.next_id;
            state.subs.push(Entry {
                id,
                filter: spec.pattern.clone(),
                tx,
            });
            id
        };
        if let Err(error) = self
            .client
            .subscribe(spec.pattern.clone(), qos_of(spec.qos))
            .await
        {
            self.shared.lock().subs.retain(|e| e.id != id);
            return Err(DbError::new(format!("subscribe failed: {error}")));
        }

        let shared = self.shared.clone();
        let client = self.client.clone();
        let filter = spec.pattern;
        tokio::spawn(async move {
            // Fires on stop() and on drop alike.
            let _ = stop_rx.await;
            let last = {
                let mut state = shared.lock();
                state.subs.retain(|e| e.id != id);
                !state.subs.iter().any(|e| e.filter == filter)
            };
            if last {
                let _ = client.unsubscribe(filter).await;
            }
        });
        Ok(Subscription::new(rx, stop_tx))
    }

    async fn publish(&self, message: Outgoing) -> DbResult<PublishReceipt> {
        self.client
            .publish(
                message.topic,
                qos_of(message.qos),
                message.retain,
                message.payload,
            )
            .await
            .map_err(|e| DbError::new(format!("publish failed: {e}")))?;
        Ok(PublishReceipt {
            partition: None,
            offset: None,
        })
    }

    async fn close(&self) -> DbResult<()> {
        let _ = self.client.disconnect().await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plus_matches_exactly_one_level() {
        assert!(topic_matches("a/+/c", "a/b/c"));
        assert!(!topic_matches("a/+/c", "a/b/d"));
        assert!(!topic_matches("a/+/c", "a/c"));
        assert!(!topic_matches("a/+/c", "a/b/x/c"));
        assert!(topic_matches("+", "a"));
        assert!(!topic_matches("+", "a/b"));
    }

    #[test]
    fn hash_matches_the_rest_and_the_parent() {
        assert!(topic_matches("a/#", "a/b/c"));
        assert!(topic_matches("a/#", "a"));
        assert!(!topic_matches("a/#", "b/a"));
        assert!(topic_matches("#", "x/y/z"));
        assert!(topic_matches("#", "x"));
    }

    #[test]
    fn exact_filters_match_exactly() {
        assert!(topic_matches("a/b", "a/b"));
        assert!(!topic_matches("a/b", "a/b/c"));
        assert!(!topic_matches("a/b/c", "a/b"));
    }

    #[test]
    fn dollar_topics_are_not_matched_by_a_leading_wildcard() {
        assert!(!topic_matches("#", "$SYS/broker/uptime"));
        assert!(!topic_matches("+/broker", "$SYS/broker"));
        assert!(topic_matches("$SYS/#", "$SYS/broker/uptime"));
    }

    #[test]
    fn urls_are_read_with_defaults_and_escapes() {
        let t = parse("mqtt://us%40er:p%3Aw@broker.local?client_id=me").unwrap();
        assert_eq!(
            (t.host.as_str(), t.port, t.tls, t.client_id.as_str()),
            ("broker.local", 1883, false, "me")
        );
        assert_eq!(t.user.as_deref(), Some("us@er"));
        assert_eq!(t.password.as_deref(), Some("p:w"));
        let t = parse("mqtts://h").unwrap();
        assert_eq!((t.port, t.tls), (8883, true));
        assert!(parse("http://h").is_err());
    }

    #[test]
    fn a_bad_url_error_does_not_repeat_the_password() {
        let e = parse("kafka://u:hunter2@h").err().unwrap().to_string();
        assert!(!e.contains("hunter2"));
    }
}
