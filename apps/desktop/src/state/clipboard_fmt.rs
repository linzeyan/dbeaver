//! What the grid puts on the clipboard. Ported from `GridClipboard.swift`: CSV is RFC 4180
//! (a field is quoted only when it holds a comma, a quote or a line break; quotes double),
//! TSV collapses tabs and line breaks to spaces rather than quoting, and NULL is empty in both
//! — the word NULL would paste into the next tool as four characters. INSERT is the one format
//! that tells NULL from an empty string: NULL is written bare.

use dbsql::Dialect;

/// One row's values; `None` is NULL.
pub type Row = Vec<Option<String>>;

pub fn csv_field(value: &str) -> String {
    if value.contains([',', '"', '\r', '\n']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_owned()
    }
}

fn csv_line(values: impl Iterator<Item = String>) -> String {
    values.collect::<Vec<_>>().join(",")
}

/// A header line of the column names, then one line per row.
pub fn csv(names: &[String], rows: &[Row]) -> String {
    let mut lines = vec![csv_line(names.iter().map(|n| csv_field(n)))];
    for row in rows {
        lines.push(csv_line(
            row.iter().map(|v| csv_field(v.as_deref().unwrap_or(""))),
        ));
    }
    lines.join("\n")
}

fn tsv_field(value: &str) -> String {
    if value.contains(['\t', '\r', '\n']) {
        value
            .chars()
            .map(|c| {
                if matches!(c, '\t' | '\r' | '\n') {
                    ' '
                } else {
                    c
                }
            })
            .collect()
    } else {
        value.to_owned()
    }
}

/// As the Swift copy: a header line, then the rows; line breaks and tabs inside a value become
/// spaces (a CRLF is two of them, as `isNewline` counts it in the Swift port per character).
pub fn tsv(names: &[String], rows: &[Row]) -> String {
    let mut lines = vec![
        names
            .iter()
            .map(|n| tsv_field(n))
            .collect::<Vec<_>>()
            .join("\t"),
    ];
    for row in rows {
        lines.push(
            row.iter()
                .map(|v| tsv_field(v.as_deref().unwrap_or("")))
                .collect::<Vec<_>>()
                .join("\t"),
        );
    }
    lines.join("\n")
}

/// A value of an INSERT: its text, and whether the column is numeric or boolean, which are
/// written bare when the text really is one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InsertCell {
    pub value: Option<String>,
    pub bare: bool,
}

fn looks_numeric(text: &str) -> bool {
    !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | 'e' | 'E'))
        && text.parse::<f64>().is_ok_and(f64::is_finite)
}

fn literal(dialect: &Dialect, cell: &InsertCell) -> String {
    let Some(value) = &cell.value else {
        return "NULL".to_owned();
    };
    if cell.bare {
        if looks_numeric(value) {
            return value.clone();
        }
        if value == "true" || value == "false" {
            // SQL Server has no TRUE / FALSE: its bit is 1 / 0.
            return match (dialect.name, value == "true") {
                ("sqlserver", true) => "1".into(),
                ("sqlserver", false) => "0".into(),
                (_, true) => "TRUE".into(),
                (_, false) => "FALSE".into(),
            };
        }
    }
    dialect.string_literal(value)
}

/// `INSERT INTO schema.table (a, b) VALUES (1, 'x', NULL);`, names quoted by the dialect.
pub fn insert(
    dialect: &Dialect,
    schema: &str,
    table: &str,
    columns: &[String],
    cells: &[InsertCell],
) -> String {
    let target = if schema.is_empty() {
        dialect.quote(table)
    } else {
        format!("{}.{}", dialect.quote(schema), dialect.quote(table))
    };
    format!(
        "INSERT INTO {target} ({}) VALUES ({});",
        columns
            .iter()
            .map(|c| dialect.quote(c))
            .collect::<Vec<_>>()
            .join(", "),
        cells
            .iter()
            .map(|c| literal(dialect, c))
            .collect::<Vec<_>>()
            .join(", ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &str) -> Option<String> {
        Some(v.to_owned())
    }

    fn names(n: &[&str]) -> Vec<String> {
        n.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn csv_quotes_only_what_needs_it_and_doubles_quotes() {
        assert_eq!(csv_field("plain"), "plain");
        assert_eq!(csv_field("a,b"), "\"a,b\"");
        assert_eq!(csv_field("say \"hi\""), "\"say \"\"hi\"\"\"");
        assert_eq!(csv_field("two\nlines"), "\"two\nlines\"");
        assert_eq!(csv_field("cr\rhere"), "\"cr\rhere\"");
        assert_eq!(csv_field(""), "");
        let out = csv(
            &names(&["id", "note, long"]),
            &[vec![s("1"), s("a \"b\", c")], vec![s("2"), None]],
        );
        assert_eq!(out, "id,\"note, long\"\n1,\"a \"\"b\"\", c\"\n2,");
    }

    #[test]
    fn tsv_collapses_tabs_and_breaks_instead_of_quoting() {
        let out = tsv(
            &names(&["a", "b"]),
            &[vec![s("x\ty"), s("l1\nl2")], vec![None, s("q\"uote,")]],
        );
        assert_eq!(out, "a\tb\nx y\tl1 l2\n\tq\"uote,");
        assert_eq!(tsv_field("no change"), "no change");
    }

    #[test]
    fn insert_writes_null_bare_and_doubles_quotes() {
        let pg = dbsql::of_scheme("postgres").unwrap();
        let cells = [
            InsertCell {
                value: s("7"),
                bare: true,
            },
            InsertCell {
                value: s("O'Brien"),
                bare: false,
            },
            InsertCell {
                value: None,
                bare: false,
            },
            InsertCell {
                value: s(""),
                bare: false,
            },
            InsertCell {
                value: None,
                bare: true,
            },
        ];
        let sql = insert(
            pg,
            "public",
            "People",
            &names(&["id", "name", "note", "empty", "age"]),
            &cells,
        );
        assert_eq!(
            sql,
            "INSERT INTO public.\"People\" (id, name, note, empty, age) VALUES (7, 'O''Brien', NULL, '', NULL);"
        );
    }

    #[test]
    fn insert_quotes_what_only_looks_like_a_number_and_follows_the_dialect() {
        let pg = dbsql::of_scheme("postgres").unwrap();
        let mysql = dbsql::of_scheme("mysql").unwrap();
        let mssql = dbsql::of_scheme("sqlserver").unwrap();
        let nan = [InsertCell {
            value: s("NaN"),
            bare: true,
        }];
        assert_eq!(
            insert(pg, "", "t", &names(&["x"]), &nan),
            "INSERT INTO t (x) VALUES ('NaN');"
        );
        let flag = [InsertCell {
            value: s("true"),
            bare: true,
        }];
        assert_eq!(
            insert(pg, "", "t", &names(&["x"]), &flag),
            "INSERT INTO t (x) VALUES (TRUE);"
        );
        assert_eq!(
            insert(mssql, "dbo", "t", &names(&["x"]), &flag),
            "INSERT INTO dbo.t (x) VALUES (1);"
        );
        // A backslash is an escape in MySQL, so the dialect doubles it.
        let path = [InsertCell {
            value: s("a\\b"),
            bare: false,
        }];
        assert_eq!(
            insert(mysql, "d", "t", &names(&["x"]), &path),
            "INSERT INTO d.t (x) VALUES ('a\\\\b');"
        );
        assert_eq!(
            insert(pg, "", "t", &names(&["x"]), &path),
            "INSERT INTO t (x) VALUES ('a\\b');"
        );
    }
}
