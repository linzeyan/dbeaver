//! The built-in, read-only MCP server (Phase 19). Port of the Swift `MCPServer` and friends.
//!
//! Streamable HTTP, `POST /mcp` with plain JSON answers (no SSE), `DELETE /mcp` to end the
//! session, `GET /health` with no token. Bound to `127.0.0.1` only. The bearer token is minted
//! every time the server starts and lives in memory alone: it is shown in Settings ▸ MCP and is
//! never written to disk.
//!
//! The walls, in order: route → Origin → token → session. See [`http::walls`].

pub mod guard;
pub mod http;
pub mod protocol;
pub mod tools;

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use http_body_util::{BodyExt, Full, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::service::service_fn;
use hyper::{Request, Response};
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::net::TcpListener;
use tokio::task::{AbortHandle, JoinSet};

use http::{Reply, Verdict};
pub use tools::{ConnectionSource, FileSource, Tools};

/// Sixteen MiB, far above any real MCP body; past it the sender is not an MCP client.
const BODY_LIMIT: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct McpConfig {
    /// 0 asks the system for a free port (tests); the handle says which.
    pub port: u16,
    pub row_cap: usize,
    pub version: String,
}

/// A running server. Dropping it stops it, as [`McpHandle::stop`] does.
pub struct McpHandle {
    pub port: u16,
    pub token: String,
    task: AbortHandle,
}

impl McpHandle {
    pub fn stop(self) {
        // Drop does the work.
    }
}

impl Drop for McpHandle {
    fn drop(&mut self) {
        // Aborting the accept task drops its `JoinSet`, which aborts every connection with it.
        self.task.abort();
    }
}

pub struct McpServer;

impl McpServer {
    pub async fn start(
        cfg: McpConfig,
        source: Arc<dyn ConnectionSource>,
    ) -> Result<McpHandle, String> {
        let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], cfg.port)))
            .await
            .map_err(|e| format!("could not listen on 127.0.0.1:{}: {e}", cfg.port))?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        let token = mint_token()?;
        let shared = Arc::new(Shared {
            token: token.clone(),
            tools: Tools::new(source),
            row_cap: cfg.row_cap.max(1),
            version: cfg.version,
            session: Mutex::new(None),
        });
        let task = dbengine::runtime().spawn(accept_loop(listener, shared));
        Ok(McpHandle {
            port,
            token,
            task: task.abort_handle(),
        })
    }
}

/// Starts the server the way the app does: the connection store under `dir`, the port and row
/// cap from `settings`. Blocks only for the bind. Call from a thread that is not a runtime worker.
pub fn start_from_settings(
    dir: &std::path::Path,
    settings: &crate::store::settings::Settings,
) -> Result<McpHandle, String> {
    let source = Arc::new(FileSource {
        dir: dir.to_path_buf(),
    });
    let cfg = McpConfig {
        port: settings.mcp_port,
        row_cap: settings.mcp_row_cap as usize,
        version: env!("CARGO_PKG_VERSION").to_owned(),
    };
    // A server just stopped is released by its aborted task a moment later; a restart on the
    // same port (a row-cap change) may meet it still bound, so a refused bind is retried.
    let mut last = String::new();
    for _ in 0..20 {
        match dbengine::runtime().block_on(McpServer::start(cfg.clone(), source.clone())) {
            Ok(handle) => return Ok(handle),
            Err(e) => last = e,
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Err(last)
}

/// `dbclient --mcp-probe <port>`: MCP forced on, no window. Prints `mcp: token <hex>` and
/// `mcp: listening <port>` on stdout (the smoke script reads the first), then runs until killed.
pub fn probe(port: u16) -> Result<std::convert::Infallible, String> {
    use std::io::Write;
    let dir = crate::store::paths::config_dir();
    let mut settings = crate::store::settings::load(&dir);
    settings.mcp_enabled = true;
    settings.mcp_port = port;
    let handle = start_from_settings(&dir, &settings)?;
    println!("mcp: token {}", handle.token);
    println!("mcp: listening {}", handle.port);
    let _ = std::io::stdout().flush();
    loop {
        std::thread::park();
    }
}

/// 32 random bytes as hex, minted per start.
pub fn mint_token() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| format!("the system gave no random bytes: {e}"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

struct Shared {
    token: String,
    tools: Tools,
    row_cap: usize,
    version: String,
    /// The one live MCP session id, `None` before the first `initialize`. One rather than
    /// many: it exists so a client that restarted mid-conversation gets a 404 and initializes
    /// again, instead of resuming into assumptions the server never made.
    session: Mutex<Option<String>>,
}

async fn accept_loop(listener: TcpListener, shared: Arc<Shared>) {
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let Ok((stream, _)) = accepted else { continue };
                let shared = shared.clone();
                connections.spawn(async move {
                    let service = service_fn(move |request| {
                        let shared = shared.clone();
                        async move { Ok::<_, Infallible>(serve(request, &shared).await) }
                    });
                    let _ = hyper::server::conn::http1::Builder::new()
                        .timer(TokioTimer::new())
                        .header_read_timeout(Duration::from_secs(10))
                        .keep_alive(false)
                        .serve_connection(TokioIo::new(stream), service)
                        .await;
                });
            }
            // Reap finished connections so the set does not grow for the server's life.
            Some(_) = connections.join_next(), if !connections.is_empty() => {}
        }
    }
}

/// A request as the rules see it: nothing of hyper left in it.
pub struct Inbound {
    pub method: String,
    pub path: String,
    pub origin: Option<String>,
    pub authorization: Option<String>,
    pub session: Option<String>,
    pub body: Vec<u8>,
}

async fn serve(request: Request<Incoming>, shared: &Shared) -> Response<Full<Bytes>> {
    let (parts, body) = request.into_parts();
    let header = |name: &str| {
        parts
            .headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
    };
    let (method, path) = (
        parts.method.as_str().to_owned(),
        parts.uri.path().to_owned(),
    );
    // Read the body only for a route that wants one, after the cheap walls have been passed,
    // so a refused caller cannot make the server buffer sixteen MiB.
    let wants_body = http::route(&method, &path) == http::Route::Mcp
        && matches!(
            http::walls(
                &method,
                &path,
                header("origin").as_deref(),
                header("authorization").as_deref(),
                &shared.token
            ),
            Verdict::Mcp
        );
    let bytes = if wants_body {
        match Limited::new(body, BODY_LIMIT).collect().await {
            Ok(collected) => collected.to_bytes().to_vec(),
            Err(_) => return into_response(Reply::bare(413)),
        }
    } else {
        Vec::new()
    };
    let reply = respond(
        Inbound {
            method,
            path,
            origin: header("origin"),
            authorization: header("authorization"),
            session: header("mcp-session-id"),
            body: bytes,
        },
        shared,
    )
    .await;
    into_response(reply)
}

fn into_response(reply: Reply) -> Response<Full<Bytes>> {
    let mut builder = Response::builder().status(reply.status);
    for (name, value) in &reply.headers {
        builder = builder.header(*name, value);
    }
    builder
        .body(Full::new(Bytes::from(reply.body)))
        .unwrap_or_else(|_| Response::new(Full::new(Bytes::new())))
}

/// Answers one request. The order of the walls is the contract; see the module docs.
async fn respond(request: Inbound, shared: &Shared) -> Reply {
    let verdict = http::walls(
        &request.method,
        &request.path,
        request.origin.as_deref(),
        request.authorization.as_deref(),
        &shared.token,
    );
    match verdict {
        Verdict::Reply(reply) => reply,
        Verdict::EndSession => {
            *shared.session.lock().unwrap_or_else(|e| e.into_inner()) = None;
            Reply::bare(200)
        }
        Verdict::Mcp => answer(request, shared).await,
    }
}

async fn answer(request: Inbound, shared: &Shared) -> Reply {
    let is_initialize = serde_json::from_slice::<serde_json::Value>(&request.body)
        .ok()
        .and_then(|v| v.get("method").and_then(|m| m.as_str().map(str::to_owned)))
        .is_some_and(|m| m == "initialize");

    // initialize starts a session, everything else must name it. 404 and not 400, because 404
    // is what the protocol tells a client to re-initialize on.
    let current = {
        let mut slot = shared.session.lock().unwrap_or_else(|e| e.into_inner());
        if is_initialize {
            match mint_token() {
                Ok(id) => *slot = Some(id),
                Err(_) => return Reply::bare(500),
            }
        } else if slot.is_none() || request.session != *slot {
            return Reply::bare(404);
        }
        slot.clone()
    };

    let Some(value) = protocol::handle(
        &request.body,
        &shared.tools,
        shared.row_cap,
        &shared.version,
    )
    .await
    else {
        // A notification: accepted, no body to answer with.
        return Reply::bare(202);
    };
    let mut reply = Reply::bare(200);
    reply
        .headers
        .push(("Content-Type", "application/json".into()));
    if let Some(id) = current {
        reply.headers.push(("Mcp-Session-Id", id));
    }
    reply.body = serde_json::to_vec(&value).unwrap_or_default();
    reply
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::connections::SavedConnection;
    use std::io::{Read, Write};

    struct Fixed(Vec<SavedConnection>);
    impl ConnectionSource for Fixed {
        fn exposed(&self) -> Vec<SavedConnection> {
            self.0.clone()
        }
    }

    fn sqlite(name: &str, path: &std::path::Path, production: bool) -> SavedConnection {
        SavedConnection {
            id: uuid::Uuid::new_v4(),
            name: name.into(),
            scheme: "sqlite".into(),
            path: path.to_string_lossy().into_owned(),
            exposed_to_mcp: true,
            production,
            ..SavedConnection::default()
        }
    }

    /// A SQLite file with `widgets` (3 rows), made through the driver the server uses.
    fn fixture(dir: &std::path::Path) -> std::path::PathBuf {
        let path = dir.join("m.db");
        std::fs::write(&path, b"").unwrap();
        dbengine::runtime().block_on(async {
            let entry = sqlite("seed", &path, false);
            let request = super::tools::request_for(&entry).await.unwrap();
            let conn = dbengine::Connection::open(request).await.unwrap();
            for sql in [
                "CREATE TABLE widgets (id integer primary key, name text not null, price real)",
                "INSERT INTO widgets (name, price) VALUES ('bolt', 1.5), ('nut', 0.25), ('gasket', NULL)",
            ] {
                let mut s = conn.driver().query(sql, 10).await.unwrap();
                while s.next_batch().await.unwrap().is_some() {}
            }
        });
        path
    }

    fn start(connections: Vec<SavedConnection>, row_cap: usize) -> McpHandle {
        dbengine::runtime()
            .block_on(McpServer::start(
                McpConfig {
                    port: 0,
                    row_cap,
                    version: "test".into(),
                },
                Arc::new(Fixed(connections)),
            ))
            .unwrap()
    }

    /// One raw HTTP/1.1 exchange: (status, headers, body).
    fn exchange(
        port: u16,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> (u16, String, String) {
        let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(20)))
            .unwrap();
        let mut request =
            format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n");
        for (n, v) in headers {
            request += &format!("{n}: {v}\r\n");
        }
        request += &format!("Content-Length: {}\r\n\r\n{body}", body.len());
        stream.write_all(request.as_bytes()).unwrap();
        let mut raw = String::new();
        stream.read_to_string(&mut raw).unwrap();
        let (head, body) = raw.split_once("\r\n\r\n").unwrap_or((&raw, ""));
        let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
        (status, head.to_owned(), body.to_owned())
    }

    fn session_of(head: &str) -> String {
        head.lines()
            .find_map(|l| {
                let (n, v) = l.split_once(':')?;
                n.eq_ignore_ascii_case("mcp-session-id")
                    .then(|| v.trim().to_owned())
            })
            .expect("a session id")
    }

    /// Initializes and returns the headers to send with every later call.
    fn open_session(h: &McpHandle) -> (String, String) {
        let auth = format!("Bearer {}", h.token);
        let (status, head, _) = exchange(
            h.port,
            "POST",
            "/mcp",
            &[("Authorization", &auth)],
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
        );
        assert_eq!(status, 200);
        (auth, session_of(&head))
    }

    fn call(
        h: &McpHandle,
        auth: &str,
        sid: &str,
        name: &str,
        args: serde_json::Value,
    ) -> serde_json::Value {
        let body = serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":name,"arguments":args}});
        let (status, _, text) = exchange(
            h.port,
            "POST",
            "/mcp",
            &[("Authorization", auth), ("Mcp-Session-Id", sid)],
            &body.to_string(),
        );
        assert_eq!(status, 200, "{text}");
        let reply: serde_json::Value = serde_json::from_str(&text).unwrap();
        reply["result"].clone()
    }

    fn payload(result: &serde_json::Value) -> serde_json::Value {
        assert_eq!(result["isError"], false, "{result}");
        serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
    }

    #[test]
    fn the_walls_stand_in_their_fixed_order() {
        let h = start(vec![], 10);
        let (p, auth) = (h.port, format!("Bearer {}", h.token));
        let init = r#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#;
        let list = r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#;
        let status =
            |m: &str, path: &str, hs: &[(&str, &str)], b: &str| exchange(p, m, path, hs, b).0;

        // Route first: an unknown path is 404 and a wrong method 405 with Allow, token or not.
        assert_eq!(status("GET", "/nope", &[], ""), 404);
        let (code, head, _) = exchange(p, "GET", "/mcp", &[], "");
        assert_eq!(code, 405);
        assert!(
            head.to_lowercase().contains("allow: post, delete"),
            "{head}"
        );
        let (code, head, _) = exchange(p, "POST", "/health", &[], "");
        assert_eq!(code, 405);
        assert!(head.to_lowercase().contains("allow: get"), "{head}");
        // Health needs no token and says `running`.
        let (code, _, body) = exchange(p, "GET", "/health", &[], "");
        assert_eq!((code, body.as_str()), (200, "running"));
        // Origin before token: a foreign origin with no token is 403, not 401.
        assert_eq!(
            status(
                "POST",
                "/mcp",
                &[("Origin", "https://127.0.0.1.evil.example")],
                init
            ),
            403
        );
        assert_eq!(status("POST", "/mcp", &[("Origin", "null")], init), 403);
        // Token before session: no token and no session is 401, and says Bearer.
        let (code, head, _) = exchange(p, "POST", "/mcp", &[], list);
        assert_eq!(code, 401);
        assert!(
            head.to_lowercase().contains("www-authenticate: bearer"),
            "{head}"
        );
        assert_eq!(
            status("POST", "/mcp", &[("Authorization", "Bearer wrong")], list),
            401
        );
        assert_eq!(status("DELETE", "/mcp", &[], ""), 401);
        // Session last: a good token naming no session is 404.
        assert_eq!(
            status("POST", "/mcp", &[("Authorization", &auth)], list),
            404
        );
        assert_eq!(
            status(
                "POST",
                "/mcp",
                &[("Authorization", &auth), ("Mcp-Session-Id", "x")],
                list
            ),
            404
        );
        // A loopback origin is fine.
        assert_eq!(
            status(
                "POST",
                "/mcp",
                &[
                    ("Authorization", &auth),
                    ("Origin", "http://localhost:3000")
                ],
                init
            ),
            200
        );
        // Initialize hands out the id; notifications are 202; DELETE ends the session.
        let (auth, sid) = open_session(&h);
        let (code, _, _) = exchange(
            p,
            "POST",
            "/mcp",
            &[("Authorization", &auth), ("Mcp-Session-Id", &sid)],
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        );
        assert_eq!(code, 202);
        assert_eq!(
            status(
                "POST",
                "/mcp",
                &[("Authorization", &auth), ("Mcp-Session-Id", &sid)],
                list
            ),
            200
        );
        assert_eq!(
            status("DELETE", "/mcp", &[("Authorization", &auth)], ""),
            200
        );
        assert_eq!(
            status(
                "POST",
                "/mcp",
                &[("Authorization", &auth), ("Mcp-Session-Id", &sid)],
                list
            ),
            404
        );
    }

    #[test]
    fn every_start_mints_a_new_token_and_the_old_one_dies_with_the_server() {
        let first = start(vec![], 10);
        let (old_token, old_port) = (first.token.clone(), first.port);
        assert_eq!(old_token.len(), 64);
        first.stop();
        // Stopping is asynchronous (the accept task is aborted); wait for the socket to go.
        let mut gone = false;
        for _ in 0..100 {
            if std::net::TcpStream::connect(("127.0.0.1", old_port)).is_err() {
                gone = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(gone, "the stopped server still listens");
        let second = start(vec![], 10);
        assert_ne!(second.token, old_token);
        let list = r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#;
        let bearer = format!("Bearer {old_token}");
        let (code, _, _) = exchange(
            second.port,
            "POST",
            "/mcp",
            &[("Authorization", &bearer)],
            list,
        );
        assert_eq!(code, 401, "the previous token must not open the new server");
    }

    #[test]
    fn tools_read_and_the_guard_refuses_writes_even_on_production() {
        let dir = tempfile::tempdir().unwrap();
        let db = fixture(dir.path());
        let h = start(
            vec![sqlite("plain", &db, false), sqlite("prod", &db, true)],
            100,
        );
        let (auth, sid) = open_session(&h);

        let names = payload(&call(
            &h,
            &auth,
            &sid,
            "list_connections",
            serde_json::json!({}),
        ));
        assert_eq!(names["connections"], serde_json::json!(["plain", "prod"]));

        let rel = payload(&call(
            &h,
            &auth,
            &sid,
            "list_relations",
            serde_json::json!({"connection": "plain"}),
        ));
        assert_eq!(rel["relations"][0]["name"], "widgets");
        assert_eq!(rel["relations"][0]["kind"], "table");
        let d = payload(&call(
            &h,
            &auth,
            &sid,
            "describe_relation",
            serde_json::json!({"connection": "plain", "relation": "widgets"}),
        ));
        assert_eq!(d["columns"][1]["name"], "name");
        assert_eq!(d["columns"][1]["nullable"], false);
        assert!(d["ddl"].as_str().unwrap().contains("CREATE TABLE"), "{d}");

        let q = payload(&call(
            &h,
            &auth,
            &sid,
            "query",
            serde_json::json!({"connection": "plain", "sql": "SELECT name, price FROM widgets ORDER BY id"}),
        ));
        assert_eq!(q["rowCount"], 3);
        assert_eq!(q["truncated"], false);
        assert_eq!(q["rows"][0]["name"], "bolt");
        assert!(q["rows"][2]["price"].is_null());

        for connection in ["plain", "prod"] {
            for sql in [
                "INSERT INTO widgets (name) VALUES ('x')",
                "UPDATE widgets SET name = 'x'",
                "DELETE FROM widgets",
                "DROP TABLE widgets",
                "CREATE TABLE t (a int)",
            ] {
                let r = call(
                    &h,
                    &auth,
                    &sid,
                    "query",
                    serde_json::json!({"connection": connection, "sql": sql}),
                );
                assert_eq!(r["isError"], true, "{connection}: {sql}");
            }
        }
        // Nothing got through.
        let q = payload(&call(
            &h,
            &auth,
            &sid,
            "query",
            serde_json::json!({"connection": "prod", "sql": "SELECT count(*) AS n FROM widgets"}),
        ));
        assert_eq!(q["rows"][0]["n"], "3");
        // A tool failure is a successful response carrying isError, not a protocol error.
        let r = call(
            &h,
            &auth,
            &sid,
            "list_schemas",
            serde_json::json!({"connection": "ghost"}),
        );
        assert_eq!(r["isError"], true);
        assert!(
            r["content"][0]["text"]
                .as_str()
                .unwrap()
                .starts_with("No connection named ghost is exposed to MCP")
        );
    }

    #[test]
    fn duplicate_connection_names_are_told_apart_and_each_reaches_its_own_connection() {
        let dir = tempfile::tempdir().unwrap();
        let db = fixture(dir.path());
        let other = dir.path().join("other.db");
        std::fs::write(&other, b"").unwrap();
        let tools = Tools::new(Arc::new(Fixed(vec![
            sqlite("db", &db, false),
            sqlite("db", &other, false),
            sqlite("db", &db, false),
        ])));
        assert_eq!(tools.names(), ["db", "db_2", "db_3"]);
        let rt = dbengine::runtime();
        assert_eq!(rt.block_on(tools.relations("db", None)).unwrap().len(), 1);
        assert_eq!(rt.block_on(tools.relations("db_2", None)).unwrap().len(), 0);
        assert_eq!(rt.block_on(tools.relations("db_3", None)).unwrap().len(), 1);
    }

    #[test]
    fn a_result_stops_at_the_cap_and_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let db = fixture(dir.path());
        let tools = Tools::new(Arc::new(Fixed(vec![sqlite("c", &db, false)])));
        let rt = dbengine::runtime();
        let cross = "SELECT a.id, b.id FROM widgets a, widgets b, widgets c"; // 27 rows
        let capped = rt.block_on(tools.query("c", cross, 10)).unwrap();
        assert_eq!((capped.rows.len(), capped.truncated), (10, true));
        // Duplicate column names come back as given; the protocol layer renames them.
        assert_eq!(capped.columns.len(), 2);
        // Ending exactly at the cap is not truncation.
        let exact = rt
            .block_on(tools.query("c", "SELECT id FROM widgets", 3))
            .unwrap();
        assert_eq!((exact.rows.len(), exact.truncated), (3, false));
        let under = rt
            .block_on(tools.query("c", "SELECT id FROM widgets", 4))
            .unwrap();
        assert_eq!((under.rows.len(), under.truncated), (3, false));
        assert_eq!(
            protocol::uniqued(
                &capped
                    .columns
                    .iter()
                    .map(|_| "id".to_string())
                    .collect::<Vec<_>>()
            ),
            ["id", "id_2"]
        );
    }
}
