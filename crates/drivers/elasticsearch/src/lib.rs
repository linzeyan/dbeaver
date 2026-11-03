//! Elasticsearch (and OpenSearch) through `dbhttp`.
//!
//! The model, as the navigator sees it: one schema, `indices`, whose relations are the
//! cluster's indices (tables) and aliases (views); a relation's columns are its mapping
//! flattened to dotted paths, behind a first column `_id` that is the primary key.
//!
//! The statement language is this driver's own, and `query`, `cursor` and `browse` all speak it:
//!
//! - `SELECT` / `SHOW` / `DESCRIBE` as the first word: Elasticsearch SQL, sent to `_sql`
//!   and paged with its own cursor.
//! - Anything else is Kibana console form: a first line `<METHOD> <path>`, then a JSON body.
//!   A `_search` is read as rows, one per hit; every other request answers one row with a
//!   single `response` column holding the JSON the server sent. A `_search` with
//!   aggregations, a `pit` or a `search_after` of its own is also answered raw, because
//!   rewriting a request the user has already paged by hand would be guessing.
//!
//! Paging a `_search` uses a point in time and `search_after` on `_shard_doc` (Elasticsearch
//! ≥ 7.12), which is what makes pages agree with each other while writes land. Where there
//! is no PIT (OpenSearch, or a `from` the user wrote) it falls back to `from`/`size`, which
//! stops at the server's 10,000-hit window; the result schema says so in its metadata under
//! [`NOTE`].
//!
//! `write_rows` follows the MongoDB driver's contract: it returns the statements that would
//! apply the edits (console form), and they go through `query` like anything else.

mod driver;
mod edits;
mod grammar;
mod pager;
mod session;
mod shape;

pub use session::ElasticSource;

/// Schema metadata key carrying a sentence about the result, such as the from/size limit.
pub const NOTE: &str = "dbclient.note";
