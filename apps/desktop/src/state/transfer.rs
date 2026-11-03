//! Export, import, create-table-from-file and transfer as plain data (Phase 15): what each sheet
//! holds, which sentences it refuses with, and the status line a running task writes.
//! No Slint types; `transfer_ui.rs` drives it and `ui/transfer.slint` draws it.

use std::path::PathBuf;

use arrow::datatypes::SchemaRef;
use dbengine::ops::transfer::{ColumnMapping, Format, mapping_indices};

use super::ddl::Written;
use super::tabs::TabId;

/// The five formats of File ▸ Export Result as…, in menu order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    Csv,
    Tsv,
    JsonLines,
    Parquet,
    Sql,
}

impl ExportFormat {
    pub fn from_index(i: i32) -> Option<Self> {
        Some(match i {
            0 => Self::Csv,
            1 => Self::Tsv,
            2 => Self::JsonLines,
            3 => Self::Parquet,
            4 => Self::Sql,
            _ => return None,
        })
    }

    /// The core's format; `None` for SQL, which has its own entry point (it needs a table and a dialect).
    pub fn core(self) -> Option<Format> {
        match self {
            Self::Csv => Some(Format::Csv),
            Self::Tsv => Some(Format::Tsv),
            Self::JsonLines => Some(Format::JsonLines),
            Self::Parquet => Some(Format::Parquet),
            Self::Sql => None,
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Sql => "sql",
            other => other.core().map_or("sql", Format::extension),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Csv => "CSV",
            Self::Tsv => "TSV",
            Self::JsonLines => "JSON Lines",
            Self::Parquet => "Parquet",
            Self::Sql => "SQL",
        }
    }
}

/// The long task kinds; one may run per tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Export,
    Import,
    Transfer,
}

impl Kind {
    fn verb(self) -> &'static str {
        match self {
            Kind::Export => "Exporting",
            Kind::Import => "Importing",
            Kind::Transfer => "Transferring",
        }
    }

    /// The label next to the Stop button before any row has moved.
    pub fn label(self) -> &'static str {
        self.verb()
    }
}

/// `120000` → `120,000`.
pub fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// `Exporting · 120,000 rows`, or `Exporting · stopping…` once Stop was pressed.
pub fn running_line(kind: Kind, rows: u64, stopping: bool) -> String {
    if stopping {
        return format!("{} · stopping…", kind.verb());
    }
    format!(
        "{} · {} row{}",
        kind.verb(),
        grouped(rows),
        if rows == 1 { "" } else { "s" }
    )
}

/// `orders.csv` for relation `orders`: characters a file name should not carry become `_`.
pub fn default_file_name(base: &str, format: ExportFormat) -> String {
    let clean: String = base
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let clean = if clean.is_empty() {
        "result".into()
    } else {
        clean
    };
    format!("{clean}.{}", format.extension())
}

// ---- import -----------------------------------------------------------------------------------

/// The mapping sheet: one row per file column, each feeding one table column or skipped.
#[derive(Debug, Clone)]
pub struct ImportSheet {
    pub tab: TabId,
    pub path: PathBuf,
    pub format: Format,
    /// The table as the statement spells it (quoted, qualified).
    pub target: String,
    /// The relation's schema and name as the navigator knows them, to refresh its grid afterwards.
    pub relation: (String, String),
    pub file_columns: Vec<String>,
    pub table_columns: Vec<String>,
    /// Per file column: an index into `table_columns`, or skip.
    pub choice: Vec<Option<usize>>,
    pub failure: Option<String>,
}

impl ImportSheet {
    /// Defaults by case-insensitive name, each table column used once.
    pub fn new(
        tab: TabId,
        path: PathBuf,
        format: Format,
        target: String,
        relation: (String, String),
        file_columns: Vec<String>,
        table_columns: Vec<String>,
    ) -> Self {
        let choice = mapping_indices(&file_columns, &table_columns);
        ImportSheet {
            tab,
            path,
            format,
            target,
            relation,
            file_columns,
            table_columns,
            choice,
            failure: None,
        }
    }

    /// `pick` is the ComboBox index: 0 is "skip", `n` is table column `n - 1`.
    pub fn set_choice(&mut self, row: usize, pick: i32) {
        if let Some(slot) = self.choice.get_mut(row) {
            *slot = usize::try_from(pick - 1)
                .ok()
                .filter(|&i| i < self.table_columns.len());
        }
        self.failure = None;
    }

    /// The ComboBox entries: "(skip)" and then the table's columns.
    pub fn targets(&self) -> Vec<String> {
        std::iter::once("(skip)".to_string())
            .chain(self.table_columns.iter().cloned())
            .collect()
    }

    /// Why Apply is refused, or `None` when the mapping can start.
    pub fn obstacle(&self) -> Option<String> {
        if self.file_columns.is_empty() {
            return Some("The file has no columns.".into());
        }
        if self.choice.iter().all(Option::is_none) {
            return Some("Every column is skipped; choose at least one target.".into());
        }
        for (i, c) in self.choice.iter().enumerate() {
            let Some(c) = c else { continue };
            if self.choice[..i].contains(&Some(*c)) {
                return Some(format!(
                    "Two file columns feed “{}”; each target column can be used once.",
                    self.table_columns[*c]
                ));
            }
        }
        None
    }

    pub fn mapping(&self) -> ColumnMapping {
        self.choice
            .iter()
            .map(|c| c.map(|i| self.table_columns[i].clone()))
            .collect()
    }
}

// ---- create table -----------------------------------------------------------------------------

/// What the Create Table sheet edits. Only these two are editable; the columns are the file's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateInput {
    pub schema: String,
    pub name: String,
}

pub struct CreateSheet {
    pub tab: TabId,
    pub path: PathBuf,
    pub format: Format,
    /// The columns inferred from the file's first 1,000 records, read once.
    pub inferred: SchemaRef,
    pub input: CreateInput,
    /// The statement, stored with the input it was written from.
    pub written: Option<Written<CreateInput>>,
    pub failure: Option<String>,
    pub applying: bool,
}

impl CreateSheet {
    /// Apply sends the SQL only while it was written from exactly what the form says now.
    pub fn apply_sql(&self) -> Option<&str> {
        if self.applying || self.input.name.trim().is_empty() {
            return None;
        }
        self.written.as_ref()?.sql_for(&self.input)
    }

    pub fn can_apply(&self) -> bool {
        self.apply_sql().is_some()
    }

    pub fn sql_text(&self) -> String {
        self.written
            .as_ref()
            .map(|w| w.sql.clone())
            .unwrap_or_default()
    }
}

/// A table name from a file name: `my data.csv` → `my_data`.
pub fn table_name_from_file(path: &std::path::Path) -> String {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("imported");
    let name: String = stem
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '_' })
        .collect();
    if name.is_empty() || name.starts_with(|c: char| c.is_ascii_digit()) {
        format!("t_{name}")
    } else {
        name
    }
}

// ---- transfer ---------------------------------------------------------------------------------

pub struct TransferSheet {
    pub tab: TabId,
    pub statement: String,
    /// The other open tabs with a connection, in tab order.
    pub targets: Vec<(TabId, String)>,
    pub picked: usize,
    pub table: String,
    pub failure: Option<String>,
}

impl TransferSheet {
    pub fn obstacle(&self) -> Option<String> {
        if self.targets.get(self.picked).is_none() {
            return Some("Choose a target connection.".into());
        }
        if self.table.trim().is_empty() {
            return Some("Name the target table.".into());
        }
        None
    }

    pub fn target_tab(&self) -> Option<TabId> {
        self.targets.get(self.picked).map(|t| t.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn import(file: &[&str], table: &[&str]) -> ImportSheet {
        ImportSheet::new(
            TabId(1),
            "x.csv".into(),
            Format::Csv,
            "t".into(),
            ("main".into(), "t".into()),
            names(file),
            names(table),
        )
    }

    #[test]
    fn the_default_mapping_is_by_case_insensitive_name_and_marks_the_rest_unmatched() {
        let s = import(&["ID", "Name", "extra"], &["id", "name", "other"]);
        assert_eq!(s.choice, vec![Some(0), Some(1), None]);
        assert_eq!(
            s.mapping(),
            vec![Some("id".into()), Some("name".into()), None]
        );
        assert!(s.obstacle().is_none());
    }

    #[test]
    fn every_column_skipped_is_refused_at_start() {
        let mut s = import(&["a", "b"], &["x"]);
        assert!(s.obstacle().unwrap().contains("skipped"));
        s.set_choice(1, 1);
        assert!(s.obstacle().is_none());
        s.set_choice(1, 0);
        assert!(s.obstacle().is_some());
    }

    #[test]
    fn a_target_picked_twice_is_refused_by_name() {
        let mut s = import(&["a", "b"], &["x", "y"]);
        s.set_choice(0, 1);
        s.set_choice(1, 1);
        assert!(s.obstacle().unwrap().contains("“x”"));
    }

    #[test]
    fn the_combo_box_index_zero_is_skip() {
        let mut s = import(&["id"], &["id", "v"]);
        assert_eq!(s.targets(), names(&["(skip)", "id", "v"]));
        s.set_choice(0, 2);
        assert_eq!(s.choice, vec![Some(1)]);
        s.set_choice(0, 0);
        assert_eq!(s.choice, vec![None]);
        s.set_choice(0, 99);
        assert_eq!(
            s.choice,
            vec![None],
            "an index past the end is a skip, not a panic"
        );
    }

    #[test]
    fn create_apply_waits_for_the_sql_of_the_current_input() {
        let input = CreateInput {
            schema: "main".into(),
            name: "t".into(),
        };
        let mut s = CreateSheet {
            tab: TabId(1),
            path: "t.csv".into(),
            format: Format::Csv,
            inferred: std::sync::Arc::new(arrow::datatypes::Schema::empty()),
            input: input.clone(),
            written: Some(Written::new(input, "CREATE TABLE t".into())),
            failure: None,
            applying: false,
        };
        assert_eq!(s.apply_sql(), Some("CREATE TABLE t"));
        s.input.name = "u".into();
        assert_eq!(
            s.apply_sql(),
            None,
            "the SQL on screen describes another name"
        );
        s.input.name = "t".into();
        s.applying = true;
        assert_eq!(s.apply_sql(), None, "no second Apply while one runs");
    }

    #[test]
    fn the_status_line_counts_rows() {
        assert_eq!(
            running_line(Kind::Export, 120_000, false),
            "Exporting · 120,000 rows"
        );
        assert_eq!(running_line(Kind::Import, 1, false), "Importing · 1 row");
        assert_eq!(
            running_line(Kind::Transfer, 5, true),
            "Transferring · stopping…"
        );
        assert_eq!(grouped(999), "999");
        assert_eq!(grouped(1_000_000), "1,000,000");
    }

    #[test]
    fn names_are_made_safe() {
        assert_eq!(
            default_file_name("my table", ExportFormat::Csv),
            "my_table.csv"
        );
        assert_eq!(default_file_name("", ExportFormat::Sql), "result.sql");
        assert_eq!(
            table_name_from_file(std::path::Path::new("/a/my data.csv")),
            "my_data"
        );
        assert_eq!(
            table_name_from_file(std::path::Path::new("2024.csv")),
            "t_2024"
        );
    }

    #[test]
    fn the_transfer_sheet_needs_a_target_and_a_name() {
        let mut s = TransferSheet {
            tab: TabId(1),
            statement: "SELECT 1".into(),
            targets: vec![(TabId(2), "B".into())],
            picked: 0,
            table: String::new(),
            failure: None,
        };
        assert!(s.obstacle().unwrap().contains("table"));
        s.table = "t".into();
        assert!(s.obstacle().is_none());
        assert_eq!(s.target_tab(), Some(TabId(2)));
        s.picked = 3;
        assert!(s.obstacle().is_some());
    }
}
