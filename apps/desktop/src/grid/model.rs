//! The grid's rows as a `slint::Model`.
//!
//! The batches the cursor returned are kept as they came (Arrow columns); nothing is
//! converted to strings until `row_data` is asked for a row, and Slint only asks for the
//! rows it draws. `append` notifies `row_added(old_len, n)`, so a ListView that is mid-scroll
//! keeps its place when the next page arrives.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use arrow::array::RecordBatch;
use arrow::datatypes::{DataType, Field, Schema, SchemaRef};
use slint::{Model, ModelNotify, ModelRc, ModelTracker, SharedString, VecModel};

use super::format;
use crate::app::GridRowData;

/// What has been fetched so far.
pub struct GridData {
    pub schema: SchemaRef,
    pub batches: Vec<RecordBatch>,
    /// Rows retained, over all batches.
    pub rows: usize,
    /// The cursor said there is nothing more.
    pub exhausted: bool,
}

impl GridData {
    fn empty() -> Self {
        GridData {
            schema: Arc::new(Schema::empty()),
            batches: Vec::new(),
            rows: 0,
            exhausted: false,
        }
    }
}

/// Narrowest a column can be dragged to.
pub const MIN_COLUMN_WIDTH: f32 = 48.0;

/// What the grid draws over the rows as they were read: staged edits (Phase 12). Nothing
/// here is in the batches; discarding the edits is clearing this.
#[derive(Default)]
struct Overlay {
    /// `(row, col)` → the staged value (`None` is NULL).
    cells: HashMap<(usize, usize), Option<String>>,
    deleted: HashSet<usize>,
    /// New rows, drawn after the last row read.
    inserts: Vec<Vec<Option<String>>>,
}

/// `GridRowData::state`.
pub const ROW_NORMAL: i32 = 0;
pub const ROW_DELETED: i32 = 2;
pub const ROW_NEW: i32 = 3;

pub struct GridModel {
    data: Rc<RefCell<GridData>>,
    overlay: RefCell<Overlay>,
    /// First row of each batch, for finding the batch a row is in.
    starts: RefCell<Vec<usize>>,
    notify: ModelNotify,
    widths: Rc<VecModel<f32>>,
    /// `n + 1` entries: the left edge of each column, then the total width.
    offsets: Rc<VecModel<f32>>,
    /// The name of a trailing column the driver adds to every page whether or not anything lands
    /// in it (MongoDB's `_extra`, Elasticsearch's `_source_extra`), set by the owner before a reset.
    invented_tail: Cell<Option<&'static str>>,
    /// That column exists in the schema but nothing has been read into it: it is not drawn until a
    /// row has a value there.
    tail_hidden: Cell<bool>,
}

impl Default for GridModel {
    fn default() -> Self {
        Self::new()
    }
}

impl GridModel {
    pub fn new() -> Self {
        GridModel {
            data: Rc::new(RefCell::new(GridData::empty())),
            overlay: RefCell::new(Overlay::default()),
            starts: RefCell::new(Vec::new()),
            notify: ModelNotify::default(),
            widths: Rc::new(VecModel::default()),
            offsets: Rc::new(VecModel::from(vec![0.0])),
            invented_tail: Cell::new(None),
            tail_hidden: Cell::new(false),
        }
    }

    /// Names the trailing column this result's driver invents, for the next `reset`. A column of
    /// that name that a table really has is not the driver's, hence the owner (who knows the
    /// driver) says it rather than the model guessing from the name alone.
    pub fn set_invented_tail(&self, name: Option<&'static str>) {
        self.invented_tail.set(name);
    }

    /// How many columns are drawn: all of them, less an invented tail still empty in every row.
    pub fn visible_columns(&self) -> usize {
        let n = self.data.borrow().schema.fields().len();
        n - usize::from(self.tail_hidden.get())
    }

    pub fn widths(&self) -> ModelRc<f32> {
        ModelRc::from(self.widths.clone())
    }

    pub fn offsets(&self) -> ModelRc<f32> {
        ModelRc::from(self.offsets.clone())
    }

    /// Rows read from the database, not counting staged new rows.
    pub fn rows(&self) -> usize {
        self.data.borrow().rows
    }

    /// Rows drawn: those read plus the staged new ones.
    pub fn total_rows(&self) -> usize {
        self.data.borrow().rows + self.overlay.borrow().inserts.len()
    }

    pub fn set_exhausted(&self, exhausted: bool) {
        self.data.borrow_mut().exhausted = exhausted;
    }

    pub fn schema(&self) -> SchemaRef {
        self.data.borrow().schema.clone()
    }

    /// Starts a new result: no rows, this schema. Column widths are kept when the columns
    /// are the same ones (a re-sort of the same table), and chosen afresh when they are not.
    pub fn reset(&self, schema: SchemaRef) {
        let same = {
            let old = self.data.borrow();
            old.schema.fields().len() == schema.fields().len()
                && old
                    .schema
                    .fields()
                    .iter()
                    .zip(schema.fields().iter())
                    .all(|(a, b)| a.name() == b.name())
        };
        if !same {
            let widths: Vec<f32> = schema.fields().iter().map(|f| default_width(f)).collect();
            self.widths.set_vec(widths);
        }
        let tail = self.invented_tail.get();
        self.tail_hidden.set(
            schema.fields().len() > 1
                && tail.is_some_and(|t| schema.fields().last().is_some_and(|f| f.name() == t)),
        );
        *self.data.borrow_mut() = GridData {
            schema,
            batches: Vec::new(),
            rows: 0,
            exhausted: false,
        };
        self.starts.borrow_mut().clear();
        *self.overlay.borrow_mut() = Overlay::default();
        self.recompute_offsets();
        self.notify.reset();
    }

    /// Adds the next page. An empty batch adds nothing. True when this page made a hidden
    /// trailing column appear, so the caller must project the columns again.
    pub fn append(&self, batch: RecordBatch) -> bool {
        let n = batch.num_rows();
        if n == 0 {
            return false;
        }
        let reveal = self.tail_hidden.get()
            && batch
                .columns()
                .last()
                .is_some_and(|c| c.null_count() < c.len());
        if reveal {
            self.tail_hidden.set(false);
            self.recompute_offsets();
        }
        let old = {
            let mut data = self.data.borrow_mut();
            let old = data.rows;
            data.rows += n;
            data.batches.push(batch);
            old
        };
        self.starts.borrow_mut().push(old);
        // Staged new rows sit after the rows read, so rows arriving shift them: a view told
        // only "n rows added at old" would draw them in the wrong place.
        // Rows already drawn have no cell for a column that has just appeared.
        if self.overlay.borrow().inserts.is_empty() && !reveal {
            self.notify.row_added(old, n);
        } else {
            self.notify.reset();
        }
        reveal
    }

    /// The text of one cell, or `None` for NULL (not the empty string). Named in the brief's API;
    /// the grid draws through `row_data`, and Phase 16 (copy, value pane) is its caller.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn cell_text(&self, row: usize, col: usize) -> Option<String> {
        let (batch, index) = self.locate(row)?;
        let column = batch.columns().get(col)?;
        format::cell_text(column.as_ref(), index)
    }

    /// What the cell holds now, in full: the staged value if there is one, else the stored one.
    /// `None` when the row or column is not there.
    pub fn stored_cell(&self, row: usize, col: usize) -> Option<format::Stored> {
        let base = self.data.borrow().rows;
        {
            let o = self.overlay.borrow();
            let staged = |v: &Option<String>| match v {
                Some(t) => format::Stored::Text(t.clone()),
                None => format::Stored::Null,
            };
            if row >= base {
                return o.inserts.get(row - base)?.get(col).map(staged);
            }
            if let Some(v) = o.cells.get(&(row, col)) {
                return Some(staged(v));
            }
        }
        let (batch, index) = self.locate(row)?;
        let column = batch.columns().get(col)?;
        Some(format::stored(column.as_ref(), index))
    }

    /// The cell as the database holds it (not as staged), for naming a row and for editing.
    /// `Err` for values that have no text form to put back.
    pub fn raw_cell(&self, row: usize, col: usize) -> Result<Option<String>, String> {
        let (batch, index) = self
            .locate(row)
            .ok_or_else(|| "that row is no longer loaded".to_string())?;
        let column = batch
            .columns()
            .get(col)
            .ok_or_else(|| "no such column".to_string())?;
        format::raw_text(column.as_ref(), index)
    }

    /// What the cell holds now: the staged value if there is one.
    pub fn current_cell(&self, row: usize, col: usize) -> Result<Option<String>, String> {
        let overlay = self.overlay.borrow();
        if row >= self.data.borrow().rows {
            return overlay
                .inserts
                .get(row - self.data.borrow().rows)
                .and_then(|r| r.get(col))
                .cloned()
                .ok_or_else(|| "that row is no longer there".to_string());
        }
        if let Some(v) = overlay.cells.get(&(row, col)) {
            return Ok(v.clone());
        }
        drop(overlay);
        self.raw_cell(row, col)
    }

    /// Shows `value` in a cell (`None` clears the staged value).
    pub fn set_staged_cell(&self, row: usize, col: usize, value: Option<Option<String>>) {
        {
            let mut o = self.overlay.borrow_mut();
            match value {
                Some(v) => {
                    o.cells.insert((row, col), v);
                }
                None => {
                    o.cells.remove(&(row, col));
                }
            }
        }
        self.notify.row_changed(row);
    }

    pub fn set_deleted(&self, row: usize, deleted: bool) {
        {
            let mut o = self.overlay.borrow_mut();
            if deleted {
                o.deleted.insert(row);
                o.cells.retain(|(r, _), _| *r != row);
            } else {
                o.deleted.remove(&row);
            }
        }
        self.notify.row_changed(row);
    }

    pub fn is_deleted(&self, row: usize) -> bool {
        self.overlay.borrow().deleted.contains(&row)
    }

    /// Appends a staged new row; returns its row index in the grid.
    pub fn push_insert(&self, values: Vec<Option<String>>) -> usize {
        let at = {
            let mut o = self.overlay.borrow_mut();
            o.inserts.push(values);
            self.data.borrow().rows + o.inserts.len() - 1
        };
        self.notify.row_added(at, 1);
        at
    }

    pub fn set_insert_cell(&self, row: usize, col: usize, value: Option<String>) {
        let base = self.data.borrow().rows;
        let Some(i) = row.checked_sub(base) else {
            return;
        };
        let changed = {
            let mut o = self.overlay.borrow_mut();
            match o.inserts.get_mut(i).and_then(|r| r.get_mut(col)) {
                Some(cell) => {
                    *cell = value;
                    true
                }
                None => false,
            }
        };
        if changed {
            self.notify.row_changed(row);
        }
    }

    pub fn remove_insert(&self, row: usize) {
        let base = self.data.borrow().rows;
        let Some(i) = row.checked_sub(base) else {
            return;
        };
        {
            let mut o = self.overlay.borrow_mut();
            if i >= o.inserts.len() {
                return;
            }
            o.inserts.remove(i);
        }
        self.notify.row_removed(row, 1);
    }

    /// Replaces the staged new rows (after a re-browse that kept some).
    pub fn set_inserts(&self, rows: Vec<Vec<Option<String>>>) {
        self.overlay.borrow_mut().inserts = rows;
        self.notify.reset();
    }

    /// Drops every staged change from view.
    pub fn clear_overlay(&self) {
        let touched: Vec<usize> = {
            let o = self.overlay.borrow();
            let mut rows: Vec<usize> = o.cells.keys().map(|(r, _)| *r).collect();
            rows.extend(o.deleted.iter().copied());
            rows.sort_unstable();
            rows.dedup();
            rows
        };
        let (base, inserted) = {
            let mut o = self.overlay.borrow_mut();
            let n = o.inserts.len();
            *o = Overlay::default();
            (self.data.borrow().rows, n)
        };
        for r in touched {
            self.notify.row_changed(r);
        }
        if inserted > 0 {
            self.notify.row_removed(base, inserted);
        }
    }

    /// Sets one column's width, never below [`MIN_COLUMN_WIDTH`].
    pub fn set_width(&self, col: usize, width: f32) {
        if col < self.widths.row_count() {
            self.widths.set_row_data(col, width.max(MIN_COLUMN_WIDTH));
            self.recompute_offsets();
        }
    }

    #[cfg(test)]
    pub fn column_count(&self) -> usize {
        self.widths.row_count()
    }

    fn recompute_offsets(&self) {
        let mut widths: Vec<f32> = self.widths.iter().collect();
        if self.tail_hidden.get()
            && let Some(last) = widths.last_mut()
        {
            *last = 0.0;
        }
        self.offsets.set_vec(offsets_of(&widths));
    }

    fn locate(&self, row: usize) -> Option<(RecordBatch, usize)> {
        let starts = self.starts.borrow();
        let i = starts.partition_point(|s| *s <= row).checked_sub(1)?;
        let data = self.data.borrow();
        let batch = data.batches.get(i)?;
        let index = row - starts[i];
        (index < batch.num_rows()).then(|| (batch.clone(), index))
    }
}

impl Model for GridModel {
    type Data = GridRowData;

    fn row_count(&self) -> usize {
        self.data.borrow().rows + self.overlay.borrow().inserts.len()
    }

    /// One row's cells, formatted now. [`format::NULL_CELL`] stands for NULL. Staged edits
    /// are drawn over what was read.
    fn row_data(&self, row: usize) -> Option<Self::Data> {
        let overlay = self.overlay.borrow();
        let shown = |v: &Option<String>| match v {
            Some(text) => SharedString::from(format::display_text(text)),
            None => SharedString::from(format::NULL_CELL),
        };
        let base = self.data.borrow().rows;
        if row >= base {
            let values = overlay.inserts.get(row - base)?;
            let cells: Vec<SharedString> = values
                .iter()
                .take(self.visible_columns())
                .map(shown)
                .collect();
            return Some(GridRowData {
                cells: ModelRc::from(Rc::new(VecModel::from(cells))),
                edited: ModelRc::default(),
                state: ROW_NEW,
            });
        }
        let (batch, index) = self.locate(row)?;
        let mut edited = Vec::new();
        let cells: Vec<SharedString> = batch
            .columns()
            .iter()
            .take(self.visible_columns())
            .enumerate()
            .map(|(c, array)| match overlay.cells.get(&(row, c)) {
                Some(v) => {
                    edited.resize(c + 1, false);
                    edited[c] = true;
                    shown(v)
                }
                None => SharedString::from(format::cell_for_slint(array.as_ref(), index)),
            })
            .collect();
        Some(GridRowData {
            cells: ModelRc::from(Rc::new(VecModel::from(cells))),
            edited: if edited.is_empty() {
                ModelRc::default()
            } else {
                ModelRc::from(Rc::new(VecModel::from(edited)))
            },
            state: if overlay.deleted.contains(&row) {
                ROW_DELETED
            } else {
                ROW_NORMAL
            },
        })
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.notify
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// A starting width for a column: wide enough for its name and type, more for text.
pub fn default_width(field: &Field) -> f32 {
    let label = field.name().chars().count();
    let ty = format::column_type_label(field).chars().count();
    let header = (label.max(ty) as f32) * 7.0 + 36.0;
    let body = match field.data_type() {
        DataType::Boolean => 72.0,
        DataType::Int8 | DataType::Int16 | DataType::Int32 | DataType::Int64 => 96.0,
        DataType::UInt8 | DataType::UInt16 | DataType::UInt32 | DataType::UInt64 => 96.0,
        DataType::Utf8 | DataType::LargeUtf8 | DataType::Utf8View => 180.0,
        _ => 150.0,
    };
    header.max(body).clamp(MIN_COLUMN_WIDTH, 360.0)
}

/// Left edges followed by the total: `[0, w0, w0+w1, …]`.
pub fn offsets_of(widths: &[f32]) -> Vec<f32> {
    let mut out = Vec::with_capacity(widths.len() + 1);
    let mut x = 0.0;
    out.push(x);
    for w in widths {
        x += w;
        out.push(x);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use arrow::array::{ArrayRef, Int32Array, StringArray};

    fn schema() -> SchemaRef {
        Arc::new(Schema::new(vec![
            Field::new("id", DataType::Int32, false),
            Field::new("name", DataType::Utf8, true),
        ]))
    }

    fn batch(ids: &[i32], names: &[Option<&str>]) -> RecordBatch {
        let cols: Vec<ArrayRef> = vec![
            Arc::new(Int32Array::from(ids.to_vec())),
            Arc::new(StringArray::from(names.to_vec())),
        ];
        RecordBatch::try_new(schema(), cols).unwrap()
    }

    #[test]
    fn rows_span_batches_and_cells_are_formatted_on_request() {
        let m = GridModel::new();
        m.reset(schema());
        m.append(batch(&[1, 2], &[Some("a"), None]));
        m.append(batch(&[3], &[Some("")]));
        assert_eq!(m.row_count(), 3);
        assert_eq!(m.cell_text(0, 0).as_deref(), Some("1"));
        assert_eq!(m.cell_text(1, 1), None, "NULL");
        assert_eq!(
            m.cell_text(2, 1).as_deref(),
            Some(""),
            "empty string is not NULL"
        );
        assert_eq!(m.cell_text(2, 0).as_deref(), Some("3"), "second batch");
        assert_eq!(m.cell_text(3, 0), None, "past the end");
        let row = m.row_data(1).unwrap().cells;
        assert_eq!(row.row_data(0).unwrap().as_str(), "2");
        assert_eq!(row.row_data(1).unwrap().as_str(), format::NULL_CELL);
        assert!(m.row_data(3).is_none());
    }

    /// A driver adds `_extra` to every page; a page of uniform documents would show a column of
    /// NULLs. It stays out until a row has a value there, and then it is there for good.
    #[test]
    fn an_invented_tail_is_hidden_until_a_row_has_a_value_in_it() {
        let m = GridModel::new();
        m.set_invented_tail(Some("name"));
        m.reset(schema());
        assert_eq!(m.visible_columns(), 1);
        assert_eq!(
            m.offsets.row_data(1),
            m.offsets.row_data(m.offsets.row_count() - 1)
        );
        let total_without = m.offsets.row_data(m.offsets.row_count() - 1).unwrap();
        assert_eq!(
            total_without,
            m.widths.row_data(0).unwrap(),
            "no room kept for it"
        );
        assert!(!m.append(batch(&[1, 2], &[None, None])));
        assert_eq!(m.visible_columns(), 1, "all NULL so far");
        assert_eq!(
            m.row_data(0).unwrap().cells.row_count(),
            1,
            "the row has no cell for the hidden column either"
        );
        assert!(
            m.append(batch(&[3], &[Some("{\"x\":1}")])),
            "a value: the caller must redraw"
        );
        assert_eq!(m.visible_columns(), 2);
        assert_eq!(m.row_data(0).unwrap().cells.row_count(), 2);
        // A table that really has a column of that name is not the driver's: only an owner who
        // says so gets the hiding.
        let plain = GridModel::new();
        plain.reset(schema());
        assert_eq!(plain.visible_columns(), 2);
    }

    #[test]
    fn append_and_reset_keep_the_row_count_right() {
        // What this does NOT check: that `row_added(old_len, n)` / `reset()` reach a view.
        // `slint::ModelPeer` is a struct and a listener needs i-slint-core's internal
        // `ModelChangeListener`; that path is exercised by the real ListView in
        // `--bench-scroll`, which fails if the view is not told about appended rows.
        let m = GridModel::new();
        m.reset(schema());
        assert_eq!(m.row_count(), 0);
        m.append(batch(&[1, 2, 3], &[None, None, None]));
        assert_eq!(m.row_count(), 3);
        m.append(batch(&[], &[]));
        assert_eq!(m.row_count(), 3, "an empty batch adds nothing");
        m.append(batch(&[4], &[None]));
        assert_eq!(m.row_count(), 4);
        m.reset(schema());
        assert_eq!(m.row_count(), 0);
        assert!(m.row_data(0).is_none());
    }

    #[test]
    fn widths_survive_a_reset_to_the_same_columns_and_not_to_other_ones() {
        let m = GridModel::new();
        m.reset(schema());
        assert_eq!(m.column_count(), 2);
        m.set_width(0, 300.0);
        m.set_width(1, 10.0);
        assert_eq!(m.widths.row_data(0), Some(300.0));
        assert_eq!(
            m.widths.row_data(1),
            Some(MIN_COLUMN_WIDTH),
            "never below the minimum"
        );
        m.reset(schema());
        assert_eq!(
            m.widths.row_data(0),
            Some(300.0),
            "same columns keep the user's widths"
        );
        let other = Arc::new(Schema::new(vec![Field::new("x", DataType::Utf8, true)]));
        m.reset(other);
        assert_eq!(m.column_count(), 1);
        assert_ne!(m.widths.row_data(0), Some(300.0));
    }

    #[test]
    fn offsets_are_running_sums_with_the_total_last() {
        assert_eq!(offsets_of(&[]), vec![0.0]);
        assert_eq!(offsets_of(&[10.0, 20.0, 5.0]), vec![0.0, 10.0, 30.0, 35.0]);
        let m = GridModel::new();
        m.reset(schema());
        m.set_width(0, 100.0);
        m.set_width(1, 50.0);
        let o: Vec<f32> = m.offsets.iter().collect();
        assert_eq!(o, vec![0.0, 100.0, 150.0]);
    }

    #[test]
    fn staged_edits_are_drawn_over_the_rows_and_discarded_with_one_call() {
        let m = GridModel::new();
        m.reset(schema());
        m.append(batch(&[1, 2], &[Some("a"), None]));
        m.set_staged_cell(0, 1, Some(Some("z".into())));
        m.set_deleted(1, true);
        let at = m.push_insert(vec![None, Some("new".into())]);
        assert_eq!(at, 2);
        assert_eq!(m.row_count(), 3);
        let r0 = m.row_data(0).unwrap();
        assert_eq!(r0.cells.row_data(1).unwrap().as_str(), "z");
        assert_eq!(r0.edited.row_data(1), Some(true));
        assert!(!r0.edited.row_data(0).unwrap_or(false));
        assert_eq!(m.row_data(1).unwrap().state, ROW_DELETED);
        let r2 = m.row_data(2).unwrap();
        assert_eq!(r2.state, ROW_NEW);
        assert_eq!(r2.cells.row_data(0).unwrap().as_str(), format::NULL_CELL);
        assert_eq!(m.current_cell(0, 1), Ok(Some("z".into())));
        assert_eq!(m.raw_cell(0, 1), Ok(Some("a".into())));
        m.clear_overlay();
        assert_eq!(m.row_count(), 2);
        assert_eq!(
            m.row_data(0).unwrap().cells.row_data(1).unwrap().as_str(),
            "a"
        );
        assert_eq!(m.row_data(1).unwrap().state, ROW_NORMAL);
    }
}
