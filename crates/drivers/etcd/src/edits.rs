//! A grid's staged changes, as the statements that would apply them.
//!
//! Only `value` is something a row can change: the key is its name (renaming is a put under the
//! new name and a delete of the old, which is two edits and is made as two), and the other four
//! columns are what etcd recorded about the write. Every refusal happens before anything is
//! returned, so an edit that cannot be expressed costs a message and not half a write.
//!
//! Updates, then inserts, then deletes, the order `dbedit` sends SQL in.

use crate::grammar::quote;
use dbconn::{DbError, EditedCell, RowEdits};

fn refused(message: impl Into<String>) -> DbError {
    DbError::new(message)
}

pub fn statements(edits: &RowEdits) -> Result<Vec<String>, DbError> {
    let mut out = Vec::new();
    for update in &edits.updates {
        let key = named(&update.key)?;
        for cell in &update.set {
            match cell.column.as_str() {
                "value" => {
                    let value = value_of(cell)?;
                    // The lease stays: an edit in the grid changes the text, not what the key's
                    // lifetime is tied to, and a plain put would detach the key from its lease.
                    out.push(format!("put {} {} --keep-lease", quote(&key), quote(value)));
                }
                other => return Err(not_editable(other)),
            }
        }
    }
    for insert in &edits.inserts {
        let mut key = None;
        let mut value = None;
        for cell in &insert.set {
            match cell.column.as_str() {
                "key" => key = cell.value.as_deref().filter(|k| !k.is_empty()),
                "value" => value = Some(value_of(cell)?),
                // A column the grid fills in with a default is not an edit.
                other if cell.value.as_deref().is_none_or(|v| v.trim().is_empty()) => {
                    let _ = other;
                }
                other => return Err(not_editable(other)),
            }
        }
        let Some(key) = key else {
            return Err(refused("a new key needs a name in the key column"));
        };
        out.push(format!("put {} {}", quote(key), quote(value.unwrap_or(""))));
    }
    for delete in &edits.deletes {
        out.push(format!("del {}", quote(&named(&delete.key)?)));
    }
    Ok(out)
}

fn value_of(cell: &EditedCell) -> Result<&str, DbError> {
    cell.value.as_deref().ok_or_else(|| {
        refused("an etcd value cannot be NULL: set it to an empty value, or delete the row")
    })
}

fn not_editable(column: &str) -> DbError {
    match column {
        "key" => refused(
            "a key's name cannot be edited: add a row under the new name and delete this one",
        ),
        "version" | "create_revision" | "mod_revision" => refused(format!(
            "{column} is what etcd recorded about the last write, not something to set"
        )),
        "lease" => refused(
            "a key's lease is attached by granting one and putting with it, which this client does not do",
        ),
        other => refused(format!("{other} is not a column of this relation")),
    }
}

fn named(key: &[EditedCell]) -> Result<String, DbError> {
    match key {
        [cell] if cell.column == "key" => match cell.value.as_deref() {
            Some(name) if !name.is_empty() => Ok(name.to_string()),
            _ => Err(refused("the row has no key to address it by")),
        },
        _ => Err(refused(
            "an etcd row is addressed by its key and by nothing else",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbconn::{RowDelete, RowInsert, RowUpdate};

    fn cell(column: &str, value: Option<&str>) -> EditedCell {
        EditedCell {
            column: column.into(),
            value: value.map(str::to_string),
        }
    }

    fn edits() -> RowEdits {
        RowEdits {
            schema: "keys".into(),
            relation: "a/".into(),
            updates: vec![],
            inserts: vec![],
            deletes: vec![],
        }
    }

    #[test]
    fn an_update_puts_the_value_and_keeps_the_lease() {
        let mut e = edits();
        e.updates.push(RowUpdate {
            key: vec![cell("key", Some("a/k 1"))],
            set: vec![cell("value", Some("v \"q\""))],
        });
        assert_eq!(
            statements(&e).unwrap(),
            [r#"put "a/k 1" "v \"q\"" --keep-lease"#]
        );
    }

    #[test]
    fn insert_then_delete_in_that_order_after_updates() {
        let mut e = edits();
        e.deletes.push(RowDelete {
            key: vec![cell("key", Some("a/old"))],
        });
        e.inserts.push(RowInsert {
            set: vec![
                cell("key", Some("a/new")),
                cell("value", Some("x")),
                cell("lease", None),
            ],
        });
        e.updates.push(RowUpdate {
            key: vec![cell("key", Some("a/u"))],
            set: vec![cell("value", Some("y"))],
        });
        let s = statements(&e).unwrap();
        assert_eq!(s.len(), 3);
        assert!(
            s[0].starts_with("put \"a/u\"")
                && s[1] == r#"put "a/new" "x""#
                && s[2] == r#"del "a/old""#
        );
    }

    #[test]
    fn other_columns_are_refused_with_a_sentence() {
        for column in ["key", "version", "create_revision", "mod_revision", "lease"] {
            let mut e = edits();
            e.updates.push(RowUpdate {
                key: vec![cell("key", Some("a/k"))],
                set: vec![cell(column, Some("1"))],
            });
            let err = statements(&e).unwrap_err().to_string();
            assert!(err.len() > 20, "{column}: {err}");
        }
        let mut e = edits();
        e.inserts.push(RowInsert {
            set: vec![cell("key", Some("a/k")), cell("version", Some("3"))],
        });
        assert!(statements(&e).is_err());
    }

    #[test]
    fn a_null_value_or_a_nameless_key_is_refused() {
        let mut e = edits();
        e.updates.push(RowUpdate {
            key: vec![cell("key", Some("a/k"))],
            set: vec![cell("value", None)],
        });
        assert!(statements(&e).is_err());
        let mut e = edits();
        e.inserts.push(RowInsert {
            set: vec![cell("value", Some("x"))],
        });
        assert!(statements(&e).is_err());
        let mut e = edits();
        e.deletes.push(RowDelete {
            key: vec![cell("value", Some("x"))],
        });
        assert!(statements(&e).is_err());
    }
}
