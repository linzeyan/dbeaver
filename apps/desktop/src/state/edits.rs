//! Staged row changes for one table in the Content tab: what the user edited, marked for
//! deletion or added, held until Save. Plain data, no Slint types.
//!
//! Rows are named by their [`RowKey`]: the values of the table's identity columns in the
//! row as it was read. A key that is changed by an edit still names the original row, so
//! the UPDATE's WHERE finds it.

use std::collections::{BTreeMap, BTreeSet};

use dbconn::{EditedCell, RowDelete, RowEdits, RowInsert, RowUpdate};

/// Identity-column values of a row as read, in identity-column order. `None` is NULL.
pub type RowKey = Vec<Option<String>>;

/// Said when an edit lands on a row that is marked for deletion.
pub const DELETED_ROW: &str = "this row is marked for deletion; restore it to edit it";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StagedChanges {
    pub schema: String,
    pub relation: String,
    /// The identity columns, in the order `RowKey`s list their values.
    pub key_columns: Vec<String>,
    /// Every column of the grid, in order: names the cells of `inserts`.
    pub columns: Vec<String>,
    pub updates: BTreeMap<RowKey, BTreeMap<String, Option<String>>>,
    pub deletes: BTreeSet<RowKey>,
    pub inserts: Vec<Vec<Option<String>>>,
}

impl StagedChanges {
    pub fn new(
        schema: &str,
        relation: &str,
        key_columns: Vec<String>,
        columns: Vec<String>,
    ) -> Self {
        StagedChanges {
            schema: schema.to_owned(),
            relation: relation.to_owned(),
            key_columns,
            columns,
            ..Default::default()
        }
    }

    pub fn is_empty(&self) -> bool {
        self.updates.is_empty() && self.deletes.is_empty() && self.inserts.is_empty()
    }

    /// `2 edited · 1 deleted · 1 new`, leaving out the zero counts. Empty when nothing is staged.
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        if !self.updates.is_empty() {
            parts.push(format!("{} edited", self.updates.len()));
        }
        if !self.deletes.is_empty() {
            parts.push(format!("{} deleted", self.deletes.len()));
        }
        if !self.inserts.is_empty() {
            parts.push(format!("{} new", self.inserts.len()));
        }
        parts.join(" · ")
    }

    /// Stages `column = value` on the original row `key`. `original` is what the cell holds
    /// in the database: setting a cell back to it removes the staged change.
    pub fn set_cell(
        &mut self,
        key: &RowKey,
        column: &str,
        original: &Option<String>,
        value: Option<String>,
    ) -> Result<(), String> {
        if self.deletes.contains(key) {
            return Err(DELETED_ROW.into());
        }
        if value == *original {
            if let Some(cells) = self.updates.get_mut(key) {
                cells.remove(column);
                if cells.is_empty() {
                    self.updates.remove(key);
                }
            }
            return Ok(());
        }
        self.updates
            .entry(key.clone())
            .or_default()
            .insert(column.to_owned(), value);
        Ok(())
    }

    /// The staged value of a cell of an existing row, if it was edited.
    pub fn staged_cell(&self, key: &RowKey, column: &str) -> Option<&Option<String>> {
        self.updates.get(key).and_then(|cells| cells.get(column))
    }

    /// Marks an existing row for deletion. Its staged cell edits are dropped: they would
    /// never be written.
    pub fn delete_row(&mut self, key: &RowKey) {
        self.updates.remove(key);
        self.deletes.insert(key.clone());
    }

    pub fn undelete_row(&mut self, key: &RowKey) {
        self.deletes.remove(key);
    }

    /// Adds an empty row (every cell NULL). Returns its index among the inserts.
    pub fn add_row(&mut self) -> usize {
        self.inserts.push(vec![None; self.columns.len()]);
        self.inserts.len() - 1
    }

    /// Adds a new row holding `values`, a copy of another row's cells. Returns its index.
    pub fn duplicate_row(&mut self, values: Vec<Option<String>>) -> usize {
        self.inserts.push(values);
        self.inserts.len() - 1
    }

    pub fn set_insert_cell(
        &mut self,
        row: usize,
        col: usize,
        value: Option<String>,
    ) -> Result<(), String> {
        let cell = self
            .inserts
            .get_mut(row)
            .and_then(|r| r.get_mut(col))
            .ok_or_else(|| "that new row is no longer there".to_string())?;
        *cell = value;
        Ok(())
    }

    pub fn remove_insert(&mut self, row: usize) {
        if row < self.inserts.len() {
            self.inserts.remove(row);
        }
    }

    /// Staged changes counted the way `to_row_edits` lists them: one per edited row, new row
    /// and deleted row.
    pub fn item_count(&self) -> usize {
        self.updates.len() + self.inserts.len() + self.deletes.len()
    }

    /// Forgets the first `n` changes in the order `to_row_edits` lists them (updates, then
    /// inserts, then deletes): the ones a save already ran before one failed.
    pub fn drop_first(&mut self, mut n: usize) {
        let keys: Vec<RowKey> = self.updates.keys().take(n).cloned().collect();
        n -= keys.len();
        for k in keys {
            self.updates.remove(&k);
        }
        let ins = n.min(self.inserts.len());
        self.inserts.drain(..ins);
        n -= ins;
        let keys: Vec<RowKey> = self.deletes.iter().take(n).cloned().collect();
        for k in keys {
            self.deletes.remove(&k);
        }
    }

    pub fn clear(&mut self) {
        self.updates.clear();
        self.deletes.clear();
        self.inserts.clear();
    }

    fn key_cells(&self, key: &RowKey) -> Vec<EditedCell> {
        self.key_columns
            .iter()
            .zip(key.iter())
            .map(|(column, value)| EditedCell {
                column: column.clone(),
                value: value.clone(),
            })
            .collect()
    }

    /// The change set in the core's shape. A new row sends only the cells that hold a value:
    /// a NULL cell is a column the user did not fill, left to the table's default (which is
    /// NULL when it has none).
    pub fn to_row_edits(&self) -> RowEdits {
        RowEdits {
            schema: self.schema.clone(),
            relation: self.relation.clone(),
            updates: self
                .updates
                .iter()
                .map(|(key, cells)| RowUpdate {
                    key: self.key_cells(key),
                    set: cells
                        .iter()
                        .map(|(column, value)| EditedCell {
                            column: column.clone(),
                            value: value.clone(),
                        })
                        .collect(),
                })
                .collect(),
            inserts: self
                .inserts
                .iter()
                .map(|row| RowInsert {
                    set: self
                        .columns
                        .iter()
                        .zip(row.iter())
                        .filter(|(_, v)| v.is_some())
                        .map(|(column, value)| EditedCell {
                            column: column.clone(),
                            value: value.clone(),
                        })
                        .collect(),
                })
                .collect(),
            deletes: self
                .deletes
                .iter()
                .map(|key| RowDelete {
                    key: self.key_cells(key),
                })
                .collect(),
        }
    }

    /// What closing with these staged would lose, for the Save / Discard / Cancel question.
    pub fn loss_sentence(&self) -> String {
        format!(
            "{} on {}{} would be lost",
            self.summary(),
            if self.schema.is_empty() {
                String::new()
            } else {
                format!("{}.", self.schema)
            },
            self.relation
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn staged() -> StagedChanges {
        StagedChanges::new(
            "main",
            "t",
            vec!["id".into()],
            vec!["id".into(), "name".into(), "note".into()],
        )
    }
    fn key(id: &str) -> RowKey {
        vec![Some(id.to_owned())]
    }
    fn s(v: &str) -> Option<String> {
        Some(v.to_owned())
    }

    #[test]
    fn stage_and_unstage_a_cell() {
        let mut c = staged();
        c.set_cell(&key("1"), "name", &s("a"), s("b")).unwrap();
        assert_eq!(c.staged_cell(&key("1"), "name"), Some(&s("b")));
        assert_eq!(c.summary(), "1 edited");
        // Typing the original back is not a change.
        c.set_cell(&key("1"), "name", &s("a"), s("a")).unwrap();
        assert!(c.is_empty());
        c.set_cell(&key("1"), "name", &s("a"), None).unwrap();
        assert_eq!(c.staged_cell(&key("1"), "name"), Some(&None));
        c.set_cell(&key("1"), "name", &s("a"), s("a")).unwrap();
        assert!(c.is_empty());
    }

    #[test]
    fn a_deleted_row_refuses_edits_with_a_sentence() {
        let mut c = staged();
        c.delete_row(&key("1"));
        let err = c.set_cell(&key("1"), "name", &s("a"), s("b")).unwrap_err();
        assert!(err.contains("marked for deletion"), "{err}");
        assert_eq!(err, DELETED_ROW);
        c.undelete_row(&key("1"));
        assert!(c.set_cell(&key("1"), "name", &s("a"), s("b")).is_ok());
    }

    #[test]
    fn deleting_drops_the_rows_staged_edits() {
        let mut c = staged();
        c.set_cell(&key("1"), "name", &s("a"), s("b")).unwrap();
        c.delete_row(&key("1"));
        assert!(c.updates.is_empty());
        assert_eq!(c.summary(), "1 deleted");
    }

    #[test]
    fn duplicate_copies_values_into_a_new_insert() {
        let mut c = staged();
        let i = c.duplicate_row(vec![s("1"), s("a"), None]);
        c.set_insert_cell(i, 1, s("z")).unwrap();
        assert_eq!(c.inserts[0], vec![s("1"), s("z"), None]);
        assert!(c.set_insert_cell(5, 0, None).is_err());
        let j = c.add_row();
        assert_eq!(c.inserts[j], vec![None, None, None]);
        assert_eq!(c.summary(), "2 new");
    }

    #[test]
    fn summary_lists_each_kind() {
        let mut c = staged();
        c.set_cell(&key("1"), "name", &s("a"), s("b")).unwrap();
        c.set_cell(&key("2"), "name", &s("a"), s("b")).unwrap();
        c.delete_row(&key("3"));
        c.add_row();
        assert_eq!(c.summary(), "2 edited · 1 deleted · 1 new");
        assert!(c.loss_sentence().contains("main.t"));
    }

    #[test]
    fn conversion_keeps_nulls_apart_from_empty_strings() {
        let mut c = staged();
        c.set_cell(&key("1"), "name", &s("a"), None).unwrap();
        c.set_cell(&key("1"), "note", &s("x"), s("")).unwrap();
        c.delete_row(&vec![None]);
        c.duplicate_row(vec![s("9"), s(""), None]);
        let e = c.to_row_edits();
        assert_eq!(e.updates.len(), 1);
        let set = &e.updates[0].set;
        let name = set.iter().find(|x| x.column == "name").unwrap();
        let note = set.iter().find(|x| x.column == "note").unwrap();
        assert_eq!(name.value, None);
        assert_eq!(note.value, s(""));
        assert_eq!(e.updates[0].key[0].value, s("1"));
        assert_eq!(e.deletes[0].key[0].value, None);
        // The new row names the cells that hold a value, empty string included.
        let cols: Vec<_> = e.inserts[0].set.iter().map(|x| x.column.as_str()).collect();
        assert_eq!(cols, ["id", "name"]);
    }

    #[test]
    fn drop_first_follows_the_order_statements_are_written_in() {
        let mut c = staged();
        c.set_cell(&key("1"), "name", &s("a"), s("b")).unwrap();
        c.add_row();
        c.delete_row(&key("3"));
        assert_eq!(c.item_count(), 3);
        c.drop_first(2);
        assert_eq!(c.summary(), "1 deleted");
        c.drop_first(5);
        assert!(c.is_empty());
    }
}
