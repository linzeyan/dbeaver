//! Reading keys a page at a time, and the one-row answers of `put` and `del`.

use crate::grammar::{self, Command};
use crate::session::Session;
use crate::shape::{self, Cell};
use crate::wire::{self, Kv};
use arrow::array::RecordBatch;
use arrow::datatypes::SchemaRef;
use dbconn::{DbError, DbResult};
use serde_json::{Value, json};
use std::sync::Arc;

pub enum Rows {
    Keys(Box<Pager>),
    Once(SchemaRef, Option<RecordBatch>),
}

impl Rows {
    pub fn schema(&self) -> SchemaRef {
        match self {
            Rows::Keys(p) => p.schema.clone(),
            Rows::Once(schema, _) => schema.clone(),
        }
    }

    pub async fn next(&mut self) -> DbResult<Option<RecordBatch>> {
        match self {
            Rows::Keys(p) => p.next().await,
            Rows::Once(_, batch) => Ok(batch.take()),
        }
    }

    pub fn close(&mut self) {
        match self {
            Rows::Keys(p) => p.done = true,
            Rows::Once(_, batch) => *batch = None,
        }
    }
}

/// Ranges are ordered and a revision is a snapshot, so a page is "the next `batch_rows` keys
/// after the last one seen, as of the first page's revision": no offset to re-read, and a write
/// landing between two pages changes neither.
pub struct Pager {
    session: Arc<Session>,
    pub schema: SchemaRef,
    first: Option<Vec<Kv>>,
    next_key: Vec<u8>,
    range_end: Option<Vec<u8>>,
    revision: i64,
    remaining: Option<u64>,
    batch_rows: u64,
    root_only: bool,
    done: bool,
}

impl Pager {
    async fn open(
        session: &Arc<Session>,
        key: &str,
        prefix: bool,
        limit: Option<u64>,
        rev: Option<i64>,
        root_only: bool,
        batch_rows: usize,
    ) -> DbResult<Self> {
        let (start, range_end) = if prefix {
            let (s, e) = wire::prefix_range(key.as_bytes());
            (s, Some(e))
        } else {
            (key.as_bytes().to_vec(), None)
        };
        let mut pager = Pager {
            session: session.clone(),
            schema: shape::schema_for(&[]),
            first: None,
            next_key: start,
            // A prefix over the whole keyspace is `[\0, \0)`, which the server reads as "to the end".
            range_end,
            revision: rev.unwrap_or(0),
            remaining: limit,
            batch_rows: batch_rows.max(1) as u64,
            root_only,
            done: false,
        };
        let first = pager.read_page().await?;
        pager.schema = shape::schema_for(&first);
        pager.first = Some(first);
        Ok(pager)
    }

    /// The next non-empty page (or an empty one at the end), advancing the position.
    async fn read_page(&mut self) -> DbResult<Vec<Kv>> {
        let mut out: Vec<Kv> = Vec::new();
        while !self.done && out.is_empty() {
            let want = match self.remaining {
                Some(0) => {
                    self.done = true;
                    break;
                }
                Some(n) => n.min(self.batch_rows),
                None => self.batch_rows,
            };
            let page = self
                .session
                .range(
                    &self.next_key,
                    self.range_end.as_deref(),
                    Some(want),
                    self.revision,
                    false,
                )
                .await?;
            if self.revision == 0 {
                self.revision = page.revision;
            }
            match page.kvs.last() {
                Some(last) => {
                    self.next_key = last.key.clone();
                    self.next_key.push(0);
                }
                None => self.done = true,
            }
            // A single key has no range to continue.
            if self.range_end.is_none() || !page.more {
                self.done = true;
            }
            let kept = page
                .kvs
                .into_iter()
                .filter(|kv| !self.root_only || wire::group_of(&kv.key).is_none());
            for kv in kept {
                out.push(kv);
            }
            if let Some(n) = self.remaining.as_mut() {
                *n = n.saturating_sub(out.len() as u64);
            }
        }
        Ok(out)
    }

    async fn next(&mut self) -> DbResult<Option<RecordBatch>> {
        let page = match self.first.take() {
            Some(page) => page,
            None => self.read_page().await?,
        };
        if page.is_empty() {
            self.done = true;
            return Ok(None);
        }
        Ok(Some(shape::batch(&self.schema, &page)?))
    }
}

/// Opens `statement`. Every line but the last runs for its effect (a `get` there is only
/// checked, not run); the last line's answer is the result.
pub async fn open(session: &Arc<Session>, statement: &str, batch_rows: usize) -> DbResult<Rows> {
    let lines = grammar::parse(statement)?;
    let (last, before) = lines.split_last().expect("parse never returns no lines");
    for line in before {
        if !matches!(line.command, Command::Get { .. }) {
            run_write(session, &line.command)
                .await
                .map_err(|e| e.at_position(position_of(statement, line.at)))?;
        }
    }
    match &last.command {
        Command::Get {
            key,
            prefix,
            limit,
            rev,
            root,
        } => Ok(Rows::Keys(Box::new(
            Pager::open(session, key, *prefix, *limit, *rev, *root, batch_rows)
                .await
                .map_err(|e| e.at_position(position_of(statement, last.at)))?,
        ))),
        write => {
            let (schema, batch) = run_write(session, write)
                .await
                .map_err(|e| e.at_position(position_of(statement, last.at)))?;
            Ok(Rows::Once(schema, Some(batch)))
        }
    }
}

fn position_of(text: &str, line: usize) -> Option<u32> {
    if !text.contains('\n') {
        return None;
    }
    let mut offset: u32 = 1;
    for (n, current) in text.split('\n').enumerate() {
        if n + 1 == line {
            return Some(offset);
        }
        offset += current.chars().count() as u32 + 1;
    }
    None
}

async fn run_write(
    session: &Arc<Session>,
    command: &Command,
) -> DbResult<(SchemaRef, RecordBatch)> {
    match command {
        Command::Put {
            key,
            value,
            keep_lease,
        } => {
            let mut body =
                json!({"key": wire::enc(key.as_bytes()), "value": wire::enc(value.as_bytes())});
            if *keep_lease {
                body["ignore_lease"] = json!(true);
            }
            let response = session.call("/v3/kv/put", body).await?;
            Ok(shape::single(&[
                ("result", Cell::Text("OK".into())),
                ("revision", Cell::Int(wire::header_revision(&response))),
            ]))
        }
        Command::Del { key, prefix } => {
            let mut body = json!({"key": wire::enc(key.as_bytes())});
            if *prefix {
                body["range_end"] = Value::String(wire::enc(&wire::range_end(key.as_bytes())));
            }
            let response = session.call("/v3/kv/deleterange", body).await?;
            Ok(shape::single(&[
                ("deleted", Cell::Int(wire::num(&response, "deleted"))),
                ("revision", Cell::Int(wire::header_revision(&response))),
            ]))
        }
        Command::Get { .. } => Err(DbError::new("a get is read, not run")),
    }
}
