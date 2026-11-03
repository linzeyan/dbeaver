//! The statements the DDL sheets preview. Written, never run: what comes back goes to the
//! server through `driver().query` under the lane, after somebody has read it.

use crate::Connection;
use dbconn::{DbError, DbResult};

fn dialect(conn: &Connection) -> DbResult<&'static dbsql::Dialect> {
    conn.dialect()
        .ok_or_else(|| DbError::new("this build does not write DDL for this database"))
}

/// One column of the New Table form, as the front end holds it. `kind` is a
/// [`dbddl::ColumnKind::word`] spelling.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
pub struct NewColumnRequest {
    pub name: String,
    pub kind: String,
    pub nullable: bool,
    /// Absent means no default; an empty default would write `DEFAULT` with nothing after it.
    pub default: Option<String>,
    pub primary_key: bool,
}

impl NewColumnRequest {
    pub fn into_column(self) -> DbResult<dbddl::NewColumn> {
        Ok(dbddl::NewColumn {
            kind: dbddl::ColumnKind::parse(&self.kind)?,
            name: self.name,
            nullable: self.nullable,
            default: self.default,
            primary_key: self.primary_key,
        })
    }
}

/// The `CREATE TABLE` for a table described column by column.
pub fn new_table(
    conn: &Connection,
    schema: &str,
    name: &str,
    columns: Vec<NewColumnRequest>,
) -> DbResult<String> {
    let columns = columns
        .into_iter()
        .map(NewColumnRequest::into_column)
        .collect::<DbResult<Vec<_>>>()?;
    dbddl::new_table(dialect(conn)?, schema, name, &columns)
}

/// The statement for `change` (`"drop"`, `"truncate"` or `"rename"`) to a relation. The kind is
/// read from the driver rather than taken from the caller. `rename_to` is the new name for a rename.
pub async fn table_change(
    conn: &Connection,
    schema: &str,
    relation: &str,
    change: &str,
    rename_to: Option<&str>,
) -> DbResult<String> {
    let change = match (change, rename_to) {
        ("drop", _) => dbddl::TableChange::Drop,
        ("truncate", _) => dbddl::TableChange::Truncate,
        ("rename", Some(to)) if !to.is_empty() => dbddl::TableChange::Rename { to },
        ("rename", _) => return Err(DbError::new("a rename needs a new name")),
        _ => {
            return Err(DbError::new(format!(
                "{change:?} is not a change to a relation"
            )));
        }
    };
    let dialect = dialect(conn)?;
    let listed = conn.driver().relations(schema).await?;
    match listed.into_iter().find(|info| info.name == relation) {
        Some(info) => dbddl::table_change(dialect, &info, change),
        None => Err(DbError::new(format!("{schema}.{relation} is not there"))),
    }
}

/// The statement for `change` (`"create"` or `"drop"`) to a whole database. Nothing is read first.
pub fn database_change(conn: &Connection, change: &str, name: &str) -> DbResult<String> {
    if name.is_empty() {
        return Err(DbError::new("a database needs a name"));
    }
    let change = match change {
        "create" => dbddl::DatabaseChange::Create { name },
        "drop" => dbddl::DatabaseChange::Drop { name },
        _ => {
            return Err(DbError::new(format!(
                "{change:?} is not a change to a database"
            )));
        }
    };
    dbddl::database_change(dialect(conn)?, change)
}

/// Runs one statement the sheet showed, under the lane. `in_transaction` runs the session's
/// `before_statement` first, so that in manual-commit mode the change joins the open transaction;
/// database changes pass `false`, because they cannot run inside one.
pub async fn apply(conn: &Connection, sql: &str, in_transaction: bool) -> DbResult<()> {
    let _lane = conn.lane().await;
    if in_transaction {
        conn.session()
            .before_statement(conn.driver().as_ref())
            .await?;
    }
    let mut stream = conn.driver().query(sql, 1024).await?;
    while stream.next_batch().await?.is_some() {}
    Ok(())
}

// ---- columns, indexes, constraints (Phase 14) ---------------------------------------------------

/// The dialect, and the relation as the driver lists it. The kind is read from the server rather
/// than taken from the caller, so a view is refused by the core where the statement would be.
async fn listed(
    conn: &Connection,
    schema: &str,
    relation: &str,
) -> DbResult<(&'static dbsql::Dialect, dbconn::RelationInfo)> {
    let dialect = dialect(conn)?;
    let all = conn.driver().relations(schema).await?;
    match all.into_iter().find(|info| info.name == relation) {
        Some(info) => Ok((dialect, info)),
        None => Err(DbError::new(format!("{schema}.{relation} is not there"))),
    }
}

/// What an alteration does to a column's default. Three tagged answers rather than a nullable
/// string: a null would have to mean both "leave it" and "take it away".
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DefaultRequest {
    #[default]
    Keep,
    Drop,
    Set(String),
}

/// One change to one column, as the front ends hold it. An absent `kind` or `nullable` on an
/// alteration leaves that property alone.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(tag = "change", rename_all = "snake_case")]
pub enum ColumnChangeRequest {
    Add {
        column: NewColumnRequest,
    },
    Drop {
        name: String,
    },
    Rename {
        name: String,
        to: String,
    },
    Alter {
        name: String,
        #[serde(default)]
        kind: Option<String>,
        #[serde(default)]
        nullable: Option<bool>,
        #[serde(default)]
        default: DefaultRequest,
    },
}

/// The statement for one change to a column of a relation that is there.
pub async fn column_change(
    conn: &Connection,
    schema: &str,
    relation: &str,
    change: &ColumnChangeRequest,
) -> DbResult<String> {
    let added = match change {
        ColumnChangeRequest::Add { column } => Some(column.clone().into_column()?),
        _ => None,
    };
    let altered = match change {
        ColumnChangeRequest::Alter {
            kind: Some(kind), ..
        } => Some(dbddl::ColumnKind::parse(kind)?),
        _ => None,
    };
    let change = match (change, &added) {
        (ColumnChangeRequest::Add { .. }, Some(column)) => dbddl::ColumnChange::Add(column),
        (ColumnChangeRequest::Drop { name }, _) => dbddl::ColumnChange::Drop { name },
        (ColumnChangeRequest::Rename { name, to }, _) => dbddl::ColumnChange::Rename { name, to },
        (
            ColumnChangeRequest::Alter {
                name,
                nullable,
                default,
                ..
            },
            _,
        ) => dbddl::ColumnChange::Alter {
            name,
            kind: altered,
            nullable: *nullable,
            default: match default {
                DefaultRequest::Keep => dbddl::DefaultChange::Keep,
                DefaultRequest::Drop => dbddl::DefaultChange::Drop,
                DefaultRequest::Set(value) => dbddl::DefaultChange::Set(value),
            },
        },
        (ColumnChangeRequest::Add { .. }, None) => unreachable!("an add always builds a column"),
    };
    let (dialect, info) = listed(conn, schema, relation).await?;
    dbddl::column_change(dialect, &info, change)
}

/// An index that does not exist yet. Absent `method` takes the server's default.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
pub struct NewIndexRequest {
    pub name: String,
    pub columns: Vec<String>,
    #[serde(default)]
    pub unique: bool,
    #[serde(default)]
    pub method: Option<String>,
}

/// One change to one index.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(tag = "change", rename_all = "snake_case")]
pub enum IndexChangeRequest {
    Create { index: NewIndexRequest },
    Drop { name: String },
}

/// The statement for making or removing an index of a relation.
pub async fn index_change(
    conn: &Connection,
    schema: &str,
    relation: &str,
    change: &IndexChangeRequest,
) -> DbResult<String> {
    let created = match change {
        IndexChangeRequest::Create { index } => Some(dbddl::NewIndex {
            name: index.name.clone(),
            columns: index.columns.clone(),
            unique: index.unique,
            method: index.method.clone(),
        }),
        IndexChangeRequest::Drop { .. } => None,
    };
    let change = match (change, &created) {
        (IndexChangeRequest::Create { .. }, Some(index)) => dbddl::IndexChange::Create(index),
        (IndexChangeRequest::Drop { name }, _) => dbddl::IndexChange::Drop { name },
        (IndexChangeRequest::Create { .. }, None) => {
            unreachable!("a create always builds an index")
        }
    };
    let (dialect, info) = listed(conn, schema, relation).await?;
    dbddl::index_change(dialect, &info, change)
}

/// Which of the three sorts a constraint statement is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConstraintSortRequest {
    Unique,
    Check,
    ForeignKey,
}

impl From<ConstraintSortRequest> for dbddl::ConstraintSort {
    fn from(sort: ConstraintSortRequest) -> Self {
        match sort {
            ConstraintSortRequest::Unique => dbddl::ConstraintSort::Unique,
            ConstraintSortRequest::Check => dbddl::ConstraintSort::Check,
            ConstraintSortRequest::ForeignKey => dbddl::ConstraintSort::ForeignKey,
        }
    }
}

/// A constraint that does not exist yet. `on_delete`/`on_update` are
/// [`dbddl::ReferentialAction::word`] spellings; absent is `NO ACTION`.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(tag = "sort", rename_all = "snake_case")]
pub enum NewConstraintRequest {
    Unique {
        name: String,
        columns: Vec<String>,
    },
    Check {
        name: String,
        expression: String,
    },
    ForeignKey {
        name: String,
        columns: Vec<String>,
        #[serde(default)]
        other_schema: String,
        other_table: String,
        other_columns: Vec<String>,
        #[serde(default)]
        on_delete: Option<String>,
        #[serde(default)]
        on_update: Option<String>,
    },
}

fn rule(word: Option<&str>) -> DbResult<dbddl::ReferentialAction> {
    match word {
        None => Ok(dbddl::ReferentialAction::NoAction),
        Some(word) => dbddl::ReferentialAction::parse(word),
    }
}

impl NewConstraintRequest {
    /// The constraint this describes, or a refusal naming what it asked for.
    pub fn into_constraint(&self) -> DbResult<dbddl::NewConstraint> {
        Ok(match self.clone() {
            NewConstraintRequest::Unique { name, columns } => {
                dbddl::NewConstraint::Unique { name, columns }
            }
            NewConstraintRequest::Check { name, expression } => {
                dbddl::NewConstraint::Check { name, expression }
            }
            NewConstraintRequest::ForeignKey {
                name,
                columns,
                other_schema,
                other_table,
                other_columns,
                on_delete,
                on_update,
            } => dbddl::NewConstraint::ForeignKey {
                name,
                columns,
                other_schema,
                other_table,
                other_columns,
                on_delete: rule(on_delete.as_deref())?,
                on_update: rule(on_update.as_deref())?,
            },
        })
    }
}

/// One change to one constraint.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(tag = "change", rename_all = "snake_case")]
pub enum ConstraintChangeRequest {
    Create {
        constraint: NewConstraintRequest,
    },
    Drop {
        name: String,
        sort: ConstraintSortRequest,
    },
}

/// The statement for adding or removing a constraint of a relation.
pub async fn constraint_change(
    conn: &Connection,
    schema: &str,
    relation: &str,
    change: &ConstraintChangeRequest,
) -> DbResult<String> {
    let created = match change {
        ConstraintChangeRequest::Create { constraint } => Some(constraint.into_constraint()?),
        ConstraintChangeRequest::Drop { .. } => None,
    };
    let change = match (change, &created) {
        (ConstraintChangeRequest::Create { .. }, Some(constraint)) => {
            dbddl::ConstraintChange::Create(constraint)
        }
        (ConstraintChangeRequest::Drop { name, sort }, _) => dbddl::ConstraintChange::Drop {
            name,
            sort: (*sort).into(),
        },
        (ConstraintChangeRequest::Create { .. }, None) => {
            unreachable!("a create always builds a constraint")
        }
    };
    let (dialect, info) = listed(conn, schema, relation).await?;
    dbddl::constraint_change(dialect, &info, change)
}
