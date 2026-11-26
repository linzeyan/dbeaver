//! Viewing and navigating the grid (Phase 16): the inspector strip, the value pane, the record
//! view, find, copy, filter-by-value, and the Back / Forward buttons. The rules that need no
//! window — which mode a value shows in, the hex dump, the model as something find can search —
//! are plain functions at the top and are unit tested; the controller below applies them to the
//! active grid (the Content tab's, or the Query buffer's where a thing makes sense there).
//!
//! The pane shows the stored value, not the grid's rendering: no 500-character cut, line
//! breaks kept, binary as bytes. NULL is NULL, never the word.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use arrow::datatypes::DataType;
use dbconn::{SHAPE_JSON, VALUE_SHAPE};
use dbsql::Dialect;
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::app::{AppWindow, ContentState, RecordRow, Shell, ViewUi};
use crate::grid::format::{self, Stored};
use crate::grid::model::GridModel;
use crate::state::clipboard_fmt::{self, InsertCell};
use crate::state::find::{self, CellSource, Direction, Scope};
use crate::state::{TabId, ViewTab};

/// Bytes of a binary value the pane draws.
pub const HEX_CAP: usize = 64 * 1024;
/// Characters of a text value the pane draws. A text control holding a whole megabyte-sized
/// document re-lays itself out on every selection change; the clipboard still gets all of it.
pub const TEXT_CAP: usize = 1 << 20;

/// `ViewUi.pane-mode`.
pub const MODE_TEXT: i32 = 0;
pub const MODE_JSON: i32 = 1;
pub const MODE_BINARY: i32 = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pane {
    pub mode: i32,
    pub text: String,
    pub note: String,
}

/// `00000000  48 65 6c 6c 6f …  |Hello…|`, 16 bytes a line, at most `cap` bytes.
pub fn hex_dump(bytes: &[u8], cap: usize) -> String {
    use std::fmt::Write;
    let shown = &bytes[..bytes.len().min(cap)];
    let mut out = String::with_capacity(shown.len() * 4 + 64);
    for (i, line) in shown.chunks(16).enumerate() {
        if i > 0 {
            out.push('\n');
        }
        let _ = write!(out, "{:08x} ", i * 16);
        for j in 0..16 {
            match line.get(j) {
                Some(b) => {
                    let _ = write!(out, " {b:02x}");
                }
                None => out.push_str("   "),
            }
            if j == 7 {
                out.push(' ');
            }
        }
        out.push_str("  |");
        out.extend(line.iter().map(|b| {
            if (0x20..0x7f).contains(b) {
                *b as char
            } else {
                '.'
            }
        }));
        out.push('|');
    }
    out
}

fn size_label(n: usize) -> String {
    if n >= 1 << 20 {
        format!("{:.1} MiB", n as f64 / (1 << 20) as f64)
    } else if n >= 1 << 10 {
        format!("{:.1} KiB", n as f64 / 1024.0)
    } else {
        format!("{n} bytes")
    }
}

/// Pretty-printed JSON when `text` is one: an object or array always, any JSON value when the
/// field says its values are JSON documents. A bare `42` or `true` in a text column is text.
pub fn pretty_json(text: &str, declared: bool) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    if !declared
        && !matches!(
            value,
            serde_json::Value::Object(_) | serde_json::Value::Array(_)
        )
    {
        return None;
    }
    serde_json::to_string_pretty(&value).ok()
}

/// What the pane shows for a stored value. `None` is no value to show (NULL).
pub fn pane_for(stored: &Stored, declared_json: bool) -> Option<Pane> {
    match stored {
        Stored::Null => None,
        Stored::Bytes(b) => Some(Pane {
            mode: MODE_BINARY,
            text: hex_dump(b, HEX_CAP),
            note: if b.len() > HEX_CAP {
                format!("{} of {} shown", size_label(HEX_CAP), size_label(b.len()))
            } else {
                size_label(b.len())
            },
        }),
        Stored::Text(t) => {
            if let Some(pretty) = pretty_json(t, declared_json) {
                return Some(clip_text(pretty, MODE_JSON));
            }
            Some(clip_text(t.clone(), MODE_TEXT))
        }
    }
}

fn clip_text(text: String, mode: i32) -> Pane {
    let chars = text.chars().count();
    if chars <= TEXT_CAP {
        return Pane {
            mode,
            note: format!("{chars} characters"),
            text,
        };
    }
    Pane {
        mode,
        note: format!("first {TEXT_CAP} of {chars} characters"),
        text: text.chars().take(TEXT_CAP).collect(),
    }
}

/// Whether a field's metadata says its values are JSON documents (`dbconn::VALUE_SHAPE`).
pub fn declared_json(field: &arrow::datatypes::Field) -> bool {
    field.metadata().get(VALUE_SHAPE).map(String::as_str) == Some(SHAPE_JSON)
}

/// The grid's fetched rows as something [`find`] can search. Strings are the stored values (not
/// cut), so a match past the 500th character is found; binary is searched as its `0x…` text.
pub struct ModelSource<'a>(pub &'a GridModel);

impl CellSource for ModelSource<'_> {
    fn rows(&self) -> usize {
        self.0.rows()
    }
    fn cols(&self) -> usize {
        self.0.schema().fields().len()
    }
    fn text(&self, r: usize, c: usize) -> Option<String> {
        match self.0.stored_cell(r, c)? {
            Stored::Null => None,
            other => other.text(),
        }
    }
}

fn bare_type(t: &DataType) -> bool {
    matches!(
        t,
        DataType::Boolean
            | DataType::Int8
            | DataType::Int16
            | DataType::Int32
            | DataType::Int64
            | DataType::UInt8
            | DataType::UInt16
            | DataType::UInt32
            | DataType::UInt64
            | DataType::Float16
            | DataType::Float32
            | DataType::Float64
            | DataType::Decimal128(..)
            | DataType::Decimal256(..)
    )
}

// ---- controller -------------------------------------------------------------------------------

/// What the window's view state remembers between pushes.
#[derive(Default)]
pub struct Viewing {
    pane_open: Cell<bool>,
    record_open: Cell<bool>,
    find_open: Cell<bool>,
    find_serial: Cell<i32>,
    reveal_serial: Cell<i32>,
    /// Which tab and view the find bar and record view were opened for.
    scene: Cell<Option<(TabId, ViewTab)>>,
    find_names: RefCell<Vec<String>>,
    /// The last selection drawn in the record view, so the rows are rebuilt only when it moves.
    pub(crate) fk_shown: Cell<Option<(TabId, Option<u64>)>>,
}

/// The grid the keys and menus act on.
struct Grid {
    model: Rc<GridModel>,
    /// `Some` for a relation's own rows on a connection with a dialect.
    relation: Option<(String, String, &'static Dialect)>,
}

fn active_grid(shell: &Rc<Shell>) -> Option<Grid> {
    if let Some(model) = crate::query::grid_model(shell) {
        return Some(Grid {
            model,
            relation: None,
        });
    }
    let tab = {
        let state = shell.state.borrow();
        let t = state.tabs.active();
        if t.view != ViewTab::Content {
            return None;
        }
        t.id
    };
    let tc = shell.content.get(tab)?;
    let relation = tc
        .target()
        .zip(tc.dialect())
        .map(|((schema, table), dialect)| (schema, table, dialect));
    Some(Grid {
        model: tc.model().clone(),
        relation,
    })
}

fn selection(ui: &AppWindow) -> Option<(usize, usize)> {
    let g = ui.global::<ContentState>();
    Some((
        usize::try_from(g.get_sel_row()).ok()?,
        usize::try_from(g.get_sel_col()).ok()?,
    ))
}

fn tell(shell: &Rc<Shell>, message: impl Into<String>, error: bool) {
    crate::editing::say(shell, message, error);
}

fn clipboard(shell: &Rc<Shell>, text: String, what: &str) {
    match arboard::Clipboard::new().and_then(|mut c| c.set_text(text)) {
        Ok(()) => tell(shell, format!("Copied {what}"), false),
        Err(e) => tell(shell, format!("Could not copy: {e}"), true),
    }
}

/// Refreshes everything this phase draws from the active tab. Cheap: called after any change.
pub(crate) fn push(shell: &Rc<Shell>) {
    let Some(ui) = shell.ui.upgrade() else { return };
    let v = ui.global::<ViewUi>();
    let v_state = &shell.viewing;
    let (tab, view) = {
        let state = shell.state.borrow();
        let t = state.tabs.active();
        (t.id, t.view)
    };
    // The find bar and the record view belong to the grid they were opened on.
    if v_state.scene.get() != Some((tab, view)) {
        v_state.scene.set(Some((tab, view)));
        v_state.find_open.set(false);
        v_state.record_open.set(false);
    }
    let grid = active_grid(shell);
    let (can_back, can_forward) = crate::content::history_flags(shell, tab);
    v.set_can_back(can_back && view != ViewTab::Query);
    v.set_can_forward(can_forward && view != ViewTab::Query);
    v.set_relation_mode(grid.as_ref().is_some_and(|g| g.relation.is_some()));
    v.set_pane_open(v_state.pane_open.get() && grid.is_some());
    v.set_record_open(v_state.record_open.get() && grid.is_some());
    v.set_find_open(v_state.find_open.get() && grid.is_some());
    crate::fknav::push(shell, &ui);

    let Some(grid) = grid else {
        v.set_insp_visible(false);
        return;
    };

    // Find's column scope: "All" and each column.
    let names: Vec<String> = grid
        .model
        .schema()
        .fields()
        .iter()
        .map(|f| f.name().clone())
        .collect();
    if *v_state.find_names.borrow() != names {
        let mut with_all = vec![SharedString::from("All columns")];
        with_all.extend(names.iter().map(|n| SharedString::from(n.as_str())));
        v.set_find_columns(ModelRc::from(Rc::new(VecModel::from(with_all))));
        *v_state.find_names.borrow_mut() = names;
    }

    let schema = grid.model.schema();
    let cell = selection(&ui).and_then(|(r, c)| {
        let field = schema.fields().get(c)?;
        Some((r, c, field.clone(), grid.model.stored_cell(r, c)?))
    });
    match &cell {
        Some((_, _, field, stored)) => {
            v.set_insp_visible(true);
            v.set_insp_column(field.name().as_str().into());
            v.set_insp_type(format::column_type_label(field).into());
            v.set_insp_null(*stored == Stored::Null);
            v.set_insp_value(
                match stored {
                    Stored::Null => String::new(),
                    Stored::Text(t) => format::display_text(t),
                    Stored::Bytes(_) => stored
                        .text()
                        .map(|t| format::display_text(&t))
                        .unwrap_or_default(),
                }
                .into(),
            );
        }
        None => v.set_insp_visible(false),
    }
    if v_state.pane_open.get() {
        let pane = cell
            .as_ref()
            .and_then(|(_, _, field, stored)| pane_for(stored, declared_json(field)));
        match pane {
            Some(p) => {
                v.set_pane_mode(p.mode);
                v.set_pane_text(p.text.into());
                v.set_pane_note(p.note.into());
            }
            None => {
                v.set_pane_mode(MODE_TEXT);
                v.set_pane_text(if cell.is_some() { "NULL" } else { "" }.into());
                v.set_pane_note(String::new().into());
            }
        }
    }
    if v_state.record_open.get() {
        let rows = match &cell {
            Some((r, _, _, _)) => schema
                .fields()
                .iter()
                .enumerate()
                .map(|(c, f)| {
                    let stored = grid.model.stored_cell(*r, c);
                    RecordRow {
                        name: f.name().as_str().into(),
                        is_null: stored == Some(Stored::Null),
                        value: match stored {
                            Some(Stored::Text(t)) => format::display_text(&t),
                            Some(b @ Stored::Bytes(_)) => b
                                .text()
                                .map(|t| format::display_text(&t))
                                .unwrap_or_default(),
                            _ => String::new(),
                        }
                        .into(),
                    }
                })
                .collect::<Vec<_>>(),
            None => Vec::new(),
        };
        v.set_record_rows(ModelRc::from(Rc::new(VecModel::from(rows))));
    }
}

// ---- actions ----------------------------------------------------------------------------------

fn copy_value(shell: &Rc<Shell>, row: usize, col: usize) {
    let Some(grid) = active_grid(shell) else {
        return;
    };
    match grid.model.stored_cell(row, col) {
        // NULL is empty on the clipboard: the word would paste as four characters.
        Some(stored) => clipboard(shell, stored.text().unwrap_or_default(), "value"),
        None => tell(shell, "That cell is no longer loaded", true),
    }
}

/// `format`: 0 CSV, 1 TSV, 2 INSERT.
fn copy_row(shell: &Rc<Shell>, format: i32, row: usize) {
    let Some(grid) = active_grid(shell) else {
        return;
    };
    let schema = grid.model.schema();
    let names: Vec<String> = schema.fields().iter().map(|f| f.name().clone()).collect();
    let stored: Option<Vec<Stored>> = (0..names.len())
        .map(|c| grid.model.stored_cell(row, c))
        .collect();
    let Some(stored) = stored else {
        tell(shell, "That row is no longer loaded", true);
        return;
    };
    let (text, what) = match format {
        0 | 1 => {
            let values = vec![stored.iter().map(Stored::text).collect::<Vec<_>>()];
            if format == 0 {
                (clipboard_fmt::csv(&names, &values), "row as CSV")
            } else {
                (clipboard_fmt::tsv(&names, &values), "row as TSV")
            }
        }
        _ => {
            let Some((schema_name, table, dialect)) = &grid.relation else {
                tell(shell, "INSERT needs a table on a SQL connection", true);
                return;
            };
            if stored.iter().any(|s| matches!(s, Stored::Bytes(_))) {
                tell(
                    shell,
                    "A row with binary values cannot be written as an INSERT",
                    true,
                );
                return;
            }
            let cells: Vec<InsertCell> = stored
                .iter()
                .zip(schema.fields().iter())
                .map(|(s, f)| InsertCell {
                    value: s.text(),
                    bare: bare_type(f.data_type()),
                })
                .collect();
            (
                clipboard_fmt::insert(dialect, schema_name, table, &names, &cells),
                "row as INSERT",
            )
        }
    };
    clipboard(shell, text, what);
}

fn run_find(shell: &Rc<Shell>, text: &str, scope_index: i32, backward: bool) {
    let (Some(ui), Some(grid)) = (shell.ui.upgrade(), active_grid(shell)) else {
        return;
    };
    let v = ui.global::<ViewUi>();
    if text.is_empty() {
        v.set_find_result(String::new().into());
        v.set_find_failed(false);
        return;
    }
    let scope = Scope::from_index(scope_index);
    let hit = find::find(
        &ModelSource(&grid.model),
        text,
        scope,
        selection(&ui),
        if backward {
            Direction::Backward
        } else {
            Direction::Forward
        },
    );
    match hit {
        Some(h) => {
            let schema = grid.model.schema();
            let column = schema
                .fields()
                .get(h.col)
                .map(|f| f.name().clone())
                .unwrap_or_default();
            let g = ui.global::<ContentState>();
            g.set_sel_row(h.row as i32);
            g.set_sel_col(h.col as i32);
            reveal_row(shell, h.row);
            let before = usize::try_from(g.get_row_base()).unwrap_or(0);
            v.set_find_result(find::result_text(h, before, &column).into());
            v.set_find_failed(false);
        }
        None => {
            v.set_find_result(find::NOT_FOUND.into());
            v.set_find_failed(true);
        }
    }
    push(shell);
}

/// Brings a row of the grid into view: a find hit, the first row of a page that has just arrived.
pub(crate) fn reveal_row(shell: &Rc<Shell>, row: usize) {
    let Some(ui) = shell.ui.upgrade() else { return };
    // The grid acts on a change of the serial, so that asking for the same row twice works.
    let serial = shell.viewing.reveal_serial.get() + 1;
    shell.viewing.reveal_serial.set(serial);
    let v = ui.global::<ViewUi>();
    v.set_reveal_row(row as i32);
    v.set_reveal_serial(serial);
}

pub fn wire(ui: &AppWindow, shell: &Rc<Shell>) {
    let v = ui.global::<ViewUi>();
    v.on_selection_changed({
        let shell = shell.clone();
        move || push(&shell)
    });
    v.on_copy_selected({
        let shell = shell.clone();
        move || {
            let sel = shell.ui.upgrade().and_then(|ui| selection(&ui));
            if let Some((r, c)) = sel {
                copy_value(&shell, r, c);
            }
        }
    });
    v.on_copy_value({
        let shell = shell.clone();
        move |r, c| {
            if let (Ok(r), Ok(c)) = (usize::try_from(r), usize::try_from(c)) {
                copy_value(&shell, r, c)
            }
        }
    });
    v.on_copy_row({
        let shell = shell.clone();
        move |format, r| {
            if let Ok(r) = usize::try_from(r) {
                copy_row(&shell, format, r)
            }
        }
    });
    v.on_filter_by_value({
        let shell = shell.clone();
        move |r, c| {
            if let (Ok(r), Ok(c)) = (usize::try_from(r), usize::try_from(c)) {
                crate::content::filter_by_value(&shell, r, c)
            }
        }
    });
    v.on_fk_go({
        let shell = shell.clone();
        move |outbound, id, row| {
            if let (Ok(id), Ok(row)) = (usize::try_from(id), usize::try_from(row)) {
                crate::content::follow_key(&shell, outbound, id, row)
            }
        }
    });
    v.on_toggle_pane({
        let shell = shell.clone();
        move || {
            let open = &shell.viewing.pane_open;
            open.set(!open.get());
            push(&shell);
        }
    });
    v.on_toggle_record({
        let shell = shell.clone();
        move || {
            let open = &shell.viewing.record_open;
            open.set(!open.get());
            push(&shell);
        }
    });
    v.on_open_find({
        let shell = shell.clone();
        move || {
            if active_grid(&shell).is_none() {
                return;
            }
            shell.viewing.find_open.set(true);
            let serial = shell.viewing.find_serial.get() + 1;
            shell.viewing.find_serial.set(serial);
            if let Some(ui) = shell.ui.upgrade() {
                ui.global::<ViewUi>().set_find_focus_serial(serial);
            }
            push(&shell);
        }
    });
    v.on_find_run({
        let shell = shell.clone();
        move |text, scope, backward| run_find(&shell, text.as_str(), scope, backward)
    });
    v.on_close_find({
        let shell = shell.clone();
        move || {
            shell.viewing.find_open.set(false);
            push(&shell);
        }
    });
    v.on_back({
        let shell = shell.clone();
        move || crate::content::go_history(&shell, true)
    });
    v.on_forward({
        let shell = shell.clone();
        move || crate::content::go_history(&shell, false)
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use arrow::array::{ArrayRef, BinaryArray, RecordBatch, StringArray};
    use arrow::datatypes::{Field, Schema};
    use std::sync::Arc;

    #[test]
    fn a_hex_dump_is_sixteen_bytes_a_line_with_an_ascii_gutter() {
        let bytes: Vec<u8> = (0x41..0x41 + 20).collect();
        let dump = hex_dump(&bytes, HEX_CAP);
        let lines: Vec<&str> = dump.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(
            lines[0].starts_with("00000000  41 42 43 44 45 46 47 48  49"),
            "{}",
            lines[0]
        );
        assert!(lines[0].ends_with("|ABCDEFGHIJKLMNOP|"), "{}", lines[0]);
        assert!(
            lines[1].starts_with("00000010  51 52 53 54"),
            "{}",
            lines[1]
        );
        assert!(lines[1].ends_with("|QRST|"), "{}", lines[1]);
        // A short line is padded so the gutters line up.
        assert_eq!(lines[0].find('|'), lines[1].find('|'));
        assert_eq!(
            hex_dump(&[0, 0x7f, 0x20], HEX_CAP)
                .lines()
                .next()
                .unwrap()
                .rsplit('|')
                .nth(1),
            Some(".. ")
        );
    }

    #[test]
    fn a_dump_stops_at_the_cap_and_says_so() {
        let big = vec![7u8; HEX_CAP + 100];
        let pane = pane_for(&Stored::Bytes(big), false).unwrap();
        assert_eq!(pane.mode, MODE_BINARY);
        assert_eq!(pane.text.lines().count(), HEX_CAP / 16);
        assert_eq!(pane.note, "64.0 KiB of 64.1 KiB shown");
        let small = pane_for(&Stored::Bytes(vec![1, 2, 3]), false).unwrap();
        assert_eq!(small.note, "3 bytes");
    }

    #[test]
    fn json_is_pretty_printed_when_it_parses_as_a_document_or_is_declared() {
        let p = pane_for(&Stored::Text(r#"{"a":[1,2],"b":null}"#.into()), false).unwrap();
        assert_eq!(p.mode, MODE_JSON);
        assert!(p.text.contains("\n  \"a\": [\n    1,"), "{}", p.text);
        // A number in a text column is text; the same value in a JSON column is JSON.
        assert_eq!(
            pane_for(&Stored::Text("42".into()), false).unwrap().mode,
            MODE_TEXT
        );
        assert_eq!(
            pane_for(&Stored::Text("42".into()), true).unwrap().mode,
            MODE_JSON
        );
        // Declared JSON that does not parse is shown as it is.
        let bad = pane_for(&Stored::Text("{oops".into()), true).unwrap();
        assert_eq!((bad.mode, bad.text.as_str()), (MODE_TEXT, "{oops"));
        assert!(pane_for(&Stored::Null, true).is_none());
    }

    #[test]
    fn text_keeps_its_line_breaks_and_is_cut_only_far_past_the_cell_limit() {
        let p = pane_for(&Stored::Text("a\nb".into()), false).unwrap();
        assert_eq!((p.mode, p.text.as_str()), (MODE_TEXT, "a\nb"));
        let long = "x".repeat(format::MAX_CELL_CHARS * 3);
        assert_eq!(
            pane_for(&Stored::Text(long.clone()), false).unwrap().text,
            long
        );
        let huge = "y".repeat(TEXT_CAP + 5);
        let cut = pane_for(&Stored::Text(huge), false).unwrap();
        assert_eq!(cut.text.chars().count(), TEXT_CAP);
        assert!(cut.note.starts_with("first "), "{}", cut.note);
    }

    #[test]
    fn the_field_metadata_decides_declared_json() {
        let plain = Field::new("a", DataType::Utf8, true);
        assert!(!declared_json(&plain));
        let json = plain.with_metadata(
            [(VALUE_SHAPE.to_string(), SHAPE_JSON.to_string())]
                .into_iter()
                .collect(),
        );
        assert!(declared_json(&json));
    }

    #[test]
    fn find_reads_the_stored_value_and_never_matches_null() {
        let long = format!("{}needle", "x".repeat(format::MAX_CELL_CHARS + 10));
        let schema = Arc::new(Schema::new(vec![
            Field::new("t", DataType::Utf8, true),
            Field::new("b", DataType::Binary, true),
        ]));
        let t: ArrayRef = Arc::new(StringArray::from(vec![Some(long.as_str()), None]));
        let b: ArrayRef = Arc::new(BinaryArray::from(vec![None, Some(&[0xde, 0xad][..])]));
        let model = GridModel::new();
        model.reset(schema.clone());
        model.append(RecordBatch::try_new(schema, vec![t, b]).unwrap());
        let src = ModelSource(&model);
        let hit = |needle: &str| find::find(&src, needle, Scope::All, None, Direction::Forward);
        // Past the cell's 500-character cut, so only the stored value has it.
        assert_eq!(hit("NEEDLE").map(|h| (h.row, h.col)), Some((0, 0)));
        assert_eq!(hit("dead").map(|h| (h.row, h.col)), Some((1, 1)));
        assert_eq!(hit("null"), None);
    }
}
