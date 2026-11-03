//! The HTTP half of the MCP server, kept free of sockets and of the app: what a request says,
//! where it routes, whether its origin is this machine, whether its token is ours.
//! Port of `MCPHTTP.swift`; hyper owns parsing, so only the rules live here.

/// A response before it is put on the wire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    pub status: u16,
    pub headers: Vec<(&'static str, String)>,
    pub body: Vec<u8>,
}

impl Reply {
    pub fn bare(status: u16) -> Reply {
        Reply {
            status,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }
}

/// Where a request goes, decided by method and path together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    Mcp,
    EndSession,
    Health,
    NotFound,
    /// Names what would have been accepted: a 405 without `Allow` only says "no".
    MethodNotAllowed(&'static str),
}

pub fn route(method: &str, path: &str) -> Route {
    match (method, path) {
        ("POST", "/mcp") => Route::Mcp,
        ("DELETE", "/mcp") => Route::EndSession,
        (_, "/mcp") => Route::MethodNotAllowed("POST, DELETE"),
        ("GET", "/health") => Route::Health,
        (_, "/health") => Route::MethodNotAllowed("GET"),
        _ => Route::NotFound,
    }
}

/// Whether a browser page could be driving this request.
///
/// An absent header passes: every MCP client is a non-browser and sends none, and the bearer
/// token is the real gate. What this refuses is DNS rebinding — a page aiming the browser at
/// the loopback port, which the browser admits by naming where the page came from.
pub fn is_loopback_origin(origin: Option<&str>) -> bool {
    let Some(origin) = origin.filter(|o| !o.is_empty()) else {
        return true;
    };
    let Ok(parsed) = url::Url::parse(origin) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host = host.trim_matches(|c| c == '[' || c == ']').to_lowercase();
    matches!(host.as_str(), "127.0.0.1" | "::1" | "localhost")
}

/// Whether the `Authorization` header carries the server's token, compared in constant time:
/// an early exit would let any local process guess the token a byte at a time by the clock.
pub fn authorized(header: Option<&str>, token: &str) -> bool {
    let Some(presented) = header.and_then(|h| h.strip_prefix("Bearer ")) else {
        return false;
    };
    let (presented, expected) = (presented.as_bytes(), token.as_bytes());
    if presented.len() != expected.len() {
        return false;
    }
    presented
        .iter()
        .zip(expected)
        .fold(0u8, |diff, (a, b)| diff | (a ^ b))
        == 0
}

/// What the walls decided.
#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Answered here; nothing further to do.
    Reply(Reply),
    Mcp,
    EndSession,
}

/// The walls, in their fixed order: route, then Origin, then token. The session check comes
/// after, in the caller. The order is the contract: a browser page learns nothing about the
/// token from a 403, and a tokenless caller learns nothing about sessions from a 401.
pub fn walls(
    method: &str,
    path: &str,
    origin: Option<&str>,
    authorization: Option<&str>,
    token: &str,
) -> Verdict {
    let route = route(method, path);
    match route {
        // Unauthenticated on purpose: the port answering already says as much.
        Route::Health => {
            let mut reply = Reply::bare(200);
            reply.body = b"running".to_vec();
            Verdict::Reply(reply)
        }
        Route::NotFound => Verdict::Reply(Reply::bare(404)),
        Route::MethodNotAllowed(allow) => {
            let mut reply = Reply::bare(405);
            reply.headers.push(("Allow", allow.to_string()));
            Verdict::Reply(reply)
        }
        Route::Mcp | Route::EndSession => {
            if !is_loopback_origin(origin) {
                return Verdict::Reply(Reply::bare(403));
            }
            if !authorized(authorization, token) {
                let mut reply = Reply::bare(401);
                reply.headers.push(("WWW-Authenticate", "Bearer".into()));
                return Verdict::Reply(reply);
            }
            if route == Route::EndSession {
                Verdict::EndSession
            } else {
                Verdict::Mcp
            }
        }
    }
}
