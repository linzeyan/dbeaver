//! The Structure tab's DDL sheets (Phase 14) as plain data: columns, indexes, constraints.
//! Each sheet is one variant of `state::ddl::Input`, so the preview-then-apply rule (`Written<I>`,
//! tickets, staleness) is the one Phase 13 built. No Slint types here; `ddl_ui.rs` projects them
//! into `ColumnUi`, `IndexUi` and `ConstraintUi`.

pub mod columns;
pub mod constraints;
pub mod indexes;

/// The sentence added to a Phase-14 sheet's consequence line while the tab has an open
/// transaction. The server decides whether the statement joins it (PostgreSQL does; MySQL commits
/// implicitly), so the sheet says so instead of guessing.
pub fn transaction_note(open: bool) -> Option<&'static str> {
    open.then_some(
        "This tab has an open transaction: the statement runs inside it, and the server decides \
         whether it can be rolled back (MySQL commits DDL implicitly).",
    )
}

/// `schema.name`, or just `name` where there is no schema.
pub fn qualified(schema: &str, name: &str) -> String {
    if schema.is_empty() {
        name.to_owned()
    } else {
        format!("{schema}.{name}")
    }
}

/// Moves nothing: the key rows of an index or a unique constraint, in order, each a position in
/// the table's columns or still unchosen. Shared by both forms so the rules are one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyRows {
    pub rows: Vec<Option<usize>>,
    /// How many columns the table has: the form cannot hold more rows than that.
    pub table_columns: usize,
}

impl KeyRows {
    /// One unchosen row, which is what a new form starts with.
    pub fn new(table_columns: usize) -> Self {
        KeyRows {
            rows: vec![None],
            table_columns,
        }
    }

    /// Add is disabled once there is a row for every column of the table.
    pub fn can_add(&self) -> bool {
        self.rows.len() < self.table_columns
    }

    /// The last row cannot be removed: a key over nothing is not a key.
    pub fn can_remove(&self) -> bool {
        self.rows.len() > 1
    }

    pub fn add(&mut self) {
        if self.can_add() {
            self.rows.push(None);
        }
    }

    pub fn remove(&mut self, index: usize) {
        if self.can_remove() && index < self.rows.len() {
            self.rows.remove(index);
        }
    }

    pub fn set(&mut self, index: usize, column: Option<usize>) {
        if let Some(row) = self.rows.get_mut(index) {
            *row = column;
        }
    }

    /// The chosen column names in row order, or the sentence naming the first unchosen row.
    pub fn names(&self, available: &[String]) -> Result<Vec<String>, String> {
        self.rows
            .iter()
            .enumerate()
            .map(|(i, row)| {
                row.and_then(|c| available.get(c))
                    .cloned()
                    .ok_or_else(|| format!("Choose a column for row {}.", i + 1))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_key_row_cannot_be_removed() {
        let mut keys = KeyRows::new(3);
        assert!(!keys.can_remove());
        keys.remove(0);
        assert_eq!(keys.rows.len(), 1);
        keys.add();
        assert!(keys.can_remove());
        keys.remove(0);
        assert_eq!(keys.rows.len(), 1);
    }

    #[test]
    fn add_is_disabled_when_rows_equal_the_column_count() {
        let mut keys = KeyRows::new(2);
        assert!(keys.can_add());
        keys.add();
        assert_eq!(keys.rows.len(), 2);
        assert!(!keys.can_add());
        keys.add();
        assert_eq!(keys.rows.len(), 2, "no row past the column count");
    }

    #[test]
    fn an_unchosen_row_is_answered_in_the_form() {
        let available = vec!["a".to_string(), "b".to_string()];
        let mut keys = KeyRows::new(2);
        assert_eq!(
            keys.names(&available),
            Err("Choose a column for row 1.".into())
        );
        keys.set(0, Some(1));
        keys.add();
        keys.set(1, Some(0));
        assert_eq!(keys.names(&available), Ok(vec!["b".into(), "a".into()]));
    }

    #[test]
    fn a_transaction_is_named_only_while_open() {
        assert!(transaction_note(true).unwrap().contains("open transaction"));
        assert!(transaction_note(false).is_none());
    }

    use super::columns::{ColumnOp, ColumnSheet};
    use super::indexes::{IndexOp, IndexSheet};
    use dbengine::{ConnectRequest, Connection};

    async fn sqlite(dir: &tempfile::TempDir) -> Connection {
        let path = dir.path().join("p14.db");
        std::fs::File::create(&path).unwrap();
        Connection::open(ConnectRequest {
            url: format!("sqlite://{}", path.display()),
            bastion: None,
            timeout: None,
        })
        .await
        .expect("sqlite opens")
    }

    async fn run(conn: &Connection, sql: &str) {
        dbengine::ops::ddl::apply(conn, sql, true)
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
    }

    async fn column_names(conn: &Connection) -> Vec<String> {
        conn.driver()
            .columns("main", "t")
            .await
            .unwrap()
            .into_iter()
            .map(|c| c.name)
            .collect()
    }

    #[test]
    fn sqlite_columns_and_indexes_through_the_sheets() {
        dbengine::runtime().block_on(async {
            let dir = tempfile::tempdir().unwrap();
            let conn = sqlite(&dir).await;
            run(
                &conn,
                "CREATE TABLE t (id INTEGER PRIMARY KEY, a TEXT, b TEXT)",
            )
            .await;

            // The surface: SQLite changes columns, indexes; it cannot alter a column.
            let surface = conn.surface();
            assert!(surface.changes_columns && surface.changes_indexes);
            assert!(!dbddl::alters_columns(&dbsql::SQLITE));
            assert!(!surface.alters_columns, "the Edit Column item is absent");

            // Add column.
            let mut sheet = ColumnSheet::add("main", "t");
            let ColumnOp::Add(d) = &mut sheet.op else {
                panic!()
            };
            d.name = "note".into();
            run(&conn, &sheet.write(&conn).await.expect("add is written")).await;
            assert!(column_names(&conn).await.contains(&"note".to_string()));

            // Rename.
            let sheet = ColumnSheet {
                op: ColumnOp::Rename {
                    name: "note".into(),
                    to: "remark".into(),
                },
                ..ColumnSheet::add("main", "t")
            };
            run(&conn, &sheet.write(&conn).await.expect("rename is written")).await;
            let names = column_names(&conn).await;
            assert!(names.contains(&"remark".to_string()) && !names.contains(&"note".to_string()));

            // Drop.
            let sheet = ColumnSheet::drop("main", "t", "remark");
            run(&conn, &sheet.write(&conn).await.expect("drop is written")).await;
            assert!(!column_names(&conn).await.contains(&"remark".to_string()));

            // Create an index on two columns, in the order the rows say (b, then a).
            let names = column_names(&conn).await;
            let mut sheet = IndexSheet::create("main", "t", names.clone(), &[]);
            let pos = |n: &str| names.iter().position(|c| c == n);
            let IndexOp::Create { name, keys, .. } = &mut sheet.op else {
                panic!()
            };
            *name = "by_ba".into();
            keys.set(0, pos("b"));
            keys.add();
            keys.set(1, pos("a"));
            run(&conn, &sheet.write(&conn).await.expect("index is written")).await;
            let indexes = conn.driver().indexes("main", "t").await.unwrap();
            let made = indexes.iter().find(|i| i.name == "by_ba").expect("listed");
            assert_eq!(made.columns, vec!["b", "a"]);
            assert!(super::indexes::can_drop(made));

            // Drop the index.
            let sheet = IndexSheet::drop("main", "t", made).expect("a plain index can be dropped");
            run(
                &conn,
                &sheet.write(&conn).await.expect("drop index is written"),
            )
            .await;
            let indexes = conn.driver().indexes("main", "t").await.unwrap();
            assert!(indexes.iter().all(|i| i.name != "by_ba"));

            // A view's columns are refused by the core, in words, where the SQL would be.
            run(&conn, "CREATE VIEW v AS SELECT a FROM t").await;
            let on_view = ColumnSheet::add("main", "v");
            let ColumnOp::Add(mut d) = on_view.op.clone() else {
                panic!()
            };
            d.name = "x".into();
            let on_view = ColumnSheet {
                op: ColumnOp::Add(d),
                ..on_view
            };
            assert!(on_view.write(&conn).await.is_err());
        });
    }
}
