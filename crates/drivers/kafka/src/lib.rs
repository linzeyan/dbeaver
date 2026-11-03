//! Kafka as a [`dbstream::Broker`], over `rskafka` (pure-Rust protocol, no librdkafka).
//!
//! This is a *browser*: it reads partitions directly and commits nothing, because
//! rskafka has no consumer groups. Nothing here joins a group or stores an offset.
//!
//! C dependencies: the `compression-lz4` feature builds vendored C through the `lz4`
//! crate and `compression-zstd` uses `zstd-sys` (already in the tree via parquet).
//! Both compile with the system C compiler cargo already uses; nothing to install.
//! Without them, batches compressed by real producers cannot be read.
//!
//! URL: `kafka://user:pass@host1:9092,host2:9092/?sasl=plain|scram-sha-256|scram-sha-512&tls=true`.
//! Several hosts are parsed by hand; `url::Url` cannot read them.

use chrono::{TimeZone, Utc};
use dbstream::{
    Broker, BrokerCapabilities, BrokerMessage, DbError, DbResult, Outgoing, PublishReceipt,
    ServerInfo, StartAt, SubscribeSpec, Subscription, TopicInfo,
};
use rskafka::BackoffConfig;
use rskafka::client::error::{Error as KafkaError, ProtocolError};
use rskafka::client::partition::{Compression, OffsetAt, PartitionClient, UnknownTopicHandling};
use rskafka::client::{Client, ClientBuilder, Credentials, SaslConfig};
use rskafka::record::Record;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use tokio::sync::{mpsc, oneshot, watch};

const SUBSCRIPTION_BUFFER: usize = 4096;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mechanism {
    Plain,
    Scram256,
    Scram512,
}

#[derive(Debug)]
struct Target {
    brokers: Vec<String>,
    user: Option<String>,
    password: Option<String>,
    mechanism: Option<Mechanism>,
    tls: bool,
}

fn decode(s: &str) -> String {
    percent_encoding::percent_decode_str(s)
        .decode_utf8_lossy()
        .into_owned()
}

/// Errors never carry the string: it holds a password.
fn parse(url: &str) -> DbResult<Target> {
    let bad =
        || DbError::new("that is not a Kafka URL (kafka://host1:9092,host2:9092/?sasl=plain)");
    let rest = url.strip_prefix("kafka://").ok_or_else(bad)?;
    let (rest, query) = rest.split_once('?').unwrap_or((rest, ""));
    let authority = rest.split('/').next().unwrap_or("");
    let (userinfo, hosts) = match authority.rsplit_once('@') {
        Some((u, h)) => (Some(u), h),
        None => (None, authority),
    };
    let (user, password) = match userinfo {
        None => (None, None),
        Some(u) => match u.split_once(':') {
            Some((a, b)) => ((!a.is_empty()).then(|| decode(a)), Some(decode(b))),
            None => (Some(decode(u)), None),
        },
    };
    let brokers: Vec<String> = hosts
        .split(',')
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .map(|h| {
            // A port is whatever follows the last colon outside an IPv6 literal.
            let has_port = h.rsplit_once(':').is_some_and(|(head, p)| {
                !p.is_empty()
                    && p.bytes().all(|b| b.is_ascii_digit())
                    && !(head.contains(':') && !head.ends_with(']'))
            });
            if has_port {
                h.to_owned()
            } else {
                format!("{h}:9092")
            }
        })
        .collect();
    if brokers.is_empty() {
        return Err(DbError::new("that Kafka URL names no bootstrap server"));
    }
    let mut mechanism = None;
    let mut tls = false;
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        match k {
            "sasl" => {
                mechanism = Some(match v.to_ascii_lowercase().as_str() {
                    "plain" => Mechanism::Plain,
                    "scram-sha-256" => Mechanism::Scram256,
                    "scram-sha-512" => Mechanism::Scram512,
                    "" | "none" => continue,
                    other => {
                        return Err(DbError::new(format!(
                            "unknown SASL mechanism {other:?}; use plain, scram-sha-256 or scram-sha-512"
                        )));
                    }
                })
            }
            "tls" => tls = matches!(v, "true" | "1" | "yes"),
            _ => {}
        }
    }
    if mechanism.is_some() && user.is_none() {
        return Err(DbError::new("SASL needs a user name in the URL"));
    }
    Ok(Target {
        brokers,
        user,
        password,
        mechanism,
        tls,
    })
}

/// Kafka's default partitioner hash (murmur2), so a key lands where Java producers put it.
fn murmur2(data: &[u8]) -> u32 {
    const M: u32 = 0x5bd1e995;
    let mut h: u32 = 0x9747b28c ^ data.len() as u32;
    let mut chunks = data.chunks_exact(4);
    for c in &mut chunks {
        let mut k = u32::from_le_bytes([c[0], c[1], c[2], c[3]]);
        k = k.wrapping_mul(M);
        k ^= k >> 24;
        k = k.wrapping_mul(M);
        h = h.wrapping_mul(M);
        h ^= k;
    }
    let tail = chunks.remainder();
    if !tail.is_empty() {
        if tail.len() >= 3 {
            h ^= (tail[2] as u32) << 16;
        }
        if tail.len() >= 2 {
            h ^= (tail[1] as u32) << 8;
        }
        h ^= tail[0] as u32;
        h = h.wrapping_mul(M);
    }
    h ^= h >> 13;
    h = h.wrapping_mul(M);
    h ^= h >> 15;
    h
}

/// The partition a publish goes to: the explicit one, else the key's hash, else 0.
fn choose_partition(explicit: Option<i32>, key: Option<&[u8]>, count: i32) -> i32 {
    if let Some(p) = explicit {
        return p;
    }
    match key {
        Some(k) if count > 0 => ((murmur2(k) & 0x7fff_ffff) % count as u32) as i32,
        _ => 0,
    }
}

fn tls_config() -> DbResult<Arc<rustls::ClientConfig>> {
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

fn err(what: &str, e: impl std::fmt::Display) -> DbError {
    DbError::new(format!("Kafka {what} failed: {e}"))
}

pub struct KafkaBroker {
    client: Arc<Client>,
}

impl KafkaBroker {
    pub async fn connect(url: &str) -> DbResult<KafkaBroker> {
        let target = parse(url)?;
        // rskafka retries forever by default, so a dead address would hang the connect.
        // The deadline bounds every retry loop of this client, reads included.
        let backoff = BackoffConfig {
            deadline: Some(CONNECT_TIMEOUT),
            ..Default::default()
        };
        let mut builder = ClientBuilder::new(target.brokers)
            .client_id("dbclient")
            .backoff_config(backoff);
        if let Some(mechanism) = target.mechanism {
            let creds = Credentials::new(
                target.user.unwrap_or_default(),
                target.password.unwrap_or_default(),
            );
            builder = builder.sasl_config(match mechanism {
                Mechanism::Plain => SaslConfig::Plain(creds),
                Mechanism::Scram256 => SaslConfig::ScramSha256(creds),
                Mechanism::Scram512 => SaslConfig::ScramSha512(creds),
            });
        }
        if target.tls {
            builder = builder.tls_config(tls_config()?);
        }
        let client = tokio::time::timeout(CONNECT_TIMEOUT * 2, builder.build())
            .await
            .map_err(|_| DbError::new("Kafka connect timed out"))?
            .map_err(|e| err("connect", e))?;
        Ok(KafkaBroker {
            client: Arc::new(client),
        })
    }
}

fn to_message(topic: &str, partition: i32, r: rskafka::record::RecordAndOffset) -> BrokerMessage {
    BrokerMessage {
        received_at: SystemTime::now(),
        topic: topic.to_owned(),
        partition: Some(partition),
        offset: Some(r.offset),
        key: r.record.key,
        payload: r.record.value.unwrap_or_default(),
        headers: r.record.headers.into_iter().collect(),
        qos: None,
        retained: false,
    }
}

async fn resolve_start(pc: &PartitionClient, start: &StartAt) -> Result<i64, KafkaError> {
    match start {
        StartAt::Latest => pc.get_offset(OffsetAt::Latest).await,
        StartAt::Earliest => pc.get_offset(OffsetAt::Earliest).await,
        StartAt::Offset(n) => Ok(*n),
        StartAt::Timestamp(ms) => {
            let dt = Utc
                .timestamp_millis_opt(*ms)
                .single()
                .unwrap_or_else(Utc::now);
            pc.get_offset(OffsetAt::Timestamp(dt)).await
        }
    }
}

async fn read_partition(
    pc: PartitionClient,
    topic: String,
    start: StartAt,
    tx: mpsc::Sender<DbResult<BrokerMessage>>,
    mut stop: watch::Receiver<bool>,
) {
    let partition = pc.partition();
    let mut offset = match resolve_start(&pc, &start).await {
        Ok(o) => o,
        Err(e) => {
            let _ = tx.send(Err(err("offset lookup", e))).await;
            return;
        }
    };
    let mut noted = false;
    loop {
        if *stop.borrow() || tx.is_closed() {
            return;
        }
        let fetched = tokio::select! {
            _ = stop.changed() => return,
            r = pc.fetch_records(offset, 1..1_000_000, 500) => r,
        };
        match fetched {
            Ok((records, _high)) => {
                for r in records {
                    offset = r.offset + 1;
                    if tx.send(Ok(to_message(&topic, partition, r))).await.is_err() {
                        return;
                    }
                }
            }
            Err(KafkaError::ServerError {
                protocol_error: ProtocolError::OffsetOutOfRange,
                ..
            }) => {
                match pc.get_offset(OffsetAt::Earliest).await {
                    Ok(o) => offset = o,
                    Err(e) => {
                        let _ = tx.send(Err(err("offset lookup", e))).await;
                        return;
                    }
                }
                if !noted {
                    noted = true;
                    let _ = tx
                        .send(Err(DbError::new(format!(
                            "partition {partition}: offset out of range, restarting from the earliest offset ({offset})"
                        ))))
                        .await;
                }
            }
            Err(e) => {
                let _ = tx
                    .send(Err(err(&format!("fetch on partition {partition}"), e)))
                    .await;
                return;
            }
        }
    }
}

#[async_trait::async_trait]
impl Broker for KafkaBroker {
    async fn server_info(&self) -> DbResult<ServerInfo> {
        // rskafka exposes no broker version, and a guess would be a lie.
        Ok(ServerInfo::new("Kafka", "(protocol)"))
    }

    fn capabilities(&self) -> BrokerCapabilities {
        BrokerCapabilities {
            lists_topics: true,
            has_partitions: true,
            replays_from_offset: true,
            has_qos: false,
            has_headers: true,
        }
    }

    async fn topics(&self) -> DbResult<Vec<TopicInfo>> {
        let mut topics = self
            .client
            .list_topics()
            .await
            .map_err(|e| err("topic listing", e))?;
        topics.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(topics
            .into_iter()
            // Internal topics are noise until someone asks for them by name.
            .filter(|t| !t.name.starts_with("__"))
            .map(|t| TopicInfo {
                partitions: Some(t.partitions.len() as u32),
                name: t.name,
                detail: None,
            })
            .collect())
    }

    async fn subscribe(&self, spec: SubscribeSpec) -> DbResult<Subscription> {
        let topic = spec.pattern.clone();
        let listed = self
            .client
            .list_topics()
            .await
            .map_err(|e| err("topic listing", e))?;
        let Some(info) = listed.into_iter().find(|t| t.name == topic) else {
            return Err(DbError::new(format!(
                "there is no Kafka topic named {topic:?}"
            )));
        };
        let partitions: Vec<i32> = match spec.partition {
            Some(p) if info.partitions.contains(&p) => vec![p],
            Some(p) => {
                return Err(DbError::new(format!(
                    "topic {topic:?} has no partition {p}"
                )));
            }
            None => info.partitions.iter().copied().collect(),
        };
        let (tx, rx) = mpsc::channel(SUBSCRIPTION_BUFFER);
        let (stop_tx, stop_rx) = oneshot::channel::<()>();
        let (watch_tx, watch_rx) = watch::channel(false);
        for p in partitions {
            let pc = self
                .client
                .partition_client(topic.clone(), p, UnknownTopicHandling::Retry)
                .await
                .map_err(|e| err("partition lookup", e))?;
            tokio::spawn(read_partition(
                pc,
                topic.clone(),
                spec.start.clone(),
                tx.clone(),
                watch_rx.clone(),
            ));
        }
        tokio::spawn(async move {
            // Fires on stop() and on drop alike.
            let _ = stop_rx.await;
            let _ = watch_tx.send(true);
        });
        Ok(Subscription::new(rx, stop_tx))
    }

    async fn publish(&self, message: Outgoing) -> DbResult<PublishReceipt> {
        let partition = match (message.partition, &message.key) {
            (Some(p), _) => p,
            (None, key) => {
                let count = self
                    .client
                    .list_topics()
                    .await
                    .map_err(|e| err("topic listing", e))?
                    .into_iter()
                    .find(|t| t.name == message.topic)
                    .map(|t| t.partitions.len() as i32)
                    .ok_or_else(|| {
                        DbError::new(format!("there is no Kafka topic named {:?}", message.topic))
                    })?;
                choose_partition(None, key.as_deref(), count)
            }
        };
        let pc = self
            .client
            .partition_client(
                message.topic.clone(),
                partition,
                UnknownTopicHandling::Error,
            )
            .await
            .map_err(|e| err("partition lookup", e))?;
        let record = Record {
            key: message.key,
            value: Some(message.payload),
            headers: message.headers.into_iter().collect::<BTreeMap<_, _>>(),
            timestamp: Utc::now(),
        };
        let offsets = tokio::time::timeout(
            Duration::from_secs(30),
            pc.produce(vec![record], Compression::NoCompression),
        )
        .await
        .map_err(|_| DbError::new("Kafka publish timed out"))?
        .map_err(|e| err("publish", e))?;
        Ok(PublishReceipt {
            partition: Some(partition),
            offset: offsets.first().copied(),
        })
    }

    async fn close(&self) -> DbResult<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn several_hosts_and_options_are_read() {
        let t =
            parse("kafka://us%40er:p%3Aw@a:9093,b,[::1]:1/?sasl=scram-sha-512&tls=true").unwrap();
        assert_eq!(t.brokers, ["a:9093", "b:9092", "[::1]:1"]);
        assert_eq!(t.user.as_deref(), Some("us@er"));
        assert_eq!(t.password.as_deref(), Some("p:w"));
        assert_eq!(t.mechanism, Some(Mechanism::Scram512));
        assert!(t.tls);
        let t = parse("kafka://h").unwrap();
        assert_eq!(t.brokers, ["h:9092"]);
        assert!(t.mechanism.is_none() && !t.tls);
    }

    #[test]
    fn bad_urls_are_refused_without_the_password() {
        assert!(parse("http://h").is_err());
        assert!(parse("kafka://").is_err());
        assert!(parse("kafka://u:p@h/?sasl=bogus").is_err());
        assert!(parse("kafka://h/?sasl=plain").is_err());
        let e = parse("mqtt://u:hunter2@h").err().unwrap().to_string();
        assert!(!e.contains("hunter2"));
        let e = parse("kafka://u:hunter2@h/?sasl=bogus")
            .err()
            .unwrap()
            .to_string();
        assert!(!e.contains("hunter2"));
    }

    #[test]
    fn murmur2_matches_kafkas_own_vectors() {
        // From Apache Kafka's UtilsTest.testMurmur2.
        assert_eq!(murmur2(b"21") as i32, -973932308);
        assert_eq!(murmur2(b"foobar") as i32, -790332482);
        assert_eq!(murmur2(b"a-little-bit-long-string") as i32, -985981536);
    }

    #[test]
    fn partition_choice_prefers_explicit_then_key_then_zero() {
        assert_eq!(choose_partition(Some(3), Some(b"k"), 5), 3);
        assert_eq!(choose_partition(None, None, 5), 0);
        let p = choose_partition(None, Some(b"user-1"), 4);
        assert!((0..4).contains(&p));
        assert_eq!(p, choose_partition(None, Some(b"user-1"), 4));
    }
}
