//! `EtcdSource` seen through the `Driver` trait.

use crate::grammar::quote;
use crate::pager::{self, Rows};
use crate::session::{EtcdSource, Session};
use crate::{shape, wire};
use arrow::array::RecordBatch;
use arrow::datatypes::SchemaRef;
use async_trait::async_trait;
use dbconn::{
    Browse, Capabilities, ColumnInfo, ConstraintInfo, Cursor, CursorCancel, DatabaseInfo, DbError,
    DbResult, Driver, IndexInfo, InfoField, RelationInfo, RelationKind, RelationshipInfo,
    ResultStream, RowEdits, SchemaInfo, ServerInfo, ServerProcesses, TriggerInfo, TxStep,
    UniqueKeyInfo,
};
use std::collections::BTreeMap;
use std::sync::Arc;

/// The one schema. It is the whole keyspace, so it is also what other databases call the database.
pub const SCHEMA: &str = "keys";
/// Keys that belong to no group.
pub const ROOT: &str = "(root)";
/// Every key, for a keyspace too big to group.
pub const ALL: &str = "(all)";
/// The most keys read to find the groups, and the most groups listed.
pub const SCAN_CAP: usize = 50_000;
pub const MAX_GROUPS: usize = 500;
const SCAN_PAGE: u64 = 5_000;

#[async_trait]
impl Driver for EtcdSource {
    async fn server_info(&self) -> DbResult<ServerInfo> {
        Ok(ServerInfo::new("etcd", self.session.version.clone()))
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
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

    /// Prefix groups: the first path segment of each key. Found by paging `keys_only` ranges
    /// at one revision, so a write mid-scan does not skew the counts. Past [`SCAN_CAP`] keys the
    /// keyspace is not grouped and the one relation is [`ALL`] (see `table_info`).
    async fn relations(&self, schema: &str) -> DbResult<Vec<RelationInfo>> {
        if schema != SCHEMA {
            return Ok(Vec::new());
        }
        let session = &self.session;
        let mut groups: BTreeMap<Vec<u8>, i64> = BTreeMap::new();
        let mut root = 0i64;
        let mut total = 0usize;
        let mut next = vec![0u8];
        let mut revision = 0;
        loop {
            let want = SCAN_PAGE.min((SCAN_CAP + 1 - total) as u64);
            let page = session
                .range(&next, Some(&[0]), Some(want), revision, true)
                .await?;
            if revision == 0 {
                revision = page.revision;
            }
            for kv in &page.kvs {
                total += 1;
                match wire::group_of(&kv.key) {
                    Some(group) => *groups.entry(group.to_vec()).or_default() += 1,
                    None => root += 1,
                }
            }
            if total > SCAN_CAP {
                return Ok(vec![relation(ALL, None)]);
            }
            match page.kvs.last() {
                Some(last) if page.more => {
                    next = last.key.clone();
                    next.push(0);
                }
                _ => break,
            }
        }
        let mut out = Vec::new();
        if root > 0 {
            out.push(relation(ROOT, Some(root)));
        }
        for (group, count) in groups.into_iter().take(MAX_GROUPS) {
            // Only text groups are made by `group_of`.
            out.push(relation(&String::from_utf8_lossy(&group), Some(count)));
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    /// The same six columns for every relation. A name that no relation could have — a group
    /// always ends in `/`, and the other two are `(root)` and `(all)` — has none.
    async fn columns(&self, schema: &str, relation: &str) -> DbResult<Vec<ColumnInfo>> {
        let is_relation =
            schema == SCHEMA && (relation == ROOT || relation == ALL || relation.ends_with('/'));
        Ok(if is_relation {
            shape::columns()
        } else {
            Vec::new()
        })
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

    /// Says what a relation is made of, and — for [`ALL`] — why it is not grouped.
    async fn table_info(&self, _schema: &str, relation: &str) -> DbResult<Vec<InfoField>> {
        Ok(match relation {
            ALL => vec![
                InfoField {
                    label: "Grouping".into(),
                    value: format!(
                        "not grouped: the keyspace has more than {SCAN_CAP} keys, so this relation is every key"
                    ),
                },
                InfoField {
                    label: "Filter".into(),
                    value: "a key prefix".into(),
                },
            ],
            ROOT => vec![InfoField {
                label: "Keys".into(),
                value: "those with no `/` after their first segment".into(),
            }],
            group => vec![InfoField {
                label: "Key prefix".into(),
                value: group.to_string(),
            }],
        })
    }

    async fn query(&self, statement: &str, batch_rows: usize) -> DbResult<Box<dyn ResultStream>> {
        let rows = pager::open(&self.session, statement, batch_rows).await?;
        Ok(Box::new(Stream { rows }))
    }

    /// `get <prefix> --prefix`, where the prefix is the group's name followed by `filter` (an
    /// additional key prefix inside the group). `(root)` adds `--root`; `(all)` has no prefix of its
    /// own. `order` and `keys` are dropped: a range is in key order and cannot be asked for another.
    /// `offset` is dropped too: a range starts at a key, and `get` has no flag that skips rows.
    fn browse(&self, what: &Browse<'_>) -> String {
        statement_for(what)
    }

    /// The statements for a grid's changes; see `edits.rs`. No I/O.
    async fn write_rows(&self, edits: &RowEdits) -> DbResult<Vec<String>> {
        crate::edits::statements(edits)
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

    /// etcd has transactions (`/v3/kv/txn`) but a session cannot hold one open: a txn is one
    /// request carrying its comparisons and operations. `cancel` aborts the HTTP request, which
    /// closes its connection; whether the server finishes a write it has begun is up to it, so
    /// `cancel_stops_the_statement` is false.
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
            // A range starts at a key, not at a row number; the reader drops the rows before the page.
            browse_skips_rows: false,
        }
    }

    async fn transaction(&self, step: &TxStep) -> DbResult<()> {
        let _ = step;
        Err(DbError::new(
            "etcd has no transaction a session can hold open: a txn is a single request that carries its own comparisons",
        ))
    }
}

/// The key prefix a relation plus a filter stand for: the group's name followed by `filter`
/// (an additional prefix inside it). `(root)` and `(all)` have no prefix of their own. A browse
/// and a watch of the same tab read the same keys because both use this.
pub fn key_prefix(relation: &str, filter: &str) -> String {
    let base = match relation {
        ALL | ROOT => "",
        group => group,
    };
    format!("{base}{}", filter.trim())
}

/// The statement a browse is, without needing a connection.
fn statement_for(what: &Browse<'_>) -> String {
    let mut s = format!(
        "get {} --prefix",
        quote(&key_prefix(what.relation, what.filter.unwrap_or_default()))
    );
    if what.relation == ROOT {
        s.push_str(" --root");
    }
    if let Some(rows) = what.limit {
        s.push_str(&format!(" --limit {rows}"));
    }
    s
}

fn relation(name: &str, rows: Option<i64>) -> RelationInfo {
    RelationInfo {
        schema: SCHEMA.into(),
        name: name.into(),
        kind: RelationKind::Table,
        estimated_rows: rows,
    }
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
        self.rows.close();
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

    fn browse(relation: &str, filter: Option<&str>, limit: Option<u32>) -> String {
        browse_from(relation, filter, limit, None)
    }

    fn browse_from(
        relation: &str,
        filter: Option<&str>,
        limit: Option<u32>,
        offset: Option<u64>,
    ) -> String {
        let what = Browse {
            schema: SCHEMA,
            relation,
            filter,
            order: None,
            keys: &[],
            limit,
            offset,
        };
        statement_for(&what)
    }

    /// The offset changes nothing here, which is what the capability says.
    #[test]
    fn a_page_is_the_get_it_would_be_without_an_offset() {
        assert_eq!(
            browse_from("/registry/", None, None, Some(100)),
            r#"get "/registry/" --prefix"#
        );
    }

    #[test]
    fn a_group_browses_as_a_prefix_get_that_parses_back() {
        let s = browse("/registry/", None, None);
        assert_eq!(s, r#"get "/registry/" --prefix"#);
        let lines = crate::grammar::parse(&s).unwrap();
        assert_eq!(lines.len(), 1);
        assert_eq!(
            browse("a/", Some("x y"), Some(3)),
            r#"get "a/x y" --prefix --limit 3"#
        );
        assert_eq!(browse(ROOT, Some("p"), None), r#"get "p" --prefix --root"#);
        assert_eq!(browse(ALL, None, None), r#"get "" --prefix"#);
    }
}
