//! Arrow cells as the text a grid draws.
//!
//! Only visible rows are ever asked for, so nothing here is cached: a cell is formatted
//! when `GridModel::row_data` is called for its row, and the full value stays in the batch.
//!
//! What a cell shows:
//! * SQL NULL is `None`, which is not the empty string (`Some("")`).
//! * binary is `0x…` hex of the first 64 bytes, then `…` if there were more.
//! * structs, lists and maps are compact JSON text.
//! * everything else is Arrow's own `ArrayFormatter`, as `dbconn::scalar_text` uses.
//! * what is shown is cut at 500 characters (`…` after the 500th).

use arrow::array::{Array, AsArray};
use arrow::datatypes::{DataType, Field};
use arrow::util::display::{ArrayFormatter, FormatOptions};
use dbconn::DECLARED_TYPE;

/// How a NULL cell crosses to Slint, whose rows are `[string]`.
///
/// One private-use code point. A real value that begins with it has that character shown
/// as U+FFFD (see [`display`]), so no stored value can be mistaken for NULL.
pub const NULL_CELL: &str = "\u{E000}";

/// A displayed cell is cut here; the batch still holds the whole value.
pub const MAX_CELL_CHARS: usize = 500;

/// Bytes of a binary value that are spelled out.
pub const BINARY_BYTES: usize = 64;

/// The text of `array[row]`, or `None` for NULL. Never panics on an out-of-range row of a
/// well-formed array; the caller keeps `row < array.len()`.
pub fn cell_text(array: &dyn Array, row: usize) -> Option<String> {
    if array.is_null(row) {
        return None;
    }
    let text = match array.data_type() {
        DataType::Binary => hex(array.as_binary::<i32>().value(row)),
        DataType::LargeBinary => hex(array.as_binary::<i64>().value(row)),
        DataType::BinaryView => hex(array.as_binary_view().value(row)),
        DataType::FixedSizeBinary(_) => hex(array.as_fixed_size_binary().value(row)),
        DataType::Struct(_)
        | DataType::List(_)
        | DataType::LargeList(_)
        | DataType::FixedSizeList(..)
        | DataType::Map(..) => {
            let mut out = String::new();
            json(array, row, &mut out);
            out
        }
        _ => formatted(array, row),
    };
    Some(display(&text))
}

/// The text of `array[row]` as the database holds it, for editing and for naming a row:
/// not cut, no line breaks replaced. `Ok(None)` is NULL. Binary and nested values are an
/// error, because their text here is a rendering that cannot be put back.
pub fn raw_text(array: &dyn Array, row: usize) -> Result<Option<String>, String> {
    if array.is_null(row) {
        return Ok(None);
    }
    match array.data_type() {
        DataType::Binary
        | DataType::LargeBinary
        | DataType::BinaryView
        | DataType::FixedSizeBinary(_) => Err("binary values cannot be edited as text".into()),
        DataType::Struct(_)
        | DataType::List(_)
        | DataType::LargeList(_)
        | DataType::FixedSizeList(..)
        | DataType::Map(..) => Err("nested values cannot be edited as text".into()),
        _ => Ok(Some(formatted(array, row))),
    }
}

/// A cell as the database holds it, for the value pane and the clipboard: not cut at
/// [`MAX_CELL_CHARS`], line breaks kept, binary as its bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stored {
    Null,
    Text(String),
    Bytes(Vec<u8>),
}

impl Stored {
    /// The text a clipboard gets: NULL is `None`, bytes are `0x…` hex.
    pub fn text(&self) -> Option<String> {
        match self {
            Stored::Null => None,
            Stored::Text(t) => Some(t.clone()),
            Stored::Bytes(b) => Some(format!("0x{}", hex_all(b))),
        }
    }
}

/// Every byte as two lower-case hex digits.
pub fn hex_all(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// `array[row]` as stored. Nested values are their compact JSON text.
pub fn stored(array: &dyn Array, row: usize) -> Stored {
    if array.is_null(row) {
        return Stored::Null;
    }
    match array.data_type() {
        DataType::Binary => Stored::Bytes(array.as_binary::<i32>().value(row).to_vec()),
        DataType::LargeBinary => Stored::Bytes(array.as_binary::<i64>().value(row).to_vec()),
        DataType::BinaryView => Stored::Bytes(array.as_binary_view().value(row).to_vec()),
        DataType::FixedSizeBinary(_) => {
            Stored::Bytes(array.as_fixed_size_binary().value(row).to_vec())
        }
        DataType::Struct(_)
        | DataType::List(_)
        | DataType::LargeList(_)
        | DataType::FixedSizeList(..)
        | DataType::Map(..) => {
            let mut out = String::new();
            json(array, row, &mut out);
            Stored::Text(out)
        }
        _ => Stored::Text(formatted(array, row)),
    }
}

/// One edited value as a cell shows it: one line, cut like any other cell.
pub fn display_text(text: &str) -> String {
    display(text)
}

/// What goes in the Slint row: [`NULL_CELL`] for NULL.
pub fn cell_for_slint(array: &dyn Array, row: usize) -> String {
    cell_text(array, row).unwrap_or_else(|| NULL_CELL.to_string())
}

fn formatted(array: &dyn Array, row: usize) -> String {
    // `safe`: a value the formatter cannot print is drawn as an error marker rather than
    // failing the whole row.
    let options = FormatOptions::default().with_display_error(true);
    match ArrayFormatter::try_new(array, &options) {
        Ok(f) => f.value(row).to_string(),
        Err(e) => format!("<{e}>"),
    }
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let shown = &bytes[..bytes.len().min(BINARY_BYTES)];
    let mut out = String::with_capacity(2 + shown.len() * 2 + 3);
    out.push_str("0x");
    for b in shown {
        let _ = write!(out, "{b:02x}");
    }
    if bytes.len() > BINARY_BYTES {
        out.push('…');
    }
    out
}

/// Makes `text` fit a one-line cell: line breaks become `↵`, tabs a space, a leading
/// [`NULL_CELL`] character U+FFFD; then the 500-character cut.
fn display(text: &str) -> String {
    let mut out = String::with_capacity(text.len().min(MAX_CELL_CHARS + 4));
    let mut count = 0usize;
    let mut chars = text.chars().peekable();
    let mut first = true;
    while let Some(c) = chars.next() {
        if count == MAX_CELL_CHARS {
            out.push('…');
            return out;
        }
        let shown = match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                '↵'
            }
            '\n' => '↵',
            '\t' => ' ',
            '\u{E000}' if first => '\u{FFFD}',
            other => other,
        };
        first = false;
        out.push(shown);
        count += 1;
    }
    out
}

/// The type shown under a column's name: what the server declared when the driver said so
/// (`dbclient.declared_type`), else a plain word for what arrived (a computed column has no
/// declaration). Never Arrow's own spelling: `Utf8` means nothing to someone reading a result.
pub fn column_type_label(field: &Field) -> String {
    match field.metadata().get(DECLARED_TYPE) {
        Some(declared) => declared.clone(),
        None => plain_type(field.data_type()).to_owned(),
    }
}

fn plain_type(t: &DataType) -> &'static str {
    use DataType::*;
    match t {
        Null => "null",
        Boolean => "boolean",
        Int8 | Int16 | Int32 | Int64 | UInt8 | UInt16 | UInt32 | UInt64 => "integer",
        Float16 | Float32 | Float64 => "real",
        Decimal32(..) | Decimal64(..) | Decimal128(..) | Decimal256(..) => "decimal",
        Utf8 | LargeUtf8 | Utf8View => "text",
        Binary | LargeBinary | BinaryView | FixedSizeBinary(_) => "binary",
        Date32 | Date64 => "date",
        Time32(_) | Time64(_) => "time",
        Timestamp(..) => "timestamp",
        Duration(_) | Interval(_) => "interval",
        List(_) | LargeList(_) | FixedSizeList(..) | ListView(_) | LargeListView(_) => "list",
        Struct(_) | Union(..) => "object",
        Map(..) => "map",
        Dictionary(_, value) => plain_type(value),
        RunEndEncoded(_, value) => plain_type(value.data_type()),
    }
}

// ---- nested values as JSON text -------------------------------------------------------------

fn json_string(s: &str, out: &mut String) {
    // serde_json's escaping; it cannot fail for a &str.
    out.push_str(&serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into()));
}

fn json(array: &dyn Array, row: usize, out: &mut String) {
    if array.is_null(row) {
        out.push_str("null");
        return;
    }
    match array.data_type() {
        DataType::Boolean => out.push_str(if array.as_boolean().value(row) {
            "true"
        } else {
            "false"
        }),
        DataType::Int8
        | DataType::Int16
        | DataType::Int32
        | DataType::Int64
        | DataType::UInt8
        | DataType::UInt16
        | DataType::UInt32
        | DataType::UInt64 => out.push_str(&formatted(array, row)),
        DataType::Float16 | DataType::Float32 | DataType::Float64 => {
            let text = formatted(array, row);
            // NaN and the infinities are not JSON numbers.
            if text.parse::<f64>().is_ok_and(f64::is_finite) {
                out.push_str(&text);
            } else {
                json_string(&text, out);
            }
        }
        DataType::Utf8 => json_string(array.as_string::<i32>().value(row), out),
        DataType::LargeUtf8 => json_string(array.as_string::<i64>().value(row), out),
        DataType::Utf8View => json_string(array.as_string_view().value(row), out),
        DataType::Binary => json_string(&hex(array.as_binary::<i32>().value(row)), out),
        DataType::LargeBinary => json_string(&hex(array.as_binary::<i64>().value(row)), out),
        DataType::BinaryView => json_string(&hex(array.as_binary_view().value(row)), out),
        DataType::FixedSizeBinary(_) => {
            json_string(&hex(array.as_fixed_size_binary().value(row)), out)
        }
        DataType::Struct(fields) => {
            let s = array.as_struct();
            out.push('{');
            for (i, field) in fields.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                json_string(field.name(), out);
                out.push(':');
                json(s.column(i).as_ref(), row, out);
            }
            out.push('}');
        }
        DataType::List(_) => json_items(array.as_list::<i32>().value(row).as_ref(), out),
        DataType::LargeList(_) => json_items(array.as_list::<i64>().value(row).as_ref(), out),
        DataType::FixedSizeList(..) => {
            json_items(array.as_fixed_size_list().value(row).as_ref(), out)
        }
        DataType::Map(..) => {
            let entries = array.as_map().value(row);
            let keys = entries.column(0);
            let values = entries.column(1);
            out.push('{');
            for i in 0..entries.len() {
                if i > 0 {
                    out.push(',');
                }
                // A JSON object's keys are strings, whatever the map's key type was.
                json_string(&formatted(keys.as_ref(), i), out);
                out.push(':');
                json(values.as_ref(), i, out);
            }
            out.push('}');
        }
        _ => json_string(&formatted(array, row), out),
    }
}

fn json_items(items: &dyn Array, out: &mut String) {
    out.push('[');
    for i in 0..items.len() {
        if i > 0 {
            out.push(',');
        }
        json(items, i, out);
    }
    out.push(']');
}

#[cfg(test)]
mod tests {
    use super::*;
    use arrow::array::{
        ArrayRef, BinaryArray, BooleanArray, Int32Array, Int32Builder, ListBuilder, MapBuilder,
        StringArray, StringBuilder, StructArray, TimestampMicrosecondArray, TimestampSecondArray,
    };
    use arrow::datatypes::{DataType, Field, Fields};
    use std::sync::Arc;

    #[test]
    fn null_is_not_the_empty_string() {
        let a = StringArray::from(vec![Some(""), None, Some("NULL")]);
        assert_eq!(cell_text(&a, 0), Some(String::new()));
        assert_eq!(cell_text(&a, 1), None);
        // The word is only ever drawn by the grid; a text value "NULL" is just text.
        assert_eq!(cell_text(&a, 2), Some("NULL".into()));
        assert_eq!(cell_for_slint(&a, 1), NULL_CELL);
        assert_eq!(cell_for_slint(&a, 0), "");
    }

    #[test]
    fn a_value_that_looks_like_the_null_marker_is_not_null() {
        let a = StringArray::from(vec!["\u{E000}", "\u{E000}x"]);
        assert_ne!(cell_for_slint(&a, 0), NULL_CELL);
        assert_eq!(cell_text(&a, 1), Some("\u{FFFD}x".into()));
    }

    #[test]
    fn binary_is_hex_with_a_cut_after_64_bytes() {
        let short: &[u8] = &[0x00, 0xde, 0xad, 0xbe, 0xef];
        let long: Vec<u8> = (0..100u8).collect();
        let exactly: Vec<u8> = vec![0xab; 64];
        let a = BinaryArray::from(vec![short, long.as_slice(), exactly.as_slice(), b""]);
        assert_eq!(cell_text(&a, 0).unwrap(), "0x00deadbeef");
        let cut = cell_text(&a, 1).unwrap();
        assert!(cut.starts_with("0x000102"));
        assert!(cut.ends_with("3e3f…"), "64 bytes then an ellipsis: {cut}");
        assert_eq!(cut.chars().count(), 2 + 128 + 1);
        let full = cell_text(&a, 2).unwrap();
        assert!(!full.ends_with('…'), "exactly 64 bytes is not cut");
        assert_eq!(cell_text(&a, 3).unwrap(), "0x");
    }

    #[test]
    fn timestamps_are_iso_text() {
        // 2024-03-05T06:07:08.123456 UTC
        let micros = 1_709_618_828_123_456i64;
        let naive = TimestampMicrosecondArray::from(vec![Some(micros), None]);
        assert_eq!(cell_text(&naive, 0).unwrap(), "2024-03-05T06:07:08.123456");
        assert_eq!(cell_text(&naive, 1), None);
        let zoned = TimestampSecondArray::from(vec![1_709_618_828i64]).with_timezone("+00:00");
        // Arrow writes a zero offset as `Z`.
        assert_eq!(cell_text(&zoned, 0).unwrap(), "2024-03-05T06:07:08Z");
        let shifted = TimestampSecondArray::from(vec![1_709_618_828i64]).with_timezone("+08:00");
        assert_eq!(cell_text(&shifted, 0).unwrap(), "2024-03-05T14:07:08+08:00");
    }

    #[test]
    fn a_struct_is_json_text() {
        let fields = Fields::from(vec![
            Field::new("id", DataType::Int32, false),
            Field::new("name", DataType::Utf8, true),
            Field::new("ok", DataType::Boolean, true),
        ]);
        let cols: Vec<ArrayRef> = vec![
            Arc::new(Int32Array::from(vec![7, 8])),
            Arc::new(StringArray::from(vec![Some("a\"b"), None])),
            Arc::new(BooleanArray::from(vec![Some(true), Some(false)])),
        ];
        let s = StructArray::new(fields, cols, None);
        assert_eq!(
            cell_text(&s, 0).unwrap(),
            r#"{"id":7,"name":"a\"b","ok":true}"#
        );
        assert_eq!(
            cell_text(&s, 1).unwrap(),
            r#"{"id":8,"name":null,"ok":false}"#
        );
    }

    #[test]
    fn lists_and_maps_are_json_text() {
        let mut lists = ListBuilder::new(Int32Builder::new());
        lists.values().append_value(1);
        lists.values().append_value(2);
        lists.append(true);
        lists.append(false);
        lists.append(true); // empty
        let lists = lists.finish();
        assert_eq!(cell_text(&lists, 0).unwrap(), "[1,2]");
        assert_eq!(cell_text(&lists, 1), None);
        assert_eq!(cell_text(&lists, 2).unwrap(), "[]");

        let mut maps = MapBuilder::new(None, StringBuilder::new(), Int32Builder::new());
        maps.keys().append_value("a");
        maps.values().append_value(1);
        maps.keys().append_value("b");
        maps.values().append_null();
        maps.append(true).unwrap();
        let maps = maps.finish();
        assert_eq!(cell_text(&maps, 0).unwrap(), r#"{"a":1,"b":null}"#);
    }

    #[test]
    fn a_cell_is_cut_at_500_characters_and_the_batch_keeps_the_rest() {
        let exact = "é".repeat(500);
        let long = "é".repeat(501);
        let a = StringArray::from(vec![exact.as_str(), long.as_str()]);
        assert_eq!(cell_text(&a, 0).unwrap(), exact, "500 is not cut");
        let cut = cell_text(&a, 1).unwrap();
        assert_eq!(cut.chars().count(), 501);
        assert!(cut.ends_with('…'));
        assert!(cut.starts_with(&exact));
        // The array itself is untouched.
        assert_eq!(a.value(1).chars().count(), 501);
    }

    #[test]
    fn line_breaks_stay_on_one_line() {
        let a = StringArray::from(vec!["a\nb\r\nc\rd\te"]);
        assert_eq!(cell_text(&a, 0).unwrap(), "a↵b↵c↵d e");
    }

    #[test]
    fn the_column_type_is_the_declared_one_when_there_is_one() {
        let plain = Field::new("a", DataType::Int64, true);
        assert_eq!(column_type_label(&plain), "integer");
        let computed = Field::new("g", DataType::Utf8, true);
        assert_eq!(column_type_label(&computed), "text");
        assert_eq!(
            column_type_label(&Field::new("r", DataType::Float64, true)),
            "real"
        );
        let declared = Field::new("a", DataType::Utf8, true).with_metadata(
            [(DECLARED_TYPE.to_string(), "varchar(64)".to_string())]
                .into_iter()
                .collect(),
        );
        assert_eq!(column_type_label(&declared), "varchar(64)");
    }
}
