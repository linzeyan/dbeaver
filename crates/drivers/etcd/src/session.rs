//! The connection: an HTTP client, the login that made its token, and the request in flight.

use crate::wire;
use dbconn::{DbError, DbResult};
use dbhttp::{Auth, HttpClient, HttpError};
use http::Method;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::task::AbortHandle;

pub struct Session {
    http: Mutex<HttpClient>,
    base: url::Url,
    /// Kept in memory only, to log in again when the server forgets the token.
    login: Option<(String, String)>,
    pub version: String,
    inflight: Mutex<Option<AbortHandle>>,
}

#[derive(Clone)]
pub struct EtcdSource {
    pub(crate) session: Arc<Session>,
}

const TIMEOUT: Duration = Duration::from_secs(60);

/// `Authorization: <token>` from `/v3/auth/authenticate`, as a client.
async fn log_in(base: &url::Url, user: &str, password: &str) -> Result<HttpClient, HttpError> {
    let plain = HttpClient::new(base.clone(), Auth::None, TIMEOUT).map_err(as_http)?;
    let answer = plain
        .json(
            Method::POST,
            "/v3/auth/authenticate",
            Some(&json!({"name": user, "password": password})),
        )
        .await?;
    let token = answer
        .get("token")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| HttpError {
            status: None,
            message: "the server accepted the login but sent no token".into(),
            body: None,
        })?;
    HttpClient::new(base.clone(), Auth::Raw(token.to_string()), TIMEOUT).map_err(as_http)
}

fn as_http(e: DbError) -> HttpError {
    HttpError {
        status: None,
        message: e.to_string(),
        body: None,
    }
}

/// What etcd says when the token it issued has expired or never existed.
fn token_is_stale(error: &HttpError) -> bool {
    error.message.contains("invalid auth token") || error.message.contains("token is out of date")
}

impl EtcdSource {
    /// `etcd://user:pass@host:2379` (`etcds://` for TLS).
    pub async fn connect(url: &str) -> DbResult<Self> {
        let parsed =
            url::Url::parse(url).map_err(|_| DbError::new("that is not an etcd:// address"))?;
        let tls = match parsed.scheme() {
            "etcd" => false,
            "etcds" => true,
            _ => return Err(DbError::new("that is not an etcd:// address")),
        };
        let host = parsed
            .host_str()
            .filter(|h| !h.is_empty())
            .ok_or_else(|| DbError::new("the address names no host"))?;
        let port = parsed.port().unwrap_or(2379);
        let base = url::Url::parse(&format!(
            "{}://{host}:{port}/",
            if tls { "https" } else { "http" }
        ))
        .map_err(|_| DbError::new("the address could not be read as a server"))?;

        let user = dbhttp::percent_decode(parsed.username());
        let login = (!user.is_empty()).then(|| {
            (
                user,
                dbhttp::percent_decode(parsed.password().unwrap_or_default()),
            )
        });
        let http = match &login {
            Some((user, password)) => log_in(&base, user, password).await?,
            None => HttpClient::new(base.clone(), Auth::None, TIMEOUT)?,
        };
        let session = Arc::new(Session {
            http: Mutex::new(http),
            base,
            login,
            version: String::new(),
            inflight: Mutex::new(None),
        });
        let status = session.call("/v3/maintenance/status", json!({})).await?;
        let version = status
            .get("version")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let mut session = Arc::into_inner(session).expect("no other holder yet");
        session.version = version;
        Ok(Self {
            session: Arc::new(session),
        })
    }
}

impl Session {
    fn client(&self) -> HttpClient {
        self.http.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// Logs in again and swaps the client, once a stale token is seen.
    async fn refresh(&self) -> Result<(), HttpError> {
        let Some((user, password)) = &self.login else {
            return Ok(());
        };
        let fresh = log_in(&self.base, user, password).await?;
        *self.http.lock().unwrap_or_else(|p| p.into_inner()) = fresh;
        Ok(())
    }

    /// One POST, retried once after a fresh login if the token had gone stale.
    pub async fn post(&self, path: &str, body: &Value) -> Result<Value, HttpError> {
        match self.client().json(Method::POST, path, Some(body)).await {
            Err(e) if self.login.is_some() && token_is_stale(&e) => {
                self.refresh().await?;
                self.client().json(Method::POST, path, Some(body)).await
            }
            other => other,
        }
    }

    /// The same for a streaming endpoint.
    pub async fn post_lines(
        &self,
        path: &str,
        body: &Value,
    ) -> Result<tokio::sync::mpsc::Receiver<Result<Value, HttpError>>, HttpError> {
        match self.client().json_lines(Method::POST, path, body).await {
            Err(e) if self.login.is_some() && token_is_stale(&e) => {
                self.refresh().await?;
                self.client().json_lines(Method::POST, path, body).await
            }
            other => other,
        }
    }

    /// One request, run as its own task so that `cancel` has a handle to abort.
    pub async fn call(self: &Arc<Self>, path: &str, body: Value) -> DbResult<Value> {
        let this = self.clone();
        let path = path.to_string();
        let task = tokio::spawn(async move { this.post(&path, &body).await });
        *self.inflight.lock().unwrap_or_else(|p| p.into_inner()) = Some(task.abort_handle());
        let out = task.await;
        self.inflight
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        match out {
            Ok(result) => result.map_err(DbError::from),
            Err(join) if join.is_cancelled() => {
                Err(DbError::new("the request was cancelled").as_cancelled(true))
            }
            Err(join) => Err(DbError::new(format!("the request task failed: {join}"))),
        }
    }

    /// Best effort: abort whatever request is in flight. Dropping it closes its connection.
    pub fn cancel(&self) {
        if let Some(handle) = self
            .inflight
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            handle.abort();
        }
    }

    /// A range request: `[key, range_end)` (a single key when `range_end` is `None`).
    pub async fn range(
        self: &Arc<Self>,
        key: &[u8],
        range_end: Option<&[u8]>,
        limit: Option<u64>,
        revision: i64,
        keys_only: bool,
    ) -> DbResult<Page> {
        let mut body = serde_json::Map::new();
        body.insert("key".into(), json!(wire::enc(key)));
        if let Some(end) = range_end {
            body.insert("range_end".into(), json!(wire::enc(end)));
        }
        if let Some(limit) = limit {
            body.insert("limit".into(), json!(limit.to_string()));
        }
        if revision > 0 {
            body.insert("revision".into(), json!(revision.to_string()));
        }
        if keys_only {
            body.insert("keys_only".into(), json!(true));
        }
        body.insert("sort_order".into(), json!("ASCEND"));
        body.insert("sort_target".into(), json!("KEY"));
        let response = self.call("/v3/kv/range", Value::Object(body)).await?;
        let kvs = response
            .get("kvs")
            .and_then(Value::as_array)
            .map(|a| a.iter().map(wire::parse_kv).collect::<DbResult<Vec<_>>>())
            .transpose()?
            .unwrap_or_default();
        Ok(Page {
            kvs,
            more: response
                .get("more")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            revision: wire::header_revision(&response),
        })
    }
}

pub struct Page {
    pub kvs: Vec<wire::Kv>,
    pub more: bool,
    pub revision: i64,
}
