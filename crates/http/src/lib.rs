//! A minimal JSON-over-HTTP client, shared by the drivers whose database is an HTTP API
//! (Elasticsearch, and ETCD's gateway).
//!
//! Pure Rust with rustls on the `ring` provider, like the rest of this workspace: nothing
//! here links OpenSSL or aws-lc. A request's URL is never put in an error, because the
//! base URL may carry credentials.

use base64::Engine as _;
use bytes::Bytes;
use http::{HeaderValue, Method, header};
use http_body_util::{BodyExt, Full};
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::client::legacy::{Client, connect::HttpConnector};
use hyper_util::rt::TokioExecutor;
use std::time::Duration;
use tokio::sync::mpsc;

type Conn = HttpsConnector<HttpConnector>;

/// How requests identify themselves.
#[derive(Debug, Clone)]
pub enum Auth {
    None,
    Basic {
        user: String,
        password: String,
    },
    Bearer(String),
    /// Elasticsearch's `Authorization: ApiKey <value>`.
    ApiKey(String),
    /// The header value exactly as given, with no scheme word in front: etcd's
    /// `Authorization: <token>` from `/v3/auth/authenticate`.
    Raw(String),
}

impl Auth {
    fn header(&self) -> Option<String> {
        match self {
            Auth::None => None,
            Auth::Basic { user, password } => Some(format!(
                "Basic {}",
                base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}"))
            )),
            Auth::Bearer(token) => Some(format!("Bearer {token}")),
            Auth::ApiKey(key) => Some(format!("ApiKey {key}")),
            Auth::Raw(value) => Some(value.clone()),
        }
    }
}

/// What went wrong with a request. Never carries the URL.
#[derive(Debug, Clone)]
pub struct HttpError {
    /// The response status, when a response arrived.
    pub status: Option<u16>,
    pub message: String,
    /// The response body when it parsed as JSON (servers explain themselves there).
    pub body: Option<serde_json::Value>,
}

impl std::fmt::Display for HttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for HttpError {}

impl From<HttpError> for dbconn::DbError {
    fn from(error: HttpError) -> Self {
        dbconn::DbError::new(error.message)
    }
}

impl HttpError {
    fn transport(message: impl Into<String>) -> Self {
        Self {
            status: None,
            message: message.into(),
            body: None,
        }
    }
}

#[derive(Clone)]
pub struct HttpClient {
    client: Client<Conn, Full<Bytes>>,
    base: url::Url,
    authorization: Option<HeaderValue>,
    timeout: Duration,
}

impl HttpClient {
    /// `base` is the server's root, e.g. `http://127.0.0.1:9200/`. Any userinfo in it is
    /// used as Basic auth when `auth` is `Auth::None`, and is never sent in a URL.
    pub fn new(mut base: url::Url, auth: Auth, timeout: Duration) -> Result<Self, dbconn::DbError> {
        if !matches!(base.scheme(), "http" | "https") {
            return Err(dbconn::DbError::new(
                "the server address must be http or https",
            ));
        }
        let auth = match auth {
            Auth::None if !base.username().is_empty() => Auth::Basic {
                user: percent_decode(base.username()),
                password: percent_decode(base.password().unwrap_or_default()),
            },
            other => other,
        };
        let _ = base.set_username("");
        let _ = base.set_password(None);
        base.set_query(None);
        base.set_fragment(None);

        let authorization = auth
            .header()
            .map(|h| HeaderValue::from_str(&h))
            .transpose()
            .map_err(|_| {
                dbconn::DbError::new("the credentials contain characters a header cannot carry")
            })?
            .map(|mut v| {
                v.set_sensitive(true);
                v
            });
        let connector = HttpsConnectorBuilder::new()
            .with_webpki_roots()
            .https_or_http()
            .enable_http1()
            .build();
        let client = Client::builder(TokioExecutor::new()).build(connector);
        Ok(Self {
            client,
            base,
            authorization,
            timeout,
        })
    }

    fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<&serde_json::Value>,
    ) -> Result<http::Request<Full<Bytes>>, HttpError> {
        let mut uri = self.base.clone();
        // `path` may carry a query string; the base path is kept as a prefix.
        let (p, q) = path
            .split_once('?')
            .map_or((path, None), |(p, q)| (p, Some(q)));
        let joined = format!(
            "{}/{}",
            uri.path().trim_end_matches('/'),
            p.trim_start_matches('/')
        );
        uri.set_path(&joined);
        uri.set_query(q);
        let mut builder = http::Request::builder()
            .method(method)
            .uri(uri.as_str())
            .header(header::ACCEPT, "application/json");
        if let Some(auth) = &self.authorization {
            builder = builder.header(header::AUTHORIZATION, auth.clone());
        }
        let bytes = match body {
            Some(value) => {
                builder = builder.header(header::CONTENT_TYPE, "application/json");
                Bytes::from(
                    serde_json::to_vec(value).map_err(|e| HttpError::transport(e.to_string()))?,
                )
            }
            None => Bytes::new(),
        };
        builder
            .body(Full::new(bytes))
            .map_err(|_| HttpError::transport("the request path is not valid"))
    }

    /// One request, one JSON answer. An empty 2xx body is `Null`.
    pub async fn json(
        &self,
        method: Method,
        path: &str,
        body: Option<&serde_json::Value>,
    ) -> Result<serde_json::Value, HttpError> {
        let request = self.request(method, path, body)?;
        let work = async {
            let response = self
                .client
                .request(request)
                .await
                .map_err(|e| HttpError::transport(describe(&e)))?;
            let status = response.status();
            let bytes = response
                .into_body()
                .collect()
                .await
                .map_err(|e| HttpError::transport(format!("reading the response failed: {e}")))?
                .to_bytes();
            let parsed = serde_json::from_slice::<serde_json::Value>(&bytes).ok();
            if !status.is_success() {
                return Err(HttpError {
                    status: Some(status.as_u16()),
                    message: error_message(status.as_u16(), parsed.as_ref(), &bytes),
                    body: parsed,
                });
            }
            if bytes.iter().all(u8::is_ascii_whitespace) {
                return Ok(serde_json::Value::Null);
            }
            parsed.ok_or_else(|| HttpError {
                status: Some(status.as_u16()),
                message: "the server answered with something that is not JSON".into(),
                body: None,
            })
        };
        tokio::time::timeout(self.timeout, work)
            .await
            .map_err(|_| HttpError::transport("the server did not answer in time"))?
    }

    /// A streaming endpoint: each newline-delimited JSON object is sent as it completes.
    /// The timeout bounds the wait for the response head, not the stream's life.
    pub async fn json_lines(
        &self,
        method: Method,
        path: &str,
        body: &serde_json::Value,
    ) -> Result<mpsc::Receiver<Result<serde_json::Value, HttpError>>, HttpError> {
        let request = self.request(method, path, Some(body))?;
        let response = tokio::time::timeout(self.timeout, self.client.request(request))
            .await
            .map_err(|_| HttpError::transport("the server did not answer in time"))?
            .map_err(|e| HttpError::transport(describe(&e)))?;
        let status = response.status();
        let mut incoming = response.into_body();
        if !status.is_success() {
            let bytes = incoming
                .collect()
                .await
                .map(|c| c.to_bytes())
                .unwrap_or_default();
            let parsed = serde_json::from_slice::<serde_json::Value>(&bytes).ok();
            return Err(HttpError {
                status: Some(status.as_u16()),
                message: error_message(status.as_u16(), parsed.as_ref(), &bytes),
                body: parsed,
            });
        }
        let (tx, rx) = mpsc::channel(64);
        tokio::spawn(async move {
            let mut pending: Vec<u8> = Vec::new();
            loop {
                // A receiver that has gone is noticed at once, not at the next line: a
                // watch that is stopped on a quiet key would otherwise hold its
                // connection open until something happened.
                let frame = tokio::select! {
                    _ = tx.closed() => return,
                    frame = incoming.frame() => frame,
                };
                match frame {
                    None => break,
                    Some(Err(e)) => {
                        let _ = tx
                            .send(Err(HttpError::transport(format!("the stream broke: {e}"))))
                            .await;
                        return;
                    }
                    Some(Ok(frame)) => {
                        let Ok(data) = frame.into_data() else {
                            continue;
                        };
                        pending.extend_from_slice(&data);
                        while let Some(end) = pending.iter().position(|b| *b == b'\n') {
                            let line: Vec<u8> = pending.drain(..=end).collect();
                            if !send_line(&tx, &line).await {
                                return;
                            }
                        }
                    }
                }
            }
            if !pending.is_empty() {
                send_line(&tx, &pending).await;
            }
        });
        Ok(rx)
    }
}

/// Parses one line and sends it; `false` when the receiver has gone.
async fn send_line(tx: &mpsc::Sender<Result<serde_json::Value, HttpError>>, line: &[u8]) -> bool {
    if line.iter().all(u8::is_ascii_whitespace) {
        return true;
    }
    let item = serde_json::from_slice(line)
        .map_err(|_| HttpError::transport("the stream carried a line that is not JSON"));
    tx.send(item).await.is_ok()
}

pub fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(v) = u8::from_str_radix(&text[i + 1..i + 3], 16)
        {
            out.push(v);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A transport error without the URL (hyper's own `Display` stays on the cause chain,
/// not on the request).
fn describe(error: &hyper_util::client::legacy::Error) -> String {
    use std::error::Error;
    if error.is_connect() {
        let cause = error.source().map(|s| s.to_string()).unwrap_or_default();
        return format!("could not connect to the server: {cause}");
    }
    format!("the request failed: {error}")
}

/// Elasticsearch puts its reason at `error.reason`; ETCD at `message`/`error`.
fn error_message(status: u16, body: Option<&serde_json::Value>, raw: &[u8]) -> String {
    let reason = body.and_then(|b| {
        b.pointer("/error/reason")
            .or_else(|| b.pointer("/error/root_cause/0/reason"))
            .or_else(|| b.get("message"))
            .or_else(|| b.get("error"))
            .and_then(|v| v.as_str().map(str::to_owned))
    });
    match reason {
        Some(reason) => format!("HTTP {status}: {reason}"),
        None => {
            let text = String::from_utf8_lossy(raw);
            let text = text.trim();
            if text.is_empty() {
                format!("HTTP {status}")
            } else {
                format!(
                    "HTTP {status}: {}",
                    text.chars().take(300).collect::<String>()
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::BodyExt;
    use hyper::service::service_fn;
    use hyper_util::rt::TokioIo;
    use serde_json::json;
    use std::convert::Infallible;
    use tokio::io::AsyncWriteExt;
    use tokio::net::TcpListener;

    /// Serves `handler` on a free local port for as long as the test runs.
    async fn serve<F, Fut>(handler: F) -> url::Url
    where
        F: Fn(http::Request<hyper::body::Incoming>) -> Fut + Clone + Send + 'static,
        Fut: std::future::Future<Output = http::Response<Full<Bytes>>> + Send + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let handler = handler.clone();
                tokio::spawn(async move {
                    let service = service_fn(move |r| {
                        let handler = handler.clone();
                        async move { Ok::<_, Infallible>(handler(r).await) }
                    });
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(TokioIo::new(stream), service)
                        .await;
                });
            }
        });
        url::Url::parse(&format!("http://{addr}/")).unwrap()
    }

    fn client(base: url::Url, auth: Auth) -> HttpClient {
        HttpClient::new(base, auth, Duration::from_secs(5)).unwrap()
    }

    #[tokio::test]
    async fn get_and_post_carry_json_and_credentials() {
        let base = serve(|request| async move {
            let auth = request
                .headers()
                .get("authorization")
                .map(|v| v.to_str().unwrap().to_owned());
            let method = request.method().to_string();
            let target = request.uri().path_and_query().unwrap().to_string();
            let body = request.into_body().collect().await.unwrap().to_bytes();
            let echoed: serde_json::Value =
                serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null);
            let answer = json!({"method": method, "target": target, "auth": auth, "body": echoed});
            http::Response::new(Full::new(Bytes::from(answer.to_string())))
        })
        .await;

        let c = client(
            base.clone(),
            Auth::Basic {
                user: "u".into(),
                password: "p".into(),
            },
        );
        let got = c.json(Method::GET, "/a/b?x=1", None).await.unwrap();
        assert_eq!(got["method"], "GET");
        assert_eq!(got["target"], "/a/b?x=1");
        assert_eq!(got["auth"], "Basic dTpw");

        let posted = c
            .json(Method::POST, "_search", Some(&json!({"q": [1, 2]})))
            .await
            .unwrap();
        assert_eq!(posted["method"], "POST");
        assert_eq!(posted["body"], json!({"q": [1, 2]}));

        let key = client(base, Auth::ApiKey("abc".into()));
        assert_eq!(
            key.json(Method::GET, "/", None).await.unwrap()["auth"],
            "ApiKey abc"
        );
    }

    #[tokio::test]
    async fn a_non_success_status_is_an_error_with_status_and_body() {
        let base = serve(|_| async {
            let mut r = http::Response::new(Full::new(Bytes::from(
                json!({"error": {"reason": "no such index"}}).to_string(),
            )));
            *r.status_mut() = http::StatusCode::NOT_FOUND;
            r
        })
        .await;
        let error = client(base, Auth::None)
            .json(Method::GET, "/missing", None)
            .await
            .unwrap_err();
        assert_eq!(error.status, Some(404));
        assert_eq!(error.message, "HTTP 404: no such index");
        assert_eq!(error.body.unwrap()["error"]["reason"], "no such index");
    }

    #[tokio::test]
    async fn an_error_never_names_the_credentials_in_the_url() {
        // Nothing listens on port 1.
        let base = url::Url::parse("http://user:secret@127.0.0.1:1/").unwrap();
        let error = client(base, Auth::None)
            .json(Method::GET, "/", None)
            .await
            .unwrap_err();
        let text = dbconn::DbError::from(error).to_string();
        assert!(!text.contains("secret"), "{text}");
    }

    #[tokio::test]
    async fn userinfo_in_the_base_url_becomes_basic_auth() {
        let base = serve(|request| async move {
            let auth = request
                .headers()
                .get("authorization")
                .map(|v| v.to_str().unwrap().to_owned());
            http::Response::new(Full::new(Bytes::from(json!({"auth": auth}).to_string())))
        })
        .await;
        let mut with = base.clone();
        with.set_username("u").unwrap();
        with.set_password(Some("p%40")).unwrap();
        let got = client(with, Auth::None)
            .json(Method::GET, "/", None)
            .await
            .unwrap();
        // "u:p@" in base64
        assert_eq!(got["auth"], "Basic dTpwQA==");
    }

    /// Writes raw chunked HTTP so the split points are ours: one JSON object is cut in
    /// the middle, and two objects share a chunk.
    #[tokio::test]
    async fn json_lines_reassembles_objects_split_across_chunks() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            // Read the request head and body loosely.
            let mut buf = vec![0u8; 4096];
            let _ = tokio::io::AsyncReadExt::read(&mut s, &mut buf).await;
            s.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ntransfer-encoding: chunked\r\n\r\n")
                .await
                .unwrap();
            for part in ["{\"a\":", "1}\n{\"b\":2}\n{\"c\"", ":3}"] {
                s.write_all(format!("{:x}\r\n{part}\r\n", part.len()).as_bytes())
                    .await
                    .unwrap();
                s.flush().await.unwrap();
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            s.write_all(b"0\r\n\r\n").await.unwrap();
        });
        let base = url::Url::parse(&format!("http://{addr}/")).unwrap();
        let mut rx = client(base, Auth::None)
            .json_lines(Method::POST, "/watch", &json!({}))
            .await
            .unwrap();
        let mut seen = Vec::new();
        while let Some(item) = rx.recv().await {
            seen.push(item.unwrap());
        }
        assert_eq!(
            seen,
            vec![json!({"a": 1}), json!({"b": 2}), json!({"c": 3})]
        );
    }
}
