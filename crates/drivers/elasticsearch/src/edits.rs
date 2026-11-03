//! A grid's pending changes, as console-form requests.
//!
//! The key of a row is its `_id`, nothing else: that is the only thing Elasticsearch
//! addresses a document by. Cell text is turned into JSON by the column's mapped type — `42`
//! into a number in a `long`, text kept as text in a `keyword` — and a cell that cannot be
//! (`abc` in a `long`) refuses the whole batch, with nothing sent.

use crate::grammar::segment;
use crate::shape::{EXTRA, Field, ID, Kind};
use dbconn::{DbError, EditedCell, RowEdits};
use serde_json::{Map, Value, json};

/// `?refresh=wait_for` so the grid's reload after an edit sees it.
const REFRESH: &str = "refresh=wait_for";

pub fn statements(edits: &RowEdits, fields: &[Field]) -> Result<Vec<String>, DbError> {
    let index = segment(&edits.relation);
    let mut out = Vec::new();

    for delete in &edits.deletes {
        let id = key_of(&delete.key)?;
        out.push(format!("DELETE /{index}/_doc/{}?{REFRESH}", segment(&id)));
    }
    for update in &edits.updates {
        let id = key_of(&update.key)?;
        let doc = document(&update.set, fields, false)?;
        out.push(format!(
            "POST /{index}/_update/{}?{REFRESH}\n{}",
            segment(&id),
            json!({"doc": doc})
        ));
    }
    for insert in &edits.inserts {
        let chosen = insert
            .set
            .iter()
            .find(|c| c.column == ID)
            .and_then(|c| c.value.as_deref())
            .filter(|v| !v.is_empty());
        let doc = document(&insert.set, fields, true)?;
        match chosen {
            // `_create` rather than `_doc`: an `_id` the user typed that already exists
            // is a refusal, not a silent overwrite of someone else's document.
            Some(id) => out.push(format!(
                "PUT /{index}/_create/{}?{REFRESH}\n{doc}",
                segment(id)
            )),
            None => out.push(format!("POST /{index}/_doc?{REFRESH}\n{doc}")),
        }
    }
    Ok(out)
}

fn key_of(key: &[EditedCell]) -> Result<String, DbError> {
    match key {
        [cell] if cell.column == ID => cell
            .value
            .clone()
            .filter(|v| !v.is_empty())
            .ok_or_else(|| DbError::new("that row has no _id, so it cannot be addressed")),
        _ => Err(DbError::new(
            "a document is addressed by its _id alone; this row's key is something else",
        )),
    }
}

/// The `_source` the cells describe. A dotted column name becomes nested objects, which is
/// what the mapping it came from was flattened out of.
fn document(cells: &[EditedCell], fields: &[Field], inserting: bool) -> Result<Value, DbError> {
    let mut root = Map::new();
    for cell in cells {
        if cell.column == ID {
            if inserting {
                continue; // it names the document, it is not in it
            }
            return Err(DbError::new("a document's _id cannot be changed"));
        }
        if cell.column == EXTRA {
            return Err(DbError::new(
                "_source_extra is what the grid could not place in a column; edit the fields themselves",
            ));
        }
        let Some(field) = fields.iter().find(|f| f.path == cell.column) else {
            return Err(DbError::new(format!(
                "{} is not in the index's mapping, so there is no type to write it as",
                cell.column
            )));
        };
        let value = match cell.value.as_deref() {
            None => Value::Null,
            Some(text) => typed(field, text)?,
        };
        insert_path(&mut root, &cell.column, value);
    }
    Ok(Value::Object(root))
}

fn insert_path(root: &mut Map<String, Value>, path: &str, value: Value) {
    match path.split_once('.') {
        None => {
            root.insert(path.to_string(), value);
        }
        Some((head, rest)) => {
            let child = root
                .entry(head.to_string())
                .and_modify(|v| {
                    if !v.is_object() {
                        *v = Value::Object(Map::new());
                    }
                })
                .or_insert_with(|| Value::Object(Map::new()));
            if let Value::Object(map) = child {
                insert_path(map, rest, value);
            }
        }
    }
}

fn typed(field: &Field, text: &str) -> Result<Value, DbError> {
    let refuse = |what: &str| {
        DbError::new(format!(
            "{} is a {} field and `{}` is not {what}",
            field.path,
            field.es_type,
            text.chars().take(40).collect::<String>()
        ))
    };
    match field.kind {
        Kind::Text | Kind::Date => Ok(Value::String(text.to_string())),
        Kind::Int => text
            .trim()
            .parse::<i64>()
            .map(Value::from)
            .map_err(|_| refuse("a whole number")),
        Kind::Float => text
            .trim()
            .parse::<f64>()
            .ok()
            .and_then(serde_json::Number::from_f64)
            .map(Value::Number)
            .ok_or_else(|| refuse("a number")),
        Kind::Bool => match text.trim() {
            "true" => Ok(Value::Bool(true)),
            "false" => Ok(Value::Bool(false)),
            _ => Err(refuse("true or false")),
        },
        Kind::Json => serde_json::from_str(text).map_err(|_| refuse("JSON")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shape::mapping_kind;
    use dbconn::{RowDelete, RowInsert, RowUpdate};

    fn field(path: &str, ty: &str) -> Field {
        Field {
            path: path.into(),
            es_type: ty.into(),
            kind: mapping_kind(ty),
        }
    }

    fn cell(column: &str, value: Option<&str>) -> EditedCell {
        EditedCell {
            column: column.into(),
            value: value.map(str::to_string),
        }
    }

    fn edits(
        updates: Vec<RowUpdate>,
        inserts: Vec<RowInsert>,
        deletes: Vec<RowDelete>,
    ) -> RowEdits {
        RowEdits {
            schema: "indices".into(),
            relation: "my index".into(),
            updates,
            inserts,
            deletes,
        }
    }

    fn fields() -> Vec<Field> {
        vec![
            field("n", "long"),
            field("label", "keyword"),
            field("a.b", "boolean"),
            field("geo", "geo_point"),
        ]
    }

    #[test]
    fn an_update_is_a_partial_doc_typed_by_the_mapping() {
        let e = edits(
            vec![RowUpdate {
                key: vec![cell("_id", Some("a/1"))],
                set: vec![
                    cell("n", Some("42")),
                    cell("label", None),
                    cell("a.b", Some("true")),
                    cell("geo", Some(r#"{"lat":1,"lon":2}"#)),
                ],
            }],
            vec![],
            vec![],
        );
        let got = statements(&e, &fields()).unwrap();
        assert_eq!(got.len(), 1);
        // Compared as JSON: key order in the text depends on serde_json's features, which
        // other crates in the workspace may turn on.
        let (head, body) = got[0].split_once('\n').unwrap();
        assert_eq!(head, format!("POST /my%20index/_update/a%2F1?{REFRESH}"));
        let body: Value = serde_json::from_str(body).unwrap();
        assert_eq!(
            body,
            json!({"doc": {"a": {"b": true}, "geo": {"lat": 1, "lon": 2}, "label": null, "n": 42}})
        );
    }

    #[test]
    fn an_insert_posts_a_document_or_creates_one_at_a_chosen_id() {
        let e = edits(
            vec![],
            vec![
                RowInsert {
                    set: vec![cell("n", Some("1"))],
                },
                RowInsert {
                    set: vec![cell("_id", Some("x")), cell("n", Some("2"))],
                },
            ],
            vec![],
        );
        let got = statements(&e, &fields()).unwrap();
        assert_eq!(
            got[0],
            format!("POST /my%20index/_doc?{REFRESH}\n{{\"n\":1}}")
        );
        assert_eq!(
            got[1],
            format!("PUT /my%20index/_create/x?{REFRESH}\n{{\"n\":2}}")
        );
    }

    #[test]
    fn a_delete_addresses_the_id() {
        let e = edits(
            vec![],
            vec![],
            vec![RowDelete {
                key: vec![cell("_id", Some("7"))],
            }],
        );
        assert_eq!(
            statements(&e, &fields()).unwrap(),
            vec![format!("DELETE /my%20index/_doc/7?{REFRESH}")]
        );
    }

    #[test]
    fn what_cannot_be_written_refuses_the_whole_batch() {
        let bad = |set: Vec<EditedCell>, key: Vec<EditedCell>| {
            statements(
                &edits(vec![RowUpdate { key, set }], vec![], vec![]),
                &fields(),
            )
            .unwrap_err()
            .to_string()
        };
        let id = || vec![cell("_id", Some("1"))];
        assert!(bad(vec![cell("n", Some("abc"))], id()).contains("whole number"));
        assert!(bad(vec![cell("a.b", Some("yes"))], id()).contains("true or false"));
        assert!(bad(vec![cell("nope", Some("1"))], id()).contains("not in the index's mapping"));
        assert!(bad(vec![cell("_id", Some("2"))], id()).contains("cannot be changed"));
        assert!(bad(vec![cell("_source_extra", Some("{}"))], id()).contains("_source_extra"));
        assert!(bad(vec![cell("n", Some("1"))], vec![cell("n", Some("1"))]).contains("_id alone"));
    }
}
