//! Reading rows page by page: `_search` over a point in time, the `from`/`size` window where
//! there is none, the `_sql` cursor, and the one-row answer of a request that is not a search.

use crate::grammar;
use crate::session::{Fail, Session};
use crate::shape::{self, Kind, Layout};
use arrow::array::RecordBatch;
use arrow::datatypes::SchemaRef;
use dbconn::{DbError, DbResult};
use http::Method;
use serde_json::{Map, Value, json};
use std::sync::Arc;

/// Elasticsearch's default `index.max_result_window`.
pub const WINDOW: u64 = 10_000;
const NOTE_WINDOW: &str = "first 10,000 hits (from/size limit)";

pub enum Rows {
    Search(Box<Search>),
    Sql(SqlRows),
    Once(SchemaRef, Option<RecordBatch>),
}

impl Rows {
    pub fn schema(&self) -> SchemaRef {
        match self {
            Rows::Search(s) => s.layout.schema(),
            Rows::Sql(s) => s.schema.clone(),
            Rows::Once(schema, _) => schema.clone(),
        }
    }

    pub async fn next(&mut self) -> DbResult<Option<RecordBatch>> {
        match self {
            Rows::Search(s) => s.next().await,
            Rows::Sql(s) => s.next().await,
            Rows::Once(_, batch) => Ok(batch.take()),
        }
    }

    pub async fn close(&mut self) {
        match self {
            Rows::Search(s) => s.close().await,
            Rows::Sql(s) => s.close().await,
            Rows::Once(..) => {}
        }
    }
}

/// Opens `statement` for reading in pages of `batch_rows`.
pub async fn open(session: &Arc<Session>, statement: &str, batch_rows: usize) -> DbResult<Rows> {
    let batch_rows = batch_rows.max(1);
    match grammar::parse(statement)? {
        grammar::Statement::Sql(sql) => {
            Ok(Rows::Sql(SqlRows::open(session, sql, batch_rows).await?))
        }
        grammar::Statement::Request { method, path, body } => {
            let pageable = grammar::search_index(&path)
                .filter(|_| method == Method::GET || method == Method::POST);
            match (pageable, &body) {
                (Some(index), body) if is_hits_search(body.as_ref()) => {
                    let body = match body {
                        Some(Value::Object(map)) => map.clone(),
                        _ => Map::new(),
                    };
                    let query = path.split_once('?').map(|(_, q)| q.to_string());
                    Ok(Rows::Search(Box::new(
                        Search::open(session, index.to_string(), query, body, batch_rows).await?,
                    )))
                }
                _ => {
                    let value = session.call(method, path, body).await?;
                    let (schema, batch) = shape::response_batch(&value);
                    Ok(Rows::Once(schema, Some(batch)))
                }
            }
        }
    }
}

/// A search read as rows: no aggregations (their answer is not hits), and no paging of the
/// user's own, which rewriting would be guessing at.
fn is_hits_search(body: Option<&Value>) -> bool {
    match body {
        None => true,
        Some(Value::Object(map)) => !["aggs", "aggregations", "pit", "search_after", "scroll"]
            .iter()
            .any(|k| map.contains_key(*k)),
        Some(_) => false,
    }
}

enum Mode {
    Pit { id: String, after: Option<Value> },
    Window { from: u64 },
}

pub struct Search {
    session: Arc<Session>,
    layout: Layout,
    index: String,
    query: Option<String>,
    body: Map<String, Value>,
    mode: Mode,
    page: u64,
    /// Hits still to return: the user's `size`, bounded by the window where there is one.
    remaining: u64,
    done: bool,
}

impl Search {
    async fn open(
        session: &Arc<Session>,
        index: String,
        query: Option<String>,
        mut body: Map<String, Value>,
        page: usize,
    ) -> DbResult<Self> {
        // The shape first: it is what fails, with a sentence, for an index that is not there.
        let fields = session.mapping(&index).await?;

        let user_size = body.remove("size").and_then(|v| v.as_u64());
        // `from: 0` written out is not the same as no `from`: it says the statement is one
        // window of a search paged by `from`, and a point in time sorts by `_shard_doc`, which
        // is not the order the windows after it are cut from.
        let named_from = body.remove("from").and_then(|v| v.as_u64());
        let user_from = named_from.unwrap_or(0);

        let mut pit = None;
        if session.pit && named_from.is_none() {
            let target = if index.is_empty() { "*" } else { &index };
            // A PIT that cannot be opened is a reason to use the window, not to fail: the
            // version check is a guess, and a cluster that refuses is saying so.
            if let Ok(made) = session
                .call(Method::POST, format!("/{target}/_pit?keep_alive=1m"), None)
                .await
                && let Some(id) = made.get("id").and_then(Value::as_str)
            {
                pit = Some(id.to_string());
            }
        }

        let (mode, remaining, note) = match pit {
            Some(id) => (
                Mode::Pit { id, after: None },
                user_size.unwrap_or(u64::MAX),
                None,
            ),
            None => (
                Mode::Window { from: user_from },
                user_size
                    .unwrap_or(WINDOW)
                    .min(WINDOW.saturating_sub(user_from)),
                // Said whenever the window is what bounds the result, so that a result of
                // exactly 10,000 rows is not mistaken for the whole index.
                Some(NOTE_WINDOW),
            ),
        };
        Ok(Self {
            session: session.clone(),
            layout: Layout::new(fields, note),
            index,
            query,
            body,
            mode,
            page: page as u64,
            remaining,
            done: false,
        })
    }

    async fn next(&mut self) -> DbResult<Option<RecordBatch>> {
        if self.done || self.remaining == 0 {
            self.close().await;
            return Ok(None);
        }
        let size = self.page.min(self.remaining);
        let mut request = self.body.clone();
        request.insert("size".into(), json!(size));
        let path = match &mut self.mode {
            Mode::Pit { id, after } => {
                request.insert("pit".into(), json!({"id": id, "keep_alive": "1m"}));
                request.insert("track_total_hits".into(), json!(false));
                let mut sort = match request.remove("sort") {
                    Some(Value::Array(list)) => list,
                    Some(one) => vec![one],
                    None => Vec::new(),
                };
                sort.push(json!({"_shard_doc": "asc"}));
                request.insert("sort".into(), Value::Array(sort));
                if let Some(after) = after {
                    request.insert("search_after".into(), after.clone());
                }
                let mut path = "/_search".to_string();
                if let Some(q) = &self.query {
                    path.push('?');
                    path.push_str(q);
                }
                path
            }
            Mode::Window { from } => {
                request.insert("from".into(), json!(*from));
                let mut path = format!("/{}/_search", self.index);
                if let Some(q) = &self.query {
                    path.push('?');
                    path.push_str(q);
                }
                path
            }
        };
        let response = self
            .session
            .call(Method::POST, path, Some(Value::Object(request)))
            .await?;
        let hits = response
            .pointer("/hits/hits")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();

        match &mut self.mode {
            Mode::Pit { id, after } => {
                if let Some(fresh) = response.get("pit_id").and_then(Value::as_str) {
                    *id = fresh.to_string();
                }
                *after = hits.last().and_then(|h| h.get("sort")).cloned();
            }
            Mode::Window { from } => *from += hits.len() as u64,
        }
        self.remaining = self.remaining.saturating_sub(hits.len() as u64);
        if (hits.len() as u64) < size {
            self.done = true;
        }
        if hits.is_empty() {
            self.close().await;
            return Ok(None);
        }
        Ok(Some(self.layout.batch(&hits)?))
    }

    /// Releases the point in time. A failure is not reported: it expires on its own after the
    /// keep-alive, so the only cost of a missed delete is the server holding segments a minute.
    async fn close(&mut self) {
        self.done = true;
        if let Mode::Pit { id, .. } = &mut self.mode {
            let id = std::mem::take(id);
            if !id.is_empty() {
                let _ = self
                    .session
                    .call(Method::DELETE, "/_pit".into(), Some(json!({"id": id})))
                    .await;
            }
        }
    }
}

impl Drop for Search {
    fn drop(&mut self) {
        if let Mode::Pit { id, .. } = &mut self.mode {
            let id = std::mem::take(id);
            if id.is_empty() {
                return;
            }
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                let session = self.session.clone();
                handle.spawn(async move {
                    let _ = session
                        .call(Method::DELETE, "/_pit".into(), Some(json!({"id": id})))
                        .await;
                });
            }
        }
    }
}

pub struct SqlRows {
    session: Arc<Session>,
    schema: SchemaRef,
    kinds: Vec<Kind>,
    cursor: Option<String>,
    pending: Option<RecordBatch>,
}

impl SqlRows {
    async fn open(session: &Arc<Session>, sql: String, batch_rows: usize) -> DbResult<Self> {
        let body = json!({"query": sql, "fetch_size": batch_rows});
        let answer = session
            .call(Method::POST, "/_sql?format=json".into(), Some(body))
            .await
            .map_err(|Fail { error, .. }| {
                let at = grammar::sql_position(&error.to_string(), &sql);
                error.at_position(at)
            })?;
        let (schema, kinds) = shape::sql_schema(answer.get("columns").unwrap_or(&Value::Null))?;
        let mut rows = Self {
            session: session.clone(),
            schema,
            kinds,
            cursor: None,
            pending: None,
        };
        rows.absorb(&answer)?;
        Ok(rows)
    }

    fn absorb(&mut self, answer: &Value) -> Result<(), DbError> {
        self.cursor = answer
            .get("cursor")
            .and_then(Value::as_str)
            .map(str::to_string);
        let rows = answer
            .get("rows")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        self.pending = if rows.is_empty() {
            None
        } else {
            Some(shape::sql_batch(&self.schema, &self.kinds, rows)?)
        };
        Ok(())
    }

    async fn next(&mut self) -> DbResult<Option<RecordBatch>> {
        loop {
            if let Some(batch) = self.pending.take() {
                return Ok(Some(batch));
            }
            let Some(cursor) = self.cursor.take() else {
                return Ok(None);
            };
            let answer = self
                .session
                .call(
                    Method::POST,
                    "/_sql?format=json".into(),
                    Some(json!({"cursor": cursor})),
                )
                .await?;
            self.absorb(&answer)?;
        }
    }

    async fn close(&mut self) {
        if let Some(cursor) = self.cursor.take() {
            let _ = self
                .session
                .call(
                    Method::POST,
                    "/_sql/close".into(),
                    Some(json!({"cursor": cursor})),
                )
                .await;
        }
    }
}
