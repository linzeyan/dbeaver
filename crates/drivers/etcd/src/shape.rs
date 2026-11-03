//! Rows of keys as Arrow, and the six fixed columns.

use crate::wire::{Kv, display};
use arrow::array::{ArrayRef, Int64Array, RecordBatch, StringArray};
use arrow::datatypes::{DataType, Field, Schema, SchemaRef};
use dbconn::{ColumnInfo, DbError, DbResult};
use std::sync::Arc;

/// Field metadata on `key` or `value` when some of what it holds is not UTF-8 and is shown as
/// `0x…` hex, so a grid can present the column as binary.
///
/// It is decided from the first page of a result (the schema is fixed before the later pages are
/// read), so bytes that first turn up on a later page are shown as hex without the mark.
pub const BYTES_AS_HEX: &str = "dbclient.bytes_as_hex";

#[cfg(test)]
pub const COLUMNS: [&str; 6] = [
    "key",
    "value",
    "version",
    "create_revision",
    "mod_revision",
    "lease",
];

pub fn is_text(bytes: &[u8]) -> bool {
    std::str::from_utf8(bytes).is_ok()
}

pub fn schema_for(first_page: &[Kv]) -> SchemaRef {
    let hex_key = first_page.iter().any(|kv| !is_text(&kv.key));
    let hex_value = first_page.iter().any(|kv| !is_text(&kv.value));
    let text = |name: &str, nullable: bool, hex: bool| {
        let field = Field::new(name, DataType::Utf8, nullable);
        if hex {
            field.with_metadata([(BYTES_AS_HEX.to_string(), "true".to_string())].into())
        } else {
            field
        }
    };
    Arc::new(Schema::new(vec![
        text("key", false, hex_key),
        text("value", false, hex_value),
        Field::new("version", DataType::Int64, false),
        Field::new("create_revision", DataType::Int64, false),
        Field::new("mod_revision", DataType::Int64, false),
        Field::new("lease", DataType::Int64, false),
    ]))
}

pub fn batch(schema: &SchemaRef, rows: &[Kv]) -> DbResult<RecordBatch> {
    let keys: Vec<String> = rows.iter().map(|r| display(&r.key)).collect();
    let values: Vec<String> = rows.iter().map(|r| display(&r.value)).collect();
    let ints = |f: fn(&Kv) -> i64| -> ArrayRef {
        Arc::new(Int64Array::from_iter_values(rows.iter().map(f)))
    };
    let columns: Vec<ArrayRef> = vec![
        Arc::new(StringArray::from(keys)),
        Arc::new(StringArray::from(values)),
        ints(|r| r.version),
        ints(|r| r.create_revision),
        ints(|r| r.mod_revision),
        ints(|r| r.lease),
    ];
    RecordBatch::try_new(schema.clone(), columns).map_err(|e| DbError::new(e.to_string()))
}

/// A one-row answer for `put` and `del`.
pub fn single(columns: &[(&str, Cell)]) -> (SchemaRef, RecordBatch) {
    let schema = Arc::new(Schema::new(
        columns
            .iter()
            .map(|(name, cell)| {
                Field::new(
                    *name,
                    match cell {
                        Cell::Text(_) => DataType::Utf8,
                        Cell::Int(_) => DataType::Int64,
                    },
                    false,
                )
            })
            .collect::<Vec<_>>(),
    ));
    let arrays: Vec<ArrayRef> = columns
        .iter()
        .map(|(_, cell)| -> ArrayRef {
            match cell {
                Cell::Text(t) => Arc::new(StringArray::from(vec![t.clone()])),
                Cell::Int(n) => Arc::new(Int64Array::from(vec![*n])),
            }
        })
        .collect();
    let batch = RecordBatch::try_new(schema.clone(), arrays).expect("columns of one row each");
    (schema, batch)
}

pub enum Cell {
    Text(String),
    Int(i64),
}

pub fn columns() -> Vec<ColumnInfo> {
    let spec = [
        ("key", "text"),
        ("value", "text"),
        ("version", "int64"),
        ("create_revision", "int64"),
        ("mod_revision", "int64"),
        ("lease", "int64"),
    ];
    spec.iter()
        .enumerate()
        .map(|(i, (name, ty))| ColumnInfo {
            name: (*name).into(),
            data_type: (*ty).into(),
            nullable: false,
            position: i as i32 + 1,
            is_primary_key: i == 0,
            default_value: None,
            computed: None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kv(key: &[u8], value: &[u8]) -> Kv {
        Kv {
            key: key.to_vec(),
            value: value.to_vec(),
            version: 1,
            create_revision: 2,
            mod_revision: 3,
            lease: 0,
        }
    }

    #[test]
    fn text_rows_carry_no_hex_mark_and_binary_ones_do() {
        let plain = schema_for(&[kv(b"a", b"b")]);
        assert!(plain.field(0).metadata().is_empty() && plain.field(1).metadata().is_empty());
        let odd = schema_for(&[kv(b"a", &[0xFF, 0x01])]);
        assert!(odd.field(0).metadata().is_empty());
        assert_eq!(
            odd.field(1)
                .metadata()
                .get(BYTES_AS_HEX)
                .map(String::as_str),
            Some("true")
        );
    }

    #[test]
    fn a_batch_has_the_six_columns() {
        let rows = [kv(b"a", &[0xFF]), kv(b"b", b"v")];
        let schema = schema_for(&rows);
        let b = batch(&schema, &rows).unwrap();
        assert_eq!((b.num_rows(), b.num_columns()), (2, 6));
        let names: Vec<_> = schema.fields().iter().map(|f| f.name().as_str()).collect();
        assert_eq!(names, COLUMNS);
        let value = b.column(1).as_any().downcast_ref::<StringArray>().unwrap();
        assert_eq!(value.value(0), "0xff");
    }

    #[test]
    fn only_the_key_is_primary() {
        let cols = columns();
        assert_eq!(
            cols.iter()
                .filter(|c| c.is_primary_key)
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>(),
            ["key"]
        );
        assert_eq!(cols.len(), 6);
    }
}
