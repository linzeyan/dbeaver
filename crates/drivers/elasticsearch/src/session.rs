//! The connection: an HTTP client, what the server said it was, and the request in flight.

use crate::shape::{Field, flatten_mappings};
use dbconn::{DbError, DbResult};
use dbhttp::{Auth, HttpClient};
use http::Method;
use serde_json::Value;
use std::sync::Mutex;
use std::time::Duration;
use tokio::task::AbortHandle;

/// A failed call, keeping the status for callers that treat a 404 as an answer.
pub struct Fail {
    pub status: Option<u16>,
    pub error: DbError,
}

impl From<Fail> for DbError {
    fn from(f: Fail) -> Self {
        f.error
    }
}

pub struct Session {
    http: HttpClient,
    pub product: String,
    pub version: String,
    /// Whether `_pit` + `_shard_doc` can be used (Elasticsearch ≥ 7.12).
    pub pit: bool,
    inflight: Mutex<Option<AbortHandle>>,
}

pub struct ElasticSource {
    pub(crate) session: std::sync::Arc<Session>,
}

impl ElasticSource {
    /// `elasticsearch://user:pass@host:9200/` (or `elasticsearchs://` for TLS), with
    /// `?api_key=` for an API key instead of a password.
    pub async fn connect(url: &str) -> DbResult<Self> {
        let parsed = url::Url::parse(url)
            .map_err(|_| DbError::new("that is not an elasticsearch:// address"))?;
        let tls = match parsed.scheme() {
            "elasticsearch" => false,
            "elasticsearchs" => true,
            _ => return Err(DbError::new("that is not an elasticsearch:// address")),
        };
        let host = parsed
            .host_str()
            .filter(|h| !h.is_empty())
            .ok_or_else(|| DbError::new("the address names no host"))?;
        let port = parsed.port().unwrap_or(9200);
        let api_key = parsed
            .query_pairs()
            .find(|(k, _)| k == "api_key")
            .map(|(_, v)| v.into_owned())
            .filter(|v| !v.is_empty());

        let (auth, userinfo) = match api_key {
            Some(key) => (Auth::ApiKey(key), String::new()),
            None if !parsed.username().is_empty() => {
                // Still percent-encoded, which is what the client decodes.
                let mut s = parsed.username().to_string();
                if let Some(p) = parsed.password() {
                    s.push(':');
                    s.push_str(p);
                }
                s.push('@');
                (Auth::None, s)
            }
            None => (Auth::None, String::new()),
        };
        let base = format!(
            "{}://{userinfo}{host}:{port}/",
            if tls { "https" } else { "http" }
        );
        let base = url::Url::parse(&base)
            .map_err(|_| DbError::new("the address could not be read as a server"))?;
        let http = HttpClient::new(base, auth, Duration::from_secs(60))?;

        let root = http.json(Method::GET, "/", None).await?;
        let number = root
            .pointer("/version/number")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let opensearch = root
            .pointer("/version/distribution")
            .and_then(Value::as_str)
            == Some("opensearch");
        Ok(Self {
            session: std::sync::Arc::new(Session {
                http,
                product: if opensearch {
                    "OpenSearch"
                } else {
                    "Elasticsearch"
                }
                .into(),
                pit: !opensearch && supports_pit(&number),
                version: number,
                inflight: Mutex::new(None),
            }),
        })
    }
}

/// Elasticsearch ≥ 7.12: `_shard_doc` as a PIT tiebreaker arrived there.
pub fn supports_pit(version: &str) -> bool {
    let mut parts = version.split('.').map(|p| p.parse::<u32>().ok());
    match (parts.next().flatten(), parts.next().flatten()) {
        (Some(major), Some(minor)) => major > 7 || (major == 7 && minor >= 12),
        _ => false,
    }
}

impl Session {
    /// One request, run as its own task so that `cancel` has a handle to abort. Dropping the
    /// request closes its connection, which is what asks the server to stop a search.
    pub async fn call(
        &self,
        method: Method,
        path: String,
        body: Option<Value>,
    ) -> Result<Value, Fail> {
        let http = self.http.clone();
        let task = tokio::spawn(async move { http.json(method, &path, body.as_ref()).await });
        *self.inflight.lock().unwrap() = Some(task.abort_handle());
        let out = task.await;
        self.inflight.lock().unwrap().take();
        match out {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(e)) => Err(Fail {
                status: e.status,
                error: e.into(),
            }),
            Err(join) if join.is_cancelled() => Err(Fail {
                status: None,
                error: DbError::new("the request was cancelled").as_cancelled(true),
            }),
            Err(join) => Err(Fail {
                status: None,
                error: DbError::new(format!("the request task failed: {join}")),
            }),
        }
    }

    /// Best effort: abort whatever request is in flight. No task id is kept — the endpoints
    /// used here answer synchronously, so there is none to cancel through `_tasks`.
    pub fn cancel(&self) {
        if let Some(handle) = self.inflight.lock().unwrap().take() {
            handle.abort();
        }
    }

    /// The flattened mapping of `index` (a name, alias or pattern; empty means every index).
    pub async fn mapping(&self, index: &str) -> Result<Vec<Field>, Fail> {
        let target = if index.is_empty() { "*" } else { index };
        let response = self
            .call(Method::GET, format!("/{target}/_mapping"), None)
            .await?;
        Ok(flatten_mappings(&response))
    }
}

#[cfg(test)]
mod tests {
    use super::supports_pit;

    #[test]
    fn pit_needs_seven_twelve() {
        assert!(supports_pit("8.15.0"));
        assert!(supports_pit("7.12.0"));
        assert!(!supports_pit("7.11.2"));
        assert!(!supports_pit("6.8.0"));
        assert!(!supports_pit(""));
    }
}
