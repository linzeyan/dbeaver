//! NATS as a [`dbstream::Broker`], over `async-nats`.
//!
//! Core NATS has no subject directory, so `topics()` answers with the JetStream
//! stream names (when JetStream is enabled) plus the subjects *observed* on this
//! connection's subscriptions. Replay needs JetStream consumers, which are out of
//! scope: a subscription starts at "now".

use async_nats::{ConnectOptions, HeaderMap};
use dbstream::{
    Broker, BrokerCapabilities, BrokerMessage, DbError, DbResult, Outgoing, PublishReceipt,
    ServerInfo, StartAt, SubscribeSpec, Subscription, TopicInfo,
};
use futures_util::StreamExt;
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;
use tokio::sync::{mpsc, oneshot};

const MAX_OBSERVED: usize = 10_000;
const SUBSCRIPTION_BUFFER: usize = 4096;

#[derive(Debug)]
struct Target {
    addr: String,
    user: Option<String>,
    password: Option<String>,
    token: Option<String>,
    tls: bool,
}

fn decode(s: &str) -> String {
    percent_encoding::percent_decode_str(s)
        .decode_utf8_lossy()
        .into_owned()
}

/// Errors never carry the string: it holds a password or token.
fn parse(url: &str) -> DbResult<Target> {
    let parsed = url::Url::parse(url)
        .map_err(|_| DbError::new("that is not a NATS URL (nats://user:pass@host:4222)"))?;
    let tls = match parsed.scheme() {
        "nats" => false,
        "tls" => true,
        other => return Err(DbError::new(format!("{other}:// is not a NATS scheme"))),
    };
    let host = parsed
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| DbError::new("that NATS URL names no host"))?;
    let user = (!parsed.username().is_empty()).then(|| decode(parsed.username()));
    let password = parsed.password().map(decode);
    let token = parsed
        .query_pairs()
        .find(|(k, _)| k == "token")
        .map(|(_, v)| v.into_owned());
    // The scheme tells async-nats whether to require TLS; credentials travel in options.
    let scheme = if tls { "tls" } else { "nats" };
    Ok(Target {
        addr: format!("{scheme}://{host}:{}", parsed.port().unwrap_or(4222)),
        user,
        password,
        token,
        tls,
    })
}

/// Whether `pattern` is a legal NATS subject or wildcard subscription.
///
/// Tokens are separated by `.`; `*` is exactly one whole token; `>` is a whole
/// token and only the last one; no empty tokens, no whitespace.
pub fn validate_pattern(pattern: &str) -> Result<(), String> {
    if pattern.is_empty() {
        return Err("a NATS subject cannot be empty".into());
    }
    if pattern.chars().any(char::is_whitespace) {
        return Err("a NATS subject cannot contain whitespace".into());
    }
    let tokens: Vec<&str> = pattern.split('.').collect();
    for (i, token) in tokens.iter().enumerate() {
        if token.is_empty() {
            return Err(
                "a NATS subject cannot have an empty token (a leading, trailing or doubled '.')"
                    .into(),
            );
        }
        if token.contains('>') && (*token != ">" || i + 1 != tokens.len()) {
            return Err("'>' must be a whole token and the last one".into());
        }
        if token.contains('*') && *token != "*" {
            return Err("'*' must be a whole token".into());
        }
    }
    Ok(())
}

pub struct NatsBroker {
    client: async_nats::Client,
    observed: Arc<Mutex<BTreeSet<String>>>,
}

impl NatsBroker {
    pub async fn connect(url: &str) -> DbResult<NatsBroker> {
        let target = parse(url)?;
        let mut options = match (target.token, target.user) {
            (Some(token), _) => ConnectOptions::with_token(token),
            (None, Some(user)) => {
                ConnectOptions::with_user_and_password(user, target.password.unwrap_or_default())
            }
            (None, None) => ConnectOptions::new(),
        };
        if target.tls {
            options = options.require_tls(true);
        }
        let client = options
            .name("dbclient")
            .connect(target.addr)
            .await
            .map_err(|e| DbError::new(format!("NATS connect failed: {e}")))?;
        Ok(NatsBroker {
            client,
            observed: Arc::new(Mutex::new(BTreeSet::new())),
        })
    }
}

#[async_trait::async_trait]
impl Broker for NatsBroker {
    async fn server_info(&self) -> DbResult<ServerInfo> {
        Ok(ServerInfo::new("NATS", self.client.server_info().version))
    }

    fn capabilities(&self) -> BrokerCapabilities {
        BrokerCapabilities {
            // Core NATS has no subject directory.
            lists_topics: false,
            has_partitions: false,
            replays_from_offset: false,
            has_qos: false,
            has_headers: true,
        }
    }

    async fn topics(&self) -> DbResult<Vec<TopicInfo>> {
        let mut out = Vec::new();
        // JetStream may be disabled on the server; then there are simply no streams.
        let js = async_nats::jetstream::new(self.client.clone());
        let mut names = js.stream_names();
        while let Some(Ok(name)) = names.next().await {
            out.push(TopicInfo {
                name,
                partitions: None,
                detail: Some("stream".into()),
            });
        }
        let observed = self.observed.lock().unwrap_or_else(|p| p.into_inner());
        out.extend(observed.iter().map(|name| TopicInfo {
            name: name.clone(),
            partitions: None,
            detail: Some("observed".into()),
        }));
        Ok(out)
    }

    async fn subscribe(&self, spec: SubscribeSpec) -> DbResult<Subscription> {
        if !matches!(spec.start, StartAt::Latest) {
            return Err(DbError::new(
                "core NATS cannot replay: a subscription only sees messages from now on (replay needs a JetStream consumer, which this client does not offer)",
            ));
        }
        validate_pattern(&spec.pattern).map_err(DbError::new)?;
        let mut subscriber = self
            .client
            .subscribe(spec.pattern.clone())
            .await
            .map_err(|e| DbError::new(format!("subscribe failed: {e}")))?;
        let (tx, rx) = mpsc::channel(SUBSCRIPTION_BUFFER);
        let (stop_tx, mut stop_rx) = oneshot::channel::<()>();
        let observed = self.observed.clone();
        tokio::spawn(async move {
            loop {
                let message = tokio::select! {
                    _ = &mut stop_rx => break,
                    m = subscriber.next() => match m { Some(m) => m, None => break },
                };
                let subject = message.subject.to_string();
                {
                    let mut set = observed.lock().unwrap_or_else(|p| p.into_inner());
                    if set.len() < MAX_OBSERVED || set.contains(&subject) {
                        set.insert(subject.clone());
                    }
                }
                let headers = message
                    .headers
                    .as_ref()
                    .map(|h| {
                        h.iter()
                            .flat_map(|(k, vs)| {
                                vs.iter()
                                    .map(move |v| (k.to_string(), v.to_string().into_bytes()))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let out = BrokerMessage {
                    received_at: SystemTime::now(),
                    topic: subject,
                    partition: None,
                    offset: None,
                    key: None,
                    payload: message.payload.to_vec(),
                    headers,
                    qos: None,
                    retained: false,
                };
                if tx.send(Ok(out)).await.is_err() {
                    break;
                }
            }
            // Dropping the subscriber unsubscribes.
        });
        Ok(Subscription::new(rx, stop_tx))
    }

    async fn publish(&self, message: Outgoing) -> DbResult<PublishReceipt> {
        validate_pattern(&message.topic).map_err(DbError::new)?;
        if message.topic.contains(['*', '>']) {
            return Err(DbError::new(
                "a NATS subject to publish to cannot contain wildcards",
            ));
        }
        let payload = bytes_of(message.payload);
        let result = if message.headers.is_empty() {
            self.client.publish(message.topic, payload).await
        } else {
            let mut headers = HeaderMap::new();
            for (k, v) in message.headers {
                headers.insert(k, String::from_utf8_lossy(&v).into_owned());
            }
            self.client
                .publish_with_headers(message.topic, headers, payload)
                .await
        };
        result.map_err(|e| DbError::new(format!("publish failed: {e}")))?;
        self.client
            .flush()
            .await
            .map_err(|e| DbError::new(format!("publish failed: {e}")))?;
        Ok(PublishReceipt {
            partition: None,
            offset: None,
        })
    }

    async fn close(&self) -> DbResult<()> {
        let _ = self.client.drain().await;
        Ok(())
    }
}

fn bytes_of(v: Vec<u8>) -> bytes::Bytes {
    bytes::Bytes::from(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcard_patterns_are_validated() {
        for ok in [">", "a", "a.b", "a.*", "a.*.c", "a.>", "*", "*.>"] {
            assert!(validate_pattern(ok).is_ok(), "{ok}");
        }
        for bad in [
            "", "a..b", ".a", "a.", "a.>.b", "a>", "a.b*", "a b", ">.a", "a.>b",
        ] {
            assert!(validate_pattern(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn urls_are_read_with_defaults_and_escapes() {
        let t = parse("nats://us%40er:p%3Aw@h").unwrap();
        assert_eq!(t.addr, "nats://h:4222");
        assert_eq!(t.user.as_deref(), Some("us@er"));
        assert_eq!(t.password.as_deref(), Some("p:w"));
        let t = parse("tls://h:4333?token=abc").unwrap();
        assert_eq!(
            (t.addr.as_str(), t.tls, t.token.as_deref()),
            ("tls://h:4333", true, Some("abc"))
        );
        assert!(parse("http://h").is_err());
        let e = parse("kafka://u:hunter2@h").err().unwrap().to_string();
        assert!(!e.contains("hunter2"));
    }
}
