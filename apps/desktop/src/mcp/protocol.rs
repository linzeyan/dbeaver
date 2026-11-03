//! The JSON-RPC half of the MCP server: bytes in, a value out. Port of `MCPDispatch.swift`.
//!
//! Protocol errors and tool errors are different species and never trade places: an unknown
//! method is a JSON-RPC `error`, but a tool call that fails is a *successful* response with
//! `isError: true`, which is what the model on the far end can read and recover from.

use serde_json::{Map, Value, json};

use super::tools::Tools;

/// Newest first. The negotiation echoes what the client asked for when we speak it, and
/// otherwise answers with the newest we do.
pub const PROTOCOL_VERSIONS: [&str; 2] = ["2025-03-26", "2024-11-05"];

/// Answers one request body, or `None` for a notification (the answer is silence).
pub async fn handle(body: &[u8], tools: &Tools, row_cap: usize, version: &str) -> Option<Value> {
    let Ok(parsed) = serde_json::from_slice::<Value>(body) else {
        return Some(error_reply(Value::Null, -32700, "Parse error"));
    };
    let Value::Object(request) = parsed else {
        return Some(error_reply(
            Value::Null,
            -32600,
            "Batch requests are not supported",
        ));
    };
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    let Some(method) = request.get("method").and_then(Value::as_str) else {
        return Some(error_reply(id, -32600, "Invalid Request"));
    };
    if method.starts_with("notifications/") {
        return None;
    }
    let empty = Map::new();
    let params = request
        .get("params")
        .and_then(Value::as_object)
        .unwrap_or(&empty);

    let result = match method {
        "initialize" => {
            let asked = params.get("protocolVersion").and_then(Value::as_str);
            let negotiated = asked
                .filter(|v| PROTOCOL_VERSIONS.contains(v))
                .unwrap_or(PROTOCOL_VERSIONS[0]);
            json!({
                "protocolVersion": negotiated,
                "capabilities": {"tools": {"listChanged": false}},
                "serverInfo": {"name": "dbclient-mcp", "version": version},
                "instructions": "Every tool takes a connection name; call list_connections first \
                    to learn them. All access is read-only, and query results stop at a row cap \
                    — a result with truncated: true is not the whole answer."
            })
        }
        "ping" => json!({}),
        "tools/list" => json!({"tools": tool_definitions()}),
        "tools/call" => call(params, tools, row_cap).await,
        other => {
            return Some(error_reply(
                id,
                -32601,
                &format!("Method not found: {other}"),
            ));
        }
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

fn tool(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": {"type": "object", "properties": properties, "required": required},
        "annotations": {"readOnlyHint": true, "destructiveHint": false, "openWorldHint": false}
    })
}

fn string(description: &str) -> Value {
    json!({"type": "string", "description": description})
}

/// The five tools, all read-only. The annotations are true because the guard makes them true.
pub fn tool_definitions() -> Vec<Value> {
    vec![
        tool(
            "list_connections",
            "Lists the database connections exposed to MCP, by name.",
            json!({}),
            &[],
        ),
        tool(
            "list_schemas",
            "Lists the schemas (or databases, where the family has no schemas) of one connection.",
            json!({"connection": string("The connection name.")}),
            &["connection"],
        ),
        tool(
            "list_relations",
            "Lists tables and views on a connection, optionally within one schema.",
            json!({
                "connection": string("The connection name."),
                "schema": string("A schema name from list_schemas; omit for all.")
            }),
            &["connection"],
        ),
        tool(
            "describe_relation",
            "The columns of one table or view, with types and nullability, and its DDL where the dialect can write one.",
            json!({
                "connection": string("The connection name."),
                "schema": string("The schema holding it; omit where unambiguous."),
                "relation": string("The table or view name.")
            }),
            &["connection", "relation"],
        ),
        tool(
            "query",
            "Runs one read-only statement (SELECT, SHOW, EXPLAIN, DESCRIBE) and returns rows up to the server's cap.",
            json!({
                "connection": string("The connection name."),
                "sql": string("The statement. One statement, reads only.")
            }),
            &["connection", "sql"],
        ),
    ]
}

async fn call(params: &Map<String, Value>, tools: &Tools, row_cap: usize) -> Value {
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return failure("The call names no tool.");
    };
    let empty = Map::new();
    let arguments = params
        .get("arguments")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let argument = |key: &str| -> Option<&str> {
        arguments
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    };
    let require = |key: &str| -> Result<&str, Value> {
        argument(key).ok_or_else(|| failure(&format!("{name} requires {key}.")))
    };

    let outcome: Result<Value, String> = match name {
        "list_connections" => Ok(json!({"connections": tools.names()})),
        "list_schemas" => {
            let connection = match require("connection") {
                Ok(c) => c,
                Err(e) => return e,
            };
            tools
                .schemas(connection)
                .await
                .map(|schemas| json!({"schemas": schemas}))
        }
        "list_relations" => {
            let connection = match require("connection") {
                Ok(c) => c,
                Err(e) => return e,
            };
            tools
                .relations(connection, argument("schema"))
                .await
                .map(|relations| {
                    json!({"relations": relations.iter().map(|r| json!({
                        "schema": r.schema, "name": r.name, "kind": r.kind
                    })).collect::<Vec<_>>()})
                })
        }
        "describe_relation" => {
            let (connection, relation) = match (require("connection"), require("relation")) {
                (Ok(c), Ok(r)) => (c, r),
                (Err(e), _) | (_, Err(e)) => return e,
            };
            tools
                .describe(connection, argument("schema"), relation)
                .await
                .map(|d| {
                    let mut payload = json!({"columns": d.columns.iter().map(|c| json!({
                        "name": c.name, "type": c.data_type, "nullable": c.nullable
                    })).collect::<Vec<_>>()});
                    if let Some(ddl) = d.ddl {
                        payload["ddl"] = Value::String(ddl);
                    }
                    payload
                })
        }
        "query" => {
            let (connection, sql) = match (require("connection"), require("sql")) {
                (Ok(c), Ok(s)) => (c, s),
                (Err(e), _) | (_, Err(e)) => return e,
            };
            // The scan runs before anything is looked up, as in the Swift dispatcher.
            if let Some(obstacle) = super::guard::obstacle(sql) {
                return failure(&obstacle);
            }
            tools.query(connection, sql, row_cap).await.map(|result| {
                let names = uniqued(&result.columns);
                let rows: Vec<Value> = result
                    .rows
                    .iter()
                    .map(|row| {
                        let mut object = Map::new();
                        for (name, cell) in names.iter().zip(row) {
                            object.insert(
                                name.clone(),
                                cell.clone().map(Value::String).unwrap_or(Value::Null),
                            );
                        }
                        Value::Object(object)
                    })
                    .collect();
                json!({
                    "columns": names,
                    "rows": rows,
                    "rowCount": result.rows.len(),
                    "truncated": result.truncated
                })
            })
        }
        other => return failure(&format!("No tool is named {other}.")),
    };
    match outcome {
        Ok(payload) => success(&payload),
        Err(message) => failure(&message),
    }
}

/// Column names made unique the way a reader would: the second `id` becomes `id_2`. A join's
/// duplicate names are legal SQL, and rows keyed by name would silently drop all but the first.
/// Connection names are told apart by the same rule.
pub fn uniqued(names: &[String]) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::with_capacity(names.len());
    for name in names {
        let mut candidate = name.clone();
        let mut suffix = 2;
        while seen.contains(&candidate) {
            candidate = format!("{name}_{suffix}");
            suffix += 1;
        }
        seen.insert(candidate.clone());
        out.push(candidate);
    }
    out
}

fn success(payload: &Value) -> Value {
    let text = serde_json::to_string_pretty(payload).unwrap_or_else(|_| "{}".into());
    json!({"content": [{"type": "text", "text": text}], "isError": false})
}

fn failure(message: &str) -> Value {
    json!({"content": [{"type": "text", "text": message}], "isError": true})
}

fn error_reply(id: Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}
