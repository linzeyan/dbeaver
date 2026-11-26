//! `ElasticSource` seen through the `Driver` trait.

use crate::edits;
use crate::grammar::segment;
use crate::pager::{self, Rows};
use crate::session::{ElasticSource, Fail, Session};
use crate::shape::ID;
use arrow::array::RecordBatch;
use arrow::datatypes::SchemaRef;
use async_trait::async_trait;
use dbconn::{
    Browse, Capabilities, ColumnInfo, ConstraintInfo, Cursor, CursorCancel, DatabaseInfo, DbError,
    DbResult, Driver, IndexInfo, RelationInfo, RelationKind, RelationshipInfo, ResultStream,
    RowEdits, SchemaInfo, ServerInfo, ServerProcesses, TriggerInfo, TxStep, UniqueKeyInfo,
};
use http::Method;
use serde_json::{Value, json};
use std::sync::Arc;

/// The one schema. It is the cluster, so it is also what other databases call the database.
pub const SCHEMA: &str = "indices";

#[async_trait]
impl Driver for ElasticSource {
    async fn server_info(&self) -> DbResult<ServerInfo> {
        Ok(ServerInfo::new(
            self.session.product.clone(),
            self.session.version.clone(),
        ))
    }

    async fn databases(&self) -> DbResult<Option<Vec<DatabaseInfo>>> {
        Ok(None)
    }

    async fn schemas(&self) -> DbResult<Vec<SchemaInfo>> {
        Ok(vec![SchemaInfo {
            name: SCHEMA.into(),
            is_system: false,
        }])
    }

    /// Indices as tables and aliases as views. Names starting with `.` are the cluster's own
    /// (`.kibana`, `.security`, hidden data-stream backing indices) and are left out:
    /// `RelationInfo` has no way to mark one as the engine's, and a navigator full of them
    /// buries the user's. They are still readable by writing the request.
    async fn relations(&self, schema: &str) -> DbResult<Vec<RelationInfo>> {
        if schema != SCHEMA {
            return Ok(Vec::new());
        }
        let session = &self.session;
        let indices = session
            .call(
                Method::GET,
                "/_cat/indices?format=json&h=index,docs.count,store.size,status".into(),
                None,
            )
            .await?;
        let aliases = session
            .call(Method::GET, "/_cat/aliases?format=json".into(), None)
            .await?;

        let mut out: Vec<RelationInfo> = Vec::new();
        for row in indices.as_array().into_iter().flatten() {
            let Some(name) = row.get("index").and_then(Value::as_str) else {
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            // `docs.count` is a string, and null for a closed index.
            let rows = row.get("docs.count").and_then(|v| {
                v.as_str()
                    .and_then(|s| s.parse().ok())
                    .or_else(|| v.as_i64())
            });
            out.push(RelationInfo {
                schema: SCHEMA.into(),
                name: name.into(),
                kind: RelationKind::Table,
                estimated_rows: rows,
            });
        }
        let mut seen = std::collections::HashSet::new();
        for row in aliases.as_array().into_iter().flatten() {
            let Some(name) = row.get("alias").and_then(Value::as_str) else {
                continue;
            };
            if name.starts_with('.') || out.iter().any(|r| r.name == name) || !seen.insert(name) {
                continue;
            }
            out.push(RelationInfo {
                schema: SCHEMA.into(),
                name: name.into(),
                kind: RelationKind::View,
                estimated_rows: None,
            });
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    /// `_id`, then the mapping's leaves. An index that is not there has no columns.
    async fn columns(&self, _schema: &str, relation: &str) -> DbResult<Vec<ColumnInfo>> {
        let fields = match self.session.mapping(&segment(relation)).await {
            Ok(fields) => fields,
            Err(Fail {
                status: Some(404), ..
            }) => return Ok(Vec::new()),
            Err(other) => return Err(other.into()),
        };
        let mut out = vec![ColumnInfo {
            name: ID.into(),
            data_type: "_id".into(),
            nullable: false,
            position: 1,
            is_primary_key: true,
            default_value: None,
            computed: None,
        }];
        for (offset, field) in fields.into_iter().enumerate() {
            out.push(ColumnInfo {
                name: field.path,
                data_type: field.es_type,
                nullable: true,
                position: offset as i32 + 2,
                is_primary_key: false,
                default_value: None,
                computed: None,
            });
        }
        Ok(out)
    }

    async fn definition(&self, _schema: &str, _relation: &str) -> DbResult<Option<String>> {
        Ok(None)
    }

    async fn indexes(&self, _schema: &str, _relation: &str) -> DbResult<Vec<IndexInfo>> {
        Ok(Vec::new())
    }

    async fn unique_keys(&self, _schema: &str, _relation: &str) -> DbResult<Vec<UniqueKeyInfo>> {
        Ok(Vec::new())
    }

    async fn foreign_keys(&self, _s: &str, _r: &str) -> DbResult<Vec<RelationshipInfo>> {
        Ok(Vec::new())
    }

    async fn referenced_by(&self, _s: &str, _r: &str) -> DbResult<Vec<RelationshipInfo>> {
        Ok(Vec::new())
    }

    async fn constraints(&self, _s: &str, _r: &str) -> DbResult<Vec<ConstraintInfo>> {
        Ok(Vec::new())
    }

    async fn triggers(&self, _s: &str, _r: &str) -> DbResult<Vec<TriggerInfo>> {
        Ok(Vec::new())
    }

    async fn query(&self, statement: &str, batch_rows: usize) -> DbResult<Box<dyn ResultStream>> {
        let rows = pager::open(&self.session, statement, batch_rows).await?;
        Ok(Box::new(Stream { rows }))
    }

    /// A `_search` in console form. The filter is a Lucene query string, sent as
    /// `query_string` (in the body, so nothing needs URL-encoding); the order is
    /// `field:asc|desc`, comma separated. `keys` are ignored: a paged read adds its own
    /// tiebreaker. `offset` becomes `from`, zero included: a search that names its `from` is
    /// read through the `from`/`size` window on every page (see `pager::Search::open`), so the
    /// pages of one browse are all cut from the same ordering.
    fn browse(&self, what: &Browse<'_>) -> String {
        search_request(what)
    }

    async fn write_rows(&self, edits: &RowEdits) -> DbResult<Vec<String>> {
        // Nothing staged is answered without a round trip.
        if edits.updates.is_empty() && edits.inserts.is_empty() && edits.deletes.is_empty() {
            return Ok(Vec::new());
        }
        let fields = self.session.mapping(&segment(&edits.relation)).await?;
        edits::statements(edits, &fields)
    }

    async fn cursor(&self, statement: &str, batch_rows: usize) -> DbResult<Box<dyn Cursor>> {
        let rows = pager::open(&self.session, statement, batch_rows).await?;
        Ok(Box::new(Paged {
            rows,
            session: self.session.clone(),
        }))
    }

    async fn cancel(&self) -> DbResult<()> {
        self.session.cancel();
        Ok(())
    }

    /// Searches, mappings and document writes are all synchronous requests; there is no
    /// session to commit and no statement the server will stop on its own when the
    /// connection drops (a search keeps running until it finishes or times out), which is
    /// why `cancel_stops_the_statement` is false while cancel itself still returns at once.
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            transactional: false,
            cancel_stops_the_statement: false,
            switches_database: false,
            schema_is_the_database: true,
            reports_routines: false,
            reports_sequences: false,
            server_processes: ServerProcesses::Unreported,
            reports_variables: false,
            writes_rows: true,
            // `from`, in the body of the `_search` that `browse` writes.
            browse_skips_rows: true,
        }
    }

    async fn transaction(&self, _step: &TxStep) -> DbResult<()> {
        Err(DbError::new("Elasticsearch has no transactions"))
    }
}

/// The `_search` a browse is, without needing a connection.
fn search_request(what: &Browse<'_>) -> String {
    let mut body = serde_json::Map::new();
    if let Some(filter) = what.filter.map(str::trim).filter(|f| !f.is_empty()) {
        body.insert("query".into(), json!({"query_string": {"query": filter}}));
    }
    if let Some(order) = what.order.map(str::trim).filter(|o| !o.is_empty()) {
        let sort: Vec<Value> = order
            .split(',')
            .filter_map(|term| {
                let term = term.trim();
                let (field, dir) = term.rsplit_once(':').unwrap_or((term, "asc"));
                let dir = if dir.trim().eq_ignore_ascii_case("desc") {
                    "desc"
                } else {
                    "asc"
                };
                (!field.trim().is_empty()).then(|| json!({field.trim(): dir}))
            })
            .collect();
        if !sort.is_empty() {
            body.insert("sort".into(), Value::Array(sort));
        }
    }
    if let Some(skip) = what.offset {
        body.insert("from".into(), json!(skip));
    }
    if let Some(rows) = what.limit {
        body.insert("size".into(), json!(rows));
    }
    format!(
        "POST /{}/_search\n{}",
        segment(what.relation),
        Value::Object(body)
    )
}

struct Stream {
    rows: Rows,
}

#[async_trait]
impl ResultStream for Stream {
    fn schema(&self) -> SchemaRef {
        self.rows.schema()
    }

    fn rows_affected(&self) -> Option<u64> {
        None
    }

    async fn next_batch(&mut self) -> DbResult<Option<RecordBatch>> {
        self.rows.next().await
    }
}

struct Paged {
    rows: Rows,
    session: Arc<Session>,
}

#[async_trait]
impl Cursor for Paged {
    fn schema(&self) -> SchemaRef {
        self.rows.schema()
    }

    async fn fetch(&mut self) -> DbResult<Option<RecordBatch>> {
        self.rows.next().await
    }

    fn canceller(&self) -> Box<dyn CursorCancel> {
        Box::new(Canceller(self.session.clone()))
    }

    async fn close(&mut self) -> DbResult<()> {
        self.rows.close().await;
        Ok(())
    }
}

struct Canceller(Arc<Session>);

#[async_trait]
impl CursorCancel for Canceller {
    async fn cancel(&self) -> DbResult<()> {
        self.0.cancel();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn browse(limit: Option<u32>, offset: Option<u64>) -> Browse<'static> {
        Browse {
            schema: "",
            relation: "logs",
            filter: Some("level:error"),
            order: None,
            keys: &[],
            limit,
            offset,
        }
    }

    /// A page names its `from`, the first page included: that is what makes the pager read
    /// every page of a browse through the same window rather than the first through a point
    /// in time.
    #[test]
    fn a_page_is_a_search_with_a_from_and_a_size() {
        let page = search_request(&browse(Some(51), Some(100)));
        let (line, body) = page.split_once('\n').unwrap();
        assert_eq!(line, "POST /logs/_search");
        let body: Value = serde_json::from_str(body).unwrap();
        assert_eq!(body["from"], 100);
        assert_eq!(body["size"], 51);
        assert_eq!(body["query"]["query_string"]["query"], "level:error");

        let first: Value = serde_json::from_str(
            search_request(&browse(Some(51), Some(0)))
                .split_once('\n')
                .unwrap()
                .1,
        )
        .unwrap();
        assert_eq!(first["from"], 0, "page one is a window too");

        let unpaged: Value = serde_json::from_str(
            search_request(&browse(Some(3), None))
                .split_once('\n')
                .unwrap()
                .1,
        )
        .unwrap();
        assert!(
            unpaged.get("from").is_none(),
            "not a page: no window is named"
        );
    }
}
