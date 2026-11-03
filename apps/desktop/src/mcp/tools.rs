//! What the MCP tools do against a database. Port of `MCPLiveSource.swift`.
//!
//! MCP opens **its own** connections, never borrowing a tab's session: a shared connection's
//! transactions, `USE` state and `ROW_COUNT()` would be silently trampled. Handles are kept
//! between calls and compared by settings, so a connection re-pointed at another server does
//! not keep answering from the old one.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use arrow::array::Array;
use arrow::util::display::{ArrayFormatter, FormatOptions};
use dbengine::{ConnectRequest, Connection};
use tokio::sync::Mutex;
use uuid::Uuid;

use super::guard;
use super::protocol::uniqued;
use crate::store::connections::{self as store, SavedConnection};
use crate::store::{paths, secrets};

/// What the server may know about the app: the connections marked exposed, and nothing else.
/// Asked afresh on every call, so a change in the connection list shows up without a restart.
pub trait ConnectionSource: Send + Sync {
    fn exposed(&self) -> Vec<SavedConnection>;
}

/// The connection store on disk (`connections.json` under `dir`), re-read on each call.
pub struct FileSource {
    pub dir: PathBuf,
}

impl ConnectionSource for FileSource {
    fn exposed(&self) -> Vec<SavedConnection> {
        match store::load(&self.dir) {
            Ok(file) => file
                .connections
                .into_iter()
                .filter(|c| c.exposed_to_mcp)
                .collect(),
            // A file that cannot be read exposes nothing, rather than what was last readable.
            Err(_) => Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Relation {
    pub schema: String,
    pub name: String,
    pub kind: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Column {
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Description {
    pub columns: Vec<Column>,
    /// The core's own CREATE statement, where its dialect writes one.
    pub ddl: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct QueryResult {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Option<String>>>,
    /// True when the fetch stopped at the cap with the server still talking.
    pub truncated: bool,
}

pub struct Tools {
    source: Arc<dyn ConnectionSource>,
    handles: Mutex<HashMap<Uuid, (SavedConnection, Arc<Connection>)>>,
}

impl Tools {
    pub fn new(source: Arc<dyn ConnectionSource>) -> Tools {
        Tools {
            source,
            handles: Mutex::new(HashMap::new()),
        }
    }

    /// The exposed connections' names, duplicates told apart (`a`, `a_2`).
    pub fn names(&self) -> Vec<String> {
        let titles: Vec<String> = self.source.exposed().iter().map(|c| c.title()).collect();
        uniqued(&titles)
    }

    fn resolve(&self, connection: &str) -> Result<SavedConnection, String> {
        let entries = self.source.exposed();
        let titles: Vec<String> = entries.iter().map(|c| c.title()).collect();
        let names = uniqued(&titles);
        names
            .iter()
            .position(|n| n == connection)
            .map(|i| entries[i].clone())
            .ok_or_else(|| {
                format!(
                    "No connection named {connection} is exposed to MCP; list_connections has the current names."
                )
            })
    }

    async fn open(&self, entry: &SavedConnection) -> Result<Arc<Connection>, String> {
        let mut handles = self.handles.lock().await;
        if let Some((held, conn)) = handles.get(&entry.id)
            && held == entry
        {
            return Ok(conn.clone());
        }
        handles.remove(&entry.id);
        let request = request_for(entry).await?;
        let conn = Arc::new(Connection::open(request).await.map_err(|e| e.to_string())?);
        handles.insert(entry.id, (entry.clone(), conn.clone()));
        Ok(conn)
    }

    async fn forget(&self, entry: &SavedConnection) {
        self.handles.lock().await.remove(&entry.id);
    }

    /// Resolves, opens, runs `work`, and drops the handle when it fails, so the next call
    /// starts from a fresh connection rather than a broken one.
    async fn with<T, F, Fut>(&self, connection: &str, work: F) -> Result<T, String>
    where
        F: FnOnce(Arc<Connection>, SavedConnection) -> Fut,
        Fut: std::future::Future<Output = Result<T, String>>,
    {
        let entry = self.resolve(connection)?;
        let conn = self.open(&entry).await?;
        let result = work(conn, entry.clone()).await;
        if result.is_err() {
            self.forget(&entry).await;
        }
        result
    }

    pub async fn schemas(&self, connection: &str) -> Result<Vec<String>, String> {
        self.with(connection, |conn, _| async move {
            let driver = conn.driver();
            let _lane = conn.lane().await;
            let schemas: Vec<String> = driver
                .schemas()
                .await
                .map_err(|e| e.to_string())?
                .into_iter()
                .filter(|s| !s.is_system)
                .map(|s| s.name)
                .collect();
            if !schemas.is_empty() {
                return Ok(schemas);
            }
            // A family with no schema level answers with its databases, as the tool promises.
            Ok(match driver.databases().await {
                Ok(Some(databases)) => databases.into_iter().map(|d| d.name).collect(),
                _ => Vec::new(),
            })
        })
        .await
    }

    pub async fn relations(
        &self,
        connection: &str,
        schema: Option<&str>,
    ) -> Result<Vec<Relation>, String> {
        let schema = schema.map(str::to_owned);
        self.with(connection, |conn, _| async move {
            let driver = conn.driver();
            let _lane = conn.lane().await;
            // An explicitly named schema is honoured whatever it is; only the unqualified
            // sweep leaves the engine's own out.
            let schemas = match schema {
                Some(name) => vec![name],
                None => non_system_schemas(driver.as_ref()).await?,
            };
            let mut out = Vec::new();
            for name in schemas {
                for r in driver.relations(&name).await.map_err(|e| e.to_string())? {
                    out.push(Relation {
                        schema: r.schema,
                        name: r.name,
                        kind: serde_json::to_value(r.kind)
                            .ok()
                            .and_then(|v| v.as_str().map(str::to_owned))
                            .unwrap_or_else(|| "unknown".into()),
                    });
                }
            }
            Ok(out)
        })
        .await
    }

    pub async fn describe(
        &self,
        connection: &str,
        schema: Option<&str>,
        relation: &str,
    ) -> Result<Description, String> {
        let schema = schema.map(str::to_owned);
        let relation = relation.to_owned();
        self.with(connection, |conn, _| async move {
            let driver = conn.driver();
            let _lane = conn.lane().await;
            let within = match schema {
                Some(s) => s,
                None => resolve_schema(driver.as_ref(), &relation).await?,
            };
            let columns: Vec<Column> = driver
                .columns(&within, &relation)
                .await
                .map_err(|e| e.to_string())?
                .into_iter()
                .map(|c| Column {
                    name: c.name,
                    data_type: c.data_type,
                    nullable: c.nullable,
                })
                .collect();
            if columns.is_empty() {
                return Err(format!("No relation named {relation} in {within}."));
            }
            // Optional by contract: a dialect that cannot write DDL is an ordinary answer.
            let ddl = dbengine::ops::structure::ddl(&conn, &within, &relation)
                .await
                .ok();
            Ok(Description { columns, ddl })
        })
        .await
    }

    /// Runs one statement the guard passes, stopping after `row_cap` rows. Capping at the
    /// fetch is the honest layer: fifteen dialects spell LIMIT too many ways for a rewrite to
    /// be safe, and the batches stream, so stopping early is cheap.
    pub async fn query(
        &self,
        connection: &str,
        sql: &str,
        row_cap: usize,
    ) -> Result<QueryResult, String> {
        let sql = sql.to_owned();
        self.with(connection, |conn, _| async move {
            // The dialect-aware opinion, now that the connection says which dialect it is.
            // Production is not a case of its own: nothing here writes, on any connection.
            guard::verdict(&sql, conn.dialect())?;
            let _lane = conn.lane().await;
            let mut stream = conn
                .driver()
                .query(&sql, row_cap.clamp(1, 1024))
                .await
                .map_err(|e| e.to_string())?;
            let columns: Vec<String> = stream
                .schema()
                .fields()
                .iter()
                .map(|f| f.name().clone())
                .collect();
            let mut rows: Vec<Vec<Option<String>>> = Vec::new();
            // One row past the cap is also the truncation test: a stream that ends exactly at
            // the cap was not truncated.
            while rows.len() <= row_cap {
                let Some(batch) = stream.next_batch().await.map_err(|e| e.to_string())? else {
                    break;
                };
                let options = FormatOptions::default();
                let formatters = batch
                    .columns()
                    .iter()
                    .map(|c| ArrayFormatter::try_new(c.as_ref(), &options))
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| e.to_string())?;
                for row in 0..batch.num_rows() {
                    rows.push(
                        batch
                            .columns()
                            .iter()
                            .zip(&formatters)
                            .map(|(array, f)| {
                                (!array.is_null(row)).then(|| f.value(row).to_string())
                            })
                            .collect(),
                    );
                }
            }
            let truncated = rows.len() > row_cap;
            rows.truncate(row_cap);
            Ok(QueryResult {
                columns,
                rows,
                truncated,
            })
        })
        .await
    }
}

async fn non_system_schemas(driver: &dyn dbconn::Driver) -> Result<Vec<String>, String> {
    Ok(driver
        .schemas()
        .await
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|s| !s.is_system)
        .map(|s| s.name)
        .collect())
}

/// The one schema that holds `relation`; ambiguity names the candidates. The engine's own
/// schemas are left out, so a relation named like a catalog table does not come back as
/// "exists in more than one schema" against a schema this tool never lists.
async fn resolve_schema(driver: &dyn dbconn::Driver, relation: &str) -> Result<String, String> {
    let mut matches = Vec::new();
    for name in non_system_schemas(driver).await? {
        let held = driver
            .relations(&name)
            .await
            .map(|rs| rs.iter().any(|r| r.name == relation))
            .unwrap_or(false);
        if held {
            matches.push(name);
        }
    }
    match matches.len() {
        0 => Err(format!(
            "No relation named {relation} on this connection; list_relations has the current names."
        )),
        1 => Ok(matches.remove(0)),
        _ => Err(format!(
            "{relation} exists in more than one schema ({}); say which.",
            matches.join(", ")
        )),
    }
}

/// How the app opens this connection, with secrets read from the platform store (off the
/// async threads: the Keychain blocks). A file needs no secret.
pub(super) async fn request_for(entry: &SavedConnection) -> Result<ConnectRequest, String> {
    let owned = entry.clone();
    let (password, ssh_secret) = tokio::task::spawn_blocking(move || {
        if owned.is_file() {
            return (String::new(), String::new());
        }
        let password = secrets::password(&owned.id).unwrap_or_default();
        let ssh = if owned.ssh_host.trim().is_empty() {
            String::new()
        } else {
            secrets::ssh_secret(&owned.id).unwrap_or_default()
        };
        (password, ssh)
    })
    .await
    .map_err(|e| e.to_string())?;

    let bastion = if entry.is_file() {
        None
    } else {
        let known_hosts = paths::known_hosts();
        match store::ssh_fields(entry, &ssh_secret, &known_hosts) {
            None => None,
            Some(fields) => Some(dbengine::ssh::bastion(&fields)?),
        }
    };
    let timeout = u64::try_from(entry.timeout_seconds)
        .ok()
        .filter(|s| *s > 0)
        .map(Duration::from_secs);
    Ok(ConnectRequest {
        url: store::connection_url(entry, &password),
        bastion,
        timeout,
    })
}
