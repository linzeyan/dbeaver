//! `/v3/watch`: a stream of events for a key or a prefix.

use crate::session::EtcdSource;
use crate::wire;
use dbconn::{DbError, DbResult};
use dbstream::{BrokerMessage, Subscription};
use serde_json::{Value, json};
use std::time::SystemTime;
use tokio::sync::{mpsc, oneshot};

const BUFFER: usize = 1024;

/// The messages one answer of the watch stream carries. Empty for the answer that only says the
/// watch was created. An `Err` for a watch the server cancelled (a compacted start revision, say).
pub fn events_of(answer: &Value) -> Vec<DbResult<BrokerMessage>> {
    let Some(result) = answer.get("result") else {
        return match answer.get("error") {
            Some(e) => vec![Err(DbError::new(format!(
                "the watch failed: {}",
                e.get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown error")
            )))],
            None => Vec::new(),
        };
    };
    let mut out = Vec::new();
    for event in result
        .get("events")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        // `type` is absent for a PUT, which is the enum's zero value.
        let kind = match event.get("type").and_then(Value::as_str) {
            Some("DELETE") => "DELETE",
            _ => "PUT",
        };
        let kv = match event.get("kv").map(wire::parse_kv) {
            Some(Ok(kv)) => kv,
            Some(Err(e)) => {
                out.push(Err(e));
                continue;
            }
            None => continue,
        };
        out.push(Ok(BrokerMessage {
            received_at: SystemTime::now(),
            topic: wire::display(&kv.key),
            partition: None,
            offset: Some(kv.mod_revision),
            key: Some(kv.key),
            payload: kv.value,
            headers: vec![("type".to_string(), kind.as_bytes().to_vec())],
            qos: None,
            retained: false,
        }));
    }
    if result.get("canceled").and_then(Value::as_bool) == Some(true) {
        let why = result
            .get("cancel_reason")
            .and_then(Value::as_str)
            .filter(|r| !r.is_empty())
            .unwrap_or("the server cancelled it");
        out.push(Err(DbError::new(format!("the watch ended: {why}"))));
    }
    out
}

impl EtcdSource {
    /// Watches `key` (or every key under it, with `prefix`), from `start_revision` or from now.
    /// Messages arrive until the subscription is stopped or dropped.
    ///
    /// Returns once the server has confirmed the watch exists, so a write made after this
    /// returns is seen.
    pub async fn watch(
        &self,
        key: &[u8],
        prefix: bool,
        start_revision: Option<i64>,
    ) -> DbResult<Subscription> {
        let (start, end) = if prefix {
            let (s, e) = wire::prefix_range(key);
            (s, Some(e))
        } else {
            (key.to_vec(), None)
        };
        if start.is_empty() {
            return Err(DbError::new("a watch needs a key, or --prefix with one"));
        }
        let mut create = serde_json::Map::new();
        create.insert("key".into(), json!(wire::enc(&start)));
        if let Some(end) = end {
            create.insert("range_end".into(), json!(wire::enc(&end)));
        }
        if let Some(rev) = start_revision.filter(|r| *r > 0) {
            create.insert("start_revision".into(), json!(rev.to_string()));
        }
        let mut lines = self
            .session
            .post_lines(
                "/v3/watch",
                &json!({"create_request": Value::Object(create)}),
            )
            .await?;

        // The first answer is the creation notice, or an error.
        match lines.recv().await {
            Some(Ok(first)) => {
                if let Some(Err(e)) = events_of(&first).into_iter().find(Result::is_err) {
                    return Err(e);
                }
            }
            Some(Err(e)) => return Err(e.into()),
            None => return Err(DbError::new("the server closed the watch before it began")),
        }

        let (tx, rx) = mpsc::channel(BUFFER);
        let (stop_tx, mut stop_rx) = oneshot::channel::<()>();
        tokio::spawn(async move {
            loop {
                let answer = tokio::select! {
                    _ = &mut stop_rx => return,
                    answer = lines.recv() => answer,
                };
                let batch = match answer {
                    Some(Ok(value)) => events_of(&value),
                    Some(Err(e)) => vec![Err(e.into())],
                    None => return,
                };
                for item in batch {
                    let failed = item.is_err();
                    if tx.send(item).await.is_err() || failed {
                        return;
                    }
                }
            }
        });
        Ok(Subscription::new(rx, stop_tx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_type_is_a_put_and_delete_is_a_delete() {
        let answer = json!({"result": {"events": [
            {"kv": {"key": "YQ==", "value": "dg==", "mod_revision": "2"}},
            {"type": "DELETE", "kv": {"key": "YQ==", "mod_revision": "3"}},
        ]}});
        let got: Vec<_> = events_of(&answer).into_iter().map(Result::unwrap).collect();
        assert_eq!(got.len(), 2);
        assert_eq!(
            (
                got[0].topic.as_str(),
                got[0].payload.as_slice(),
                got[0].offset
            ),
            ("a", &b"v"[..], Some(2))
        );
        assert_eq!(got[0].headers, [("type".to_string(), b"PUT".to_vec())]);
        assert_eq!(got[1].headers, [("type".to_string(), b"DELETE".to_vec())]);
        assert_eq!((got[1].payload.len(), got[1].offset), (0, Some(3)));
    }

    #[test]
    fn the_creation_notice_has_no_events_and_a_cancel_is_an_error() {
        assert!(events_of(&json!({"result": {"created": true}})).is_empty());
        let cancelled =
            events_of(&json!({"result": {"canceled": true, "cancel_reason": "compacted"}}));
        assert!(
            cancelled[0]
                .as_ref()
                .unwrap_err()
                .to_string()
                .contains("compacted")
        );
        assert!(events_of(&json!({"error": {"message": "nope"}}))[0].is_err());
    }
}
