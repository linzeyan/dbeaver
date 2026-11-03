//! Mappings and hits, as Arrow.
//!
//! A relation's columns are its mapping flattened to dotted paths (`address.city`), behind
//! `_id`. A hit becomes one row: each leaf of `_source` lands in the column with its path.
//! What cannot land goes to the trailing `_source_extra`, as JSON text keyed by path:
//!
//! - a field the mapping does not name (dynamic: false, or a mapping read before a write),
//! - a value the column's Arrow type cannot hold (`"n/a"` in a `long`, an array in a
//!   `boolean`) — kept rather than turned into NULL, because NULL would be a different claim.
//!
//! Text columns take any value: strings as they are, everything else as JSON text.

use crate::NOTE;
use arrow::array::{
    ArrayRef, BooleanBuilder, Float64Builder, Int64Builder, RecordBatch, StringBuilder,
    TimestampMillisecondBuilder,
};
use arrow::datatypes::{DataType, Field as ArrowField, Schema, SchemaRef, TimeUnit};
use dbconn::{DECLARED_NOT_NULL, DECLARED_TYPE, DbError, SHAPE_JSON, VALUE_SHAPE};
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::sync::Arc;

pub const ID: &str = "_id";
pub const EXTRA: &str = "_source_extra";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Text,
    Int,
    Float,
    Bool,
    Date,
    /// Text that is JSON: objects, nested documents, geo points, vectors.
    Json,
}

impl Kind {
    pub fn arrow(self) -> DataType {
        match self {
            Kind::Text | Kind::Json => DataType::Utf8,
            Kind::Int => DataType::Int64,
            Kind::Float => DataType::Float64,
            Kind::Bool => DataType::Boolean,
            Kind::Date => DataType::Timestamp(TimeUnit::Millisecond, Some("UTC".into())),
        }
    }
}

/// The Arrow kind of a mapping type. Unknown types are text: the value is shown, not hidden.
/// `unsigned_long` and `date_nanos` are text on purpose — an `i64` and a millisecond
/// timestamp would each lose part of what the server holds.
pub fn mapping_kind(es_type: &str) -> Kind {
    match es_type {
        "long" | "integer" | "short" | "byte" => Kind::Int,
        "double" | "float" | "half_float" | "scaled_float" => Kind::Float,
        "boolean" => Kind::Bool,
        "date" => Kind::Date,
        "nested" | "object" | "flattened" | "geo_point" | "geo_shape" | "point" | "shape"
        | "dense_vector" | "rank_features" | "join" => Kind::Json,
        _ => Kind::Text,
    }
}

/// The Arrow kind of a column type reported by Elasticsearch SQL.
fn sql_kind(sql_type: &str) -> Kind {
    match sql_type {
        "long" | "integer" | "short" | "byte" => Kind::Int,
        "double" | "float" | "half_float" | "scaled_float" => Kind::Float,
        "boolean" => Kind::Bool,
        "datetime" | "date" => Kind::Date,
        _ => Kind::Text,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    pub path: String,
    pub es_type: String,
    pub kind: Kind,
}

/// The leaves of every index's mapping in `response` (`GET /<index>/_mapping`), in path
/// order, the first index's type winning where indices disagree.
pub fn flatten_mappings(response: &Value) -> Vec<Field> {
    let mut seen: HashMap<String, Field> = HashMap::new();
    if let Some(indices) = response.as_object() {
        for body in indices.values() {
            if let Some(props) = body
                .pointer("/mappings/properties")
                .and_then(Value::as_object)
            {
                walk(props, "", &mut seen);
            }
        }
    }
    let mut fields: Vec<Field> = seen.into_values().collect();
    fields.sort_by(|a, b| a.path.cmp(&b.path));
    fields
}

fn walk(props: &Map<String, Value>, prefix: &str, out: &mut HashMap<String, Field>) {
    for (name, spec) in props {
        let path = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}.{name}")
        };
        let declared = spec.get("type").and_then(Value::as_str);
        // `object` is implicit when a field has `properties` and no `type`. Its children
        // are the columns; a `nested` type is one column of JSON, because its elements are
        // separate hidden documents that do not flatten.
        if let Some(children) = spec.get("properties").and_then(Value::as_object)
            && matches!(declared, None | Some("object"))
        {
            walk(children, &path, out);
            continue;
        }
        let es_type = declared.unwrap_or("object").to_string();
        out.entry(path.clone()).or_insert(Field {
            kind: mapping_kind(&es_type),
            path,
            es_type,
        });
    }
}

enum Col {
    Text(StringBuilder),
    Int(Int64Builder),
    Float(Float64Builder),
    Bool(BooleanBuilder),
    Date(TimestampMillisecondBuilder),
}

impl Col {
    fn new(kind: Kind) -> Self {
        match kind {
            Kind::Text | Kind::Json => Col::Text(StringBuilder::new()),
            Kind::Int => Col::Int(Int64Builder::new()),
            Kind::Float => Col::Float(Float64Builder::new()),
            Kind::Bool => Col::Bool(BooleanBuilder::new()),
            Kind::Date => Col::Date(TimestampMillisecondBuilder::new()),
        }
    }

    /// `false` when the value does not fit this column (a NULL has been appended in its
    /// place, and the caller decides where the value goes instead).
    fn push(&mut self, kind: Kind, value: Option<&Value>) -> bool {
        let value = value.filter(|v| !v.is_null());
        match self {
            Col::Text(b) => match value {
                None => b.append_null(),
                Some(Value::String(s)) if kind == Kind::Text => b.append_value(s),
                Some(other) => b.append_value(other.to_string()),
            },
            Col::Int(b) => match value {
                None => b.append_null(),
                Some(v) => match as_i64(v) {
                    Some(n) => b.append_value(n),
                    None => {
                        b.append_null();
                        return false;
                    }
                },
            },
            Col::Float(b) => match value {
                None => b.append_null(),
                Some(v) => match as_f64(v) {
                    Some(n) => b.append_value(n),
                    None => {
                        b.append_null();
                        return false;
                    }
                },
            },
            Col::Bool(b) => match value {
                None => b.append_null(),
                Some(Value::Bool(x)) => b.append_value(*x),
                Some(Value::String(s)) if s == "true" || s == "false" => {
                    b.append_value(s == "true")
                }
                Some(_) => {
                    b.append_null();
                    return false;
                }
            },
            Col::Date(b) => match value {
                None => b.append_null(),
                Some(v) => match parse_date(v) {
                    Some(ms) => b.append_value(ms),
                    None => {
                        b.append_null();
                        return false;
                    }
                },
            },
        }
        true
    }

    fn finish(&mut self) -> ArrayRef {
        match self {
            Col::Text(b) => Arc::new(b.finish()),
            Col::Int(b) => Arc::new(b.finish()),
            Col::Float(b) => Arc::new(b.finish()),
            Col::Bool(b) => Arc::new(b.finish()),
            Col::Date(b) => Arc::new(b.finish().with_timezone("UTC")),
        }
    }
}

fn as_i64(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn as_f64(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// Epoch milliseconds from a JSON number, or from an ISO-8601 string
/// (`2024-05-01`, `2024-05-01T12:30:00.123Z`, `…+02:00`). Elasticsearch's default `date`
/// format also admits epoch milliseconds as a string, so a bare integer string is one too.
pub fn parse_date(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => parse_iso(s.trim()),
        _ => None,
    }
}

fn parse_iso(s: &str) -> Option<i64> {
    if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit() || b == b'-') && !s.contains("--") {
        // `2024-05-01` also matches this alphabet; only a string that is all digits
        // (with an optional sign) is epoch milliseconds.
        if let Ok(ms) = s.parse::<i64>() {
            return Some(ms);
        }
    }
    let b = s.as_bytes();
    let num = |from: usize, len: usize| -> Option<i64> {
        let part = s.get(from..from + len)?;
        part.bytes()
            .all(|c| c.is_ascii_digit())
            .then(|| part.parse().ok())?
    };
    let (y, m, d) = (num(0, 4)?, num(5, 2)?, num(8, 2)?);
    if b.get(4) != Some(&b'-')
        || b.get(7) != Some(&b'-')
        || !(1..=12).contains(&m)
        || !(1..=31).contains(&d)
    {
        return None;
    }
    let mut ms = days_from_civil(y, m, d) * 86_400_000;
    let mut rest = s.get(10..)?;
    if rest.is_empty() {
        return Some(ms);
    }
    rest = rest.strip_prefix('T').or_else(|| rest.strip_prefix(' '))?;
    let rb = rest.as_bytes();
    let rnum = |from: usize| -> Option<i64> {
        let part = rest.get(from..from + 2)?;
        part.bytes()
            .all(|c| c.is_ascii_digit())
            .then(|| part.parse().ok())?
    };
    let (hh, mm) = (rnum(0)?, rnum(3)?);
    if rb.get(2) != Some(&b':') || hh > 23 || mm > 59 {
        return None;
    }
    ms += hh * 3_600_000 + mm * 60_000;
    let mut at = 5;
    if rb.get(at) == Some(&b':') {
        let ss = rnum(at + 1)?;
        if ss > 60 {
            return None;
        }
        ms += ss * 1000;
        at += 3;
        if rb.get(at) == Some(&b'.') {
            let digits: String = rest[at + 1..]
                .chars()
                .take_while(char::is_ascii_digit)
                .collect();
            if digits.is_empty() {
                return None;
            }
            let frac: String = format!("{digits:0<3}").chars().take(3).collect();
            ms += frac.parse::<i64>().ok()?;
            at += 1 + digits.len();
        }
    }
    let zone = &rest[at..];
    match zone {
        "" | "Z" => Some(ms),
        _ => {
            let sign = match zone.as_bytes()[0] {
                b'+' => 1,
                b'-' => -1,
                _ => return None,
            };
            let z = &zone[1..];
            let (zh, zm) = match z.len() {
                2 => (z.parse::<i64>().ok()?, 0),
                4 => (z[..2].parse::<i64>().ok()?, z[2..].parse::<i64>().ok()?),
                5 if z.as_bytes()[2] == b':' => {
                    (z[..2].parse::<i64>().ok()?, z[3..].parse::<i64>().ok()?)
                }
                _ => return None,
            };
            Some(ms - sign * (zh * 3_600_000 + zm * 60_000))
        }
    }
}

/// Days since 1970-01-01 of a proleptic Gregorian date (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// What a search's rows look like: `_id`, one column per mapped field, `_source_extra`.
pub struct Layout {
    fields: Vec<Field>,
    index: HashMap<String, usize>,
    schema: SchemaRef,
}

impl Layout {
    /// `note` is a sentence about the result for the status bar, kept in the schema's metadata
    /// under [`NOTE`].
    pub fn new(fields: Vec<Field>, note: Option<&str>) -> Self {
        let mut columns = vec![
            ArrowField::new(ID, DataType::Utf8, true).with_metadata(
                [
                    (DECLARED_TYPE.to_string(), "_id".to_string()),
                    (DECLARED_NOT_NULL.to_string(), "1".to_string()),
                ]
                .into(),
            ),
        ];
        for f in &fields {
            let mut meta = HashMap::from([(DECLARED_TYPE.to_string(), f.es_type.clone())]);
            if f.kind == Kind::Json {
                meta.insert(VALUE_SHAPE.to_string(), SHAPE_JSON.to_string());
            }
            columns.push(ArrowField::new(&f.path, f.kind.arrow(), true).with_metadata(meta));
        }
        columns.push(
            ArrowField::new(EXTRA, DataType::Utf8, true)
                .with_metadata([(VALUE_SHAPE.to_string(), SHAPE_JSON.to_string())].into()),
        );
        let mut metadata = HashMap::new();
        if let Some(note) = note {
            metadata.insert(NOTE.to_string(), note.to_string());
        }
        let index = fields
            .iter()
            .enumerate()
            .map(|(i, f)| (f.path.clone(), i))
            .collect();
        Self {
            fields,
            index,
            schema: Arc::new(Schema::new_with_metadata(columns, metadata)),
        }
    }

    pub fn schema(&self) -> SchemaRef {
        self.schema.clone()
    }

    /// Land `value` (found at `path` in a source document) in its column, or in `extra`.
    fn place<'a>(
        &self,
        path: &str,
        value: &'a Value,
        cells: &mut [Option<&'a Value>],
        extra: &mut Map<String, Value>,
    ) {
        if let Some(&i) = self.index.get(path) {
            if cells[i].is_none() {
                cells[i] = Some(value);
            }
            return;
        }
        match value {
            Value::Object(children) if !children.is_empty() => {
                for (key, child) in children {
                    let joined = if path.is_empty() {
                        key.clone()
                    } else {
                        format!("{path}.{key}")
                    };
                    self.place(&joined, child, cells, extra);
                }
            }
            Value::Null => {}
            other => {
                extra.insert(path.to_string(), other.clone());
            }
        }
    }

    pub fn batch(&self, hits: &[Value]) -> Result<RecordBatch, DbError> {
        let mut ids = StringBuilder::new();
        let mut cols: Vec<Col> = self.fields.iter().map(|f| Col::new(f.kind)).collect();
        let mut extras = StringBuilder::new();
        for hit in hits {
            match hit.get("_id").and_then(Value::as_str) {
                Some(id) => ids.append_value(id),
                None => ids.append_null(),
            }
            let mut cells: Vec<Option<&Value>> = vec![None; self.fields.len()];
            let mut extra = Map::new();
            if let Some(source) = hit.get("_source") {
                self.place("", source, &mut cells, &mut extra);
            }
            for (i, f) in self.fields.iter().enumerate() {
                if !cols[i].push(f.kind, cells[i])
                    && let Some(v) = cells[i]
                {
                    extra.insert(f.path.clone(), v.clone());
                }
            }
            if extra.is_empty() {
                extras.append_null();
            } else {
                extras.append_value(Value::Object(extra).to_string());
            }
        }
        let mut arrays: Vec<ArrayRef> = vec![Arc::new(ids.finish())];
        arrays.extend(cols.iter_mut().map(Col::finish));
        arrays.push(Arc::new(extras.finish()));
        RecordBatch::try_new(self.schema.clone(), arrays).map_err(|e| DbError::new(e.to_string()))
    }
}

/// The columns of an `_sql` answer: `[{"name": "age", "type": "long"}, …]`.
pub fn sql_schema(columns: &Value) -> Result<(SchemaRef, Vec<Kind>), DbError> {
    let list = columns
        .as_array()
        .ok_or_else(|| DbError::new("the SQL answer names no columns"))?;
    let mut fields = Vec::new();
    let mut kinds = Vec::new();
    for column in list {
        let name = column
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let ty = column
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let kind = sql_kind(ty);
        fields.push(
            ArrowField::new(name, kind.arrow(), true)
                .with_metadata([(DECLARED_TYPE.to_string(), ty.to_string())].into()),
        );
        kinds.push(kind);
    }
    Ok((Arc::new(Schema::new(fields)), kinds))
}

/// Rows of an `_sql` answer as a batch. A cell the server's own declared type does not fit is
/// an error: there is no `_source_extra` to put it in, and NULL would be a different claim.
pub fn sql_batch(
    schema: &SchemaRef,
    kinds: &[Kind],
    rows: &[Value],
) -> Result<RecordBatch, DbError> {
    let mut cols: Vec<Col> = kinds.iter().map(|k| Col::new(*k)).collect();
    for row in rows {
        let cells = row.as_array().map_or(&[][..], Vec::as_slice);
        for (i, col) in cols.iter_mut().enumerate() {
            if !col.push(kinds[i], cells.get(i)) {
                return Err(DbError::new(format!(
                    "column {} holds a value its declared type cannot represent",
                    schema.field(i).name()
                )));
            }
        }
    }
    let arrays: Vec<ArrayRef> = cols.iter_mut().map(Col::finish).collect();
    RecordBatch::try_new(schema.clone(), arrays).map_err(|e| DbError::new(e.to_string()))
}

/// One row, one `response` column of JSON: what a request that is not a search answers.
pub fn response_batch(value: &Value) -> (SchemaRef, RecordBatch) {
    let field = ArrowField::new("response", DataType::Utf8, true)
        .with_metadata([(VALUE_SHAPE.to_string(), SHAPE_JSON.to_string())].into());
    let schema = Arc::new(Schema::new(vec![field]));
    let mut b = StringBuilder::new();
    b.append_value(value.to_string());
    let batch = RecordBatch::try_new(schema.clone(), vec![Arc::new(b.finish())])
        .expect("one column of one row");
    (schema, batch)
}

#[cfg(test)]
mod tests {
    use super::*;
    use arrow::array::{Array, AsArray};
    use arrow::datatypes::{Int64Type, TimestampMillisecondType};
    use serde_json::json;

    #[test]
    fn a_mapping_flattens_objects_and_keeps_nested_whole() {
        let mapping = json!({"idx": {"mappings": {"properties": {
            "age": {"type": "long"},
            "name": {"type": "text", "fields": {"keyword": {"type": "keyword"}}},
            "address": {"properties": {"city": {"type": "keyword"}, "geo": {"type": "geo_point"}}},
            "tags": {"type": "nested", "properties": {"k": {"type": "keyword"}}},
            "blob": {"type": "object", "enabled": false}
        }}}});
        let got: Vec<(String, String)> = flatten_mappings(&mapping)
            .into_iter()
            .map(|f| (f.path, f.es_type))
            .collect();
        let pairs = |v: &[(&str, &str)]| -> Vec<(String, String)> {
            v.iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect()
        };
        assert_eq!(
            got,
            pairs(&[
                ("address.city", "keyword"),
                ("address.geo", "geo_point"),
                ("age", "long"),
                ("blob", "object"),
                ("name", "text"),
                ("tags", "nested"),
            ])
        );
    }

    #[test]
    fn dates_parse_from_iso_strings_and_epoch_millis() {
        assert_eq!(parse_date(&json!("1970-01-02")), Some(86_400_000));
        assert_eq!(
            parse_date(&json!("2024-05-01T12:30:00.123Z")),
            Some(1_714_566_600_123)
        );
        assert_eq!(
            parse_date(&json!("2024-05-01T14:30:00+02:00")),
            Some(1_714_566_600_000)
        );
        assert_eq!(
            parse_date(&json!("2024-05-01T12:30Z")),
            Some(1_714_566_600_000)
        );
        assert_eq!(
            parse_date(&json!(1_714_566_600_000i64)),
            Some(1_714_566_600_000)
        );
        assert_eq!(parse_date(&json!("1714566600000")), Some(1_714_566_600_000));
        assert_eq!(parse_date(&json!("yesterday")), None);
        assert_eq!(parse_date(&json!("2024-13-01")), None);
    }

    fn layout() -> Layout {
        let fields = flatten_mappings(&json!({"i": {"mappings": {"properties": {
            "n": {"type": "long"},
            "label": {"type": "keyword"},
            "when": {"type": "date"},
            "geo": {"type": "geo_point"},
            "a": {"properties": {"b": {"type": "keyword"}}}
        }}}}));
        Layout::new(fields, None)
    }

    #[test]
    fn a_hit_lands_in_its_columns_and_the_rest_in_the_extra() {
        let l = layout();
        let hits = vec![
            json!({"_id": "1", "_source": {"n": 7, "label": "x", "when": "1970-01-01T00:00:01Z",
                   "geo": {"lat": 1, "lon": 2}, "a": {"b": "deep"}, "unmapped": {"k": 1}}}),
            json!({"_id": "2", "_source": {"n": "not a number", "label": ["p", "q"], "a.b": "dotted"}}),
        ];
        let batch = l.batch(&hits).unwrap();
        let names: Vec<_> = batch
            .schema()
            .fields()
            .iter()
            .map(|f| f.name().clone())
            .collect();
        assert_eq!(
            names,
            ["_id", "a.b", "geo", "label", "n", "when", "_source_extra"]
        );
        assert_eq!(batch.column(0).as_string::<i32>().value(1), "2");
        assert_eq!(batch.column(1).as_string::<i32>().value(0), "deep");
        assert_eq!(batch.column(1).as_string::<i32>().value(1), "dotted");
        assert_eq!(
            batch.column(2).as_string::<i32>().value(0),
            r#"{"lat":1,"lon":2}"#
        );
        assert_eq!(batch.column(3).as_string::<i32>().value(1), r#"["p","q"]"#);
        assert_eq!(batch.column(4).as_primitive::<Int64Type>().value(0), 7);
        assert!(batch.column(4).is_null(1));
        assert_eq!(
            batch
                .column(5)
                .as_primitive::<TimestampMillisecondType>()
                .value(0),
            1000
        );
        let extra = batch.column(6).as_string::<i32>();
        // an unmapped object is flattened to the paths of its leaves
        assert_eq!(extra.value(0), r#"{"unmapped.k":1}"#);
        // the number that would not fit is kept, not dropped
        assert_eq!(extra.value(1), r#"{"n":"not a number"}"#);
    }

    #[test]
    fn json_columns_say_so_and_the_extra_always_does() {
        let schema = layout().schema();
        for name in ["geo", "_source_extra"] {
            assert_eq!(
                schema
                    .field_with_name(name)
                    .unwrap()
                    .metadata()
                    .get(VALUE_SHAPE)
                    .map(String::as_str),
                Some(SHAPE_JSON),
                "{name}"
            );
        }
        assert!(
            schema
                .field_with_name("label")
                .unwrap()
                .metadata()
                .get(VALUE_SHAPE)
                .is_none()
        );
    }

    #[test]
    fn sql_rows_use_the_declared_types() {
        let (schema, kinds) =
            sql_schema(&json!([{"name": "n", "type": "long"}, {"name": "s", "type": "keyword"}]))
                .unwrap();
        let batch = sql_batch(&schema, &kinds, &[json!([1, "a"]), json!([null, null])]).unwrap();
        assert_eq!(batch.column(0).as_primitive::<Int64Type>().value(0), 1);
        assert!(batch.column(1).is_null(1));
        assert!(sql_batch(&schema, &kinds, &[json!(["x", "a"])]).is_err());
    }
}
