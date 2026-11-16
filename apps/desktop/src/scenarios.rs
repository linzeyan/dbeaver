//! `--screenshot-scenario <name>`: puts the real window into a named state, against a SQLite file
//! made here, so that `--screenshot` can show the app with data in it.
//!
//! The state is reached the way a user reaches it: through the callbacks the window's controls
//! call (`invoke_*` on the Slint globals), not by writing into the model. Async work (a connect, a
//! page of rows) is waited for by draining the headless event queue (`screenshot::pump`).

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use slint::{ComponentHandle, Model};
use uuid::Uuid;

use crate::app::{AppWindow, ContentState, EditUi, NavState, QueryUi, Started, ViewUi};
use crate::store::connections::{self, SavedConnection};
use crate::store::secrets::Vault;

/// Every scenario, in the order `make desktop-shots` renders them.
pub const NAMES: &[&str] = &[
    "empty-state",
    "connections",
    "navigator-grid",
    "two-connections",
    "filter",
    "edits",
    "save-preview",
    "query",
    "query-picker",
    "query-error",
    "plan",
    "structure",
    "value-pane",
    "history",
    "history-object",
    "settings-general",
    "settings-connections",
    "settings-grid",
    "settings-editor",
    "settings-sidebar",
    "settings-mcp",
    "about",
];

/// An in-memory credential store: a screenshot must never touch the Keychain.
#[derive(Default)]
pub struct MemVault(RefCell<HashMap<String, String>>);

impl Vault for MemVault {
    fn password(&self, id: &Uuid) -> Option<String> {
        self.0.borrow().get(&id.to_string()).cloned()
    }
    fn set_password(&self, id: &Uuid, secret: &str) -> Result<(), String> {
        self.0
            .borrow_mut()
            .insert(id.to_string(), secret.to_owned());
        Ok(())
    }
    fn ssh_secret(&self, id: &Uuid) -> Option<String> {
        self.0.borrow().get(&format!("{id}/ssh")).cloned()
    }
    fn set_ssh_secret(&self, id: &Uuid, secret: &str) -> Result<(), String> {
        self.0
            .borrow_mut()
            .insert(format!("{id}/ssh"), secret.to_owned());
        Ok(())
    }
    fn forget(&self, id: &Uuid) {
        self.0.borrow_mut().remove(&id.to_string());
    }
}

/// What a scenario run needs on disk, made before the window starts.
pub struct Prepared {
    pub dir: PathBuf,
    /// The saved SQLite connection the data scenarios open.
    pub id: Uuid,
}

/// Points `XDG_CONFIG_HOME` at a fresh directory, so the run reads and writes nothing of the
/// user's, then writes the SQLite fixture and the saved-connections file there. Called before the
/// first thing that reads a path.
pub fn prepare() -> Result<Prepared, Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("dbclient-shots-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("config"))?;
    // SAFETY: nothing has started a thread yet (the tokio runtime is built on first use, later).
    unsafe {
        std::env::set_var("XDG_CONFIG_HOME", dir.join("config"));
    }
    let db = dir.join("shots.db");
    make_fixture(&db)?;
    let main = sqlite_conn("Shop (SQLite)", "demo", &db.to_string_lossy());
    let id = main.id;
    let archive_db = dir.join("archive.db");
    make_archive(&archive_db)?;
    let archive = sqlite_conn("Archive (SQLite)", "demo", &archive_db.to_string_lossy());
    let file = connections::ConnectionFile {
        connections: vec![
            server_conn(
                "Analytics",
                "work/postgres",
                "postgres",
                "5432",
                "analytics",
                "report",
            ),
            server_conn("Staging", "work", "mysql", "3306", "staging", "app"),
            main,
            archive,
        ],
        ..Default::default()
    };
    connections::save(&dir.join("config"), &file)?;
    Ok(Prepared { dir, id })
}

pub fn cleanup(dir: &Path) {
    let _ = std::fs::remove_dir_all(dir);
}

/// The saved SQLite connection the data scenarios open.
const SHOP: &str = "Shop (SQLite)";
const ARCHIVE: &str = "Archive (SQLite)";

const CITIES: [&str; 8] = [
    "Berlin", "Lisbon", "Osaka", "Toronto", "Nairobi", "Oslo", "Lima", "Hanoi",
];
const TIERS: [&str; 3] = ["free", "pro", "team"];
const FIRST: [&str; 10] = [
    "Ada", "Brook", "Chen", "Dara", "Emil", "Farah", "Gus", "Hana", "Ivo", "June",
];
const LAST: [&str; 10] = [
    "Alder", "Bishop", "Castro", "Dube", "Ek", "Fischer", "Gray", "Haas", "Ito", "Jansen",
];

/// The database every scenario opens. `customers` has 200 rows, `orders` 60 (foreign key to
/// customers), `products` 12, `docs` holds JSON text.
fn make_fixture(path: &Path) -> Result<(), rusqlite::Error> {
    let c = rusqlite::Connection::open(path)?;
    c.execute_batch(
        "CREATE TABLE customers(
             id INTEGER PRIMARY KEY, name TEXT NOT NULL, email TEXT, city TEXT, tier TEXT, balance REAL);
         CREATE INDEX customers_city ON customers(city);
         CREATE TABLE orders(
             id INTEGER PRIMARY KEY, customer_id INTEGER NOT NULL REFERENCES customers(id),
             total REAL, status TEXT);
         CREATE UNIQUE INDEX orders_ref ON orders(customer_id, id);
         CREATE TABLE products(id INTEGER PRIMARY KEY, name TEXT, qty INTEGER);
         CREATE TABLE docs(id INTEGER PRIMARY KEY, title TEXT, payload TEXT);
         CREATE VIEW big_orders AS SELECT * FROM orders WHERE total > 100;",
    )?;
    let tx = c.unchecked_transaction()?;
    for i in 0..200usize {
        let name = format!("{} {}", FIRST[i % 10], LAST[(i / 10) % 10]);
        let email = format!(
            "{}.{}{}@example.com",
            FIRST[i % 10].to_lowercase(),
            LAST[(i / 10) % 10].to_lowercase(),
            i
        );
        tx.execute(
            "INSERT INTO customers VALUES (?1,?2,?3,?4,?5,?6)",
            rusqlite::params![
                i as i64 + 1,
                name,
                email,
                CITIES[(i * 3) % 8],
                TIERS[(i * 7) % 3],
                ((i * 37) % 1000) as f64 / 4.0
            ],
        )?;
    }
    for i in 0..60usize {
        tx.execute(
            "INSERT INTO orders VALUES (?1,?2,?3,?4)",
            rusqlite::params![
                i as i64 + 1,
                (i * 11) as i64 % 200 + 1,
                ((i * 53) % 400) as f64 + 9.5,
                ["paid", "shipped", "refunded", "open"][i % 4]
            ],
        )?;
    }
    for (i, (n, q)) in [
        ("Anvil", 14),
        ("Bellows", 3),
        ("Chisel", 40),
        ("Drill", 8),
        ("Easel", 0),
        ("File", 120),
        ("Gauge", 17),
        ("Hammer", 22),
        ("Ink", 64),
        ("Jig", 5),
        ("Kiln", 1),
        ("Lathe", 2),
    ]
    .iter()
    .enumerate()
    {
        tx.execute(
            "INSERT INTO products VALUES (?1,?2,?3)",
            rusqlite::params![i as i64 + 1, n, q],
        )?;
    }
    tx.execute(
        "INSERT INTO docs VALUES (1, 'order 17', ?1)",
        [r#"{"order":{"id":17,"lines":[{"sku":"A-1","qty":2},{"sku":"B-9","qty":1}],"ship":{"city":"東京","express":true}},"note":null}"#],
    )?;
    tx.execute("INSERT INTO docs VALUES (2, 'empty', '{}')", [])?;
    tx.commit()
}

/// A second, small database, so the sidebar can show two connections open at once.
fn make_archive(path: &Path) -> Result<(), rusqlite::Error> {
    rusqlite::Connection::open(path)?.execute_batch(
        "CREATE TABLE invoices(id INTEGER PRIMARY KEY, customer TEXT, total REAL);
         INSERT INTO invoices VALUES (1, 'Ada Alder', 120.5), (2, 'Brook Bishop', 80);
         CREATE TABLE audit_log(id INTEGER PRIMARY KEY, at TEXT, what TEXT);",
    )
}

/// Waits (draining the headless queue) until `cond` holds, or fails after 30 s.
fn wait(what: &str, mut cond: impl FnMut() -> bool) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        crate::screenshot::pump();
        if cond() {
            return Ok(());
        }
        if Instant::now() > deadline {
            return Err(format!("timed out waiting for {what}"));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Lets queued follow-ups run for a moment.
fn settle() {
    for _ in 0..8 {
        crate::screenshot::pump();
        std::thread::sleep(Duration::from_millis(8));
    }
}

fn sqlite_conn(name: &str, folder: &str, path: &str) -> SavedConnection {
    SavedConnection {
        name: name.into(),
        folder: folder.into(),
        scheme: "sqlite".into(),
        path: path.into(),
        ..SavedConnection::default()
    }
}

fn server_conn(
    name: &str,
    folder: &str,
    scheme: &str,
    port: &str,
    db: &str,
    user: &str,
) -> SavedConnection {
    SavedConnection {
        name: name.into(),
        folder: folder.into(),
        scheme: scheme.into(),
        host: "127.0.0.1".into(),
        port: port.into(),
        database: db.into(),
        user: user.into(),
        ..SavedConnection::default()
    }
}

/// The index of the first navigator row labelled `label`.
fn nav_row(ui: &AppWindow, label: &str) -> Option<usize> {
    let rows = ui.global::<NavState>().get_rows();
    (0..rows.row_count()).find(|&i| rows.row_data(i).is_some_and(|r| r.label == label))
}

/// Like `nav_row`, but only below row `after`.
fn nav_row_after(ui: &AppWindow, after: usize, label: &str) -> Option<usize> {
    let rows = ui.global::<NavState>().get_rows();
    (after + 1..rows.row_count()).find(|&i| rows.row_data(i).is_some_and(|r| r.label == label))
}

fn rows_loaded(ui: &AppWindow, n: usize) -> bool {
    let c = ui.global::<ContentState>();
    !c.get_busy() && !c.get_veil() && c.get_rows().row_count() == n
}

fn column_index(ui: &AppWindow, name: &str) -> Result<i32, String> {
    let cols = ui.global::<ContentState>().get_columns();
    (0..cols.row_count())
        .find(|&i| cols.row_data(i).is_some_and(|c| c.name == name))
        .map(|i| i as i32)
        .ok_or_else(|| format!("no column {name}"))
}

/// The index of the connection row titled `title`.
fn conn_row(ui: &AppWindow, title: &str) -> Option<usize> {
    let rows = ui.global::<NavState>().get_rows();
    (0..rows.row_count()).find(|&i| {
        rows.row_data(i)
            .is_some_and(|r| r.kind == 21 && r.label == title)
    })
}

/// Expands the saved connection `title` (which connects it) and waits for its tree.
fn open_connection(ui: &AppWindow, title: &str, expect: &str) -> Result<(), String> {
    let row = conn_row(ui, title).ok_or_else(|| format!("no connection row {title:?}"))?;
    ui.global::<NavState>()
        .invoke_row_double_clicked(row as i32);
    wait(&format!("{title}'s tree to list {expect}"), || {
        nav_row(ui, expect).is_some()
    })
}

/// Connects the saved SQLite connection and opens `table` in `view` (0 Structure, 1 Content, 2 Query).
fn open_table(started: &Started, _id: Uuid, table: &str, view: i32) -> Result<(), String> {
    let ui = &started.ui;
    open_connection(ui, SHOP, "main")?;
    let nav = ui.global::<NavState>();
    if nav_row(ui, table).is_none() {
        nav.invoke_row_toggled(nav_row(ui, "main").unwrap() as i32);
    }
    wait("the table in the navigator", || {
        nav_row(ui, table).is_some()
    })?;
    nav.invoke_row_clicked(nav_row(ui, table).unwrap() as i32);
    settle();
    ui.invoke_select_view(view);
    settle();
    Ok(())
}

fn run_query(ui: &AppWindow, sql: &str, script: bool) {
    let q = ui.global::<QueryUi>();
    q.set_editor_text(sql.into());
    q.invoke_text_edited(sql.into());
    settle();
    if script {
        ui.invoke_run_script();
    } else {
        ui.invoke_run_query();
    }
}

/// Stages the edits the `edits` and `save-preview` scenarios show on `products`.
fn stage_edits(ui: &AppWindow) -> Result<(), String> {
    let e = ui.global::<EditUi>();
    let name = column_index(ui, "name")?;
    let qty = column_index(ui, "qty")?;
    e.invoke_begin_edit(1, name);
    settle();
    e.invoke_commit_edit("Bellows (rev. 2)".into());
    settle();
    e.invoke_begin_edit(1, qty);
    settle();
    e.invoke_commit_edit("30".into());
    settle();
    e.invoke_add_row();
    settle();
    let new_row = ui.global::<ContentState>().get_rows().row_count() as i32 - 1;
    for (col, text) in [
        (column_index(ui, "id")?, "13"),
        (name, "Mallet"),
        (qty, "9"),
    ] {
        e.invoke_begin_edit(new_row, col);
        settle();
        e.invoke_commit_edit(text.into());
        settle();
    }
    e.invoke_delete_row(4);
    settle();
    wait("the staged edits to be counted", || {
        e.get_summary().contains("1 deleted") && e.get_summary().contains("1 new")
    })
}

/// Runs a few statements so the history panel has entries (two succeed, one fails).
fn fill_history(ui: &AppWindow) -> Result<(), String> {
    let q = ui.global::<QueryUi>();
    for sql in [
        "SELECT city, count(*) AS n FROM customers GROUP BY city ORDER BY n DESC",
        "SELECT * FROM orders WHERE status = 'refunded'",
    ] {
        run_query(ui, sql, false);
        wait("a statement to finish", || {
            q.get_has_result() && !q.get_running()
        })?;
    }
    run_query(ui, "SELECT * FROM no_such_table", false);
    wait("the failing statement to finish", || {
        !q.get_running() && q.get_footer_is_error()
    })
}

pub fn drive(started: &Started, name: &str, prep: &Prepared, dark: bool) -> Result<(), String> {
    let ui = &started.ui;
    let id = prep.id;
    match name {
        // Nothing open: the empty state, with the saved connections listed.
        "empty-state" => settle(),
        // A saved connection's form beside the sidebar's folders.
        "connections" => {
            let row = conn_row(ui, SHOP).ok_or("no Shop row")?;
            ui.global::<NavState>()
                .invoke_conn_action(row as i32, "edit".into());
            settle();
        }
        // Two connections open at once, each with its own tree, and a table of the second one.
        "two-connections" => {
            open_table(started, id, "customers", 1)?;
            wait("200 rows", || rows_loaded(ui, 200))?;
            // Both trees hold a `main`; the archive's is the one below its own connection row.
            let row = conn_row(ui, ARCHIVE).ok_or("no Archive row")?;
            let nav = ui.global::<NavState>();
            nav.invoke_row_double_clicked(row as i32);
            wait("the archive's main", || {
                nav_row_after(ui, row, "main").is_some()
            })?;
            nav.invoke_row_toggled(nav_row_after(ui, row, "main").unwrap() as i32);
            wait("the archive's tables", || {
                nav_row_after(ui, row, "invoices").is_some()
            })?;
            nav.invoke_row_clicked(nav_row_after(ui, row, "invoices").unwrap() as i32);
            settle();
            wait("the archive's rows", || rows_loaded(ui, 2))?;
        }
        "navigator-grid" => {
            open_table(started, id, "customers", 1)?;
            wait("200 rows", || rows_loaded(ui, 200))?;
            let c = ui.global::<ContentState>();
            c.invoke_sort_clicked(column_index(ui, "city")?);
            wait("the sort to land", || {
                let cols = c.get_columns();
                cols.row_data(column_index(ui, "city").unwrap_or(0) as usize)
                    .is_some_and(|x| x.sort == 1)
                    && rows_loaded(ui, 200)
            })?;
            settle();
            c.set_sel_row(2);
            c.set_sel_col(column_index(ui, "name")?);
            ui.global::<ViewUi>().invoke_selection_changed();
            settle();
        }
        "filter" => {
            open_table(started, id, "customers", 1)?;
            wait("200 rows", || rows_loaded(ui, 200))?;
            let c = ui.global::<ContentState>();
            for (row, col, value) in [(0, "city", "Berlin"), (1, "tier", "pro")] {
                c.invoke_filter_add();
                settle();
                c.invoke_filter_column_changed(row, column_index(ui, col)?);
                settle();
                c.invoke_filter_value_edited(row, value.into());
                settle();
            }
            c.invoke_filter_apply();
            wait("the filtered rows", || {
                let n = c.get_rows().row_count();
                !c.get_busy() && n > 0 && n < 200
            })?;
            settle();
        }
        "edits" | "save-preview" => {
            open_table(started, id, "products", 1)?;
            wait("12 rows", || rows_loaded(ui, 12))?;
            stage_edits(ui)?;
            if name == "save-preview" {
                let e = ui.global::<EditUi>();
                e.invoke_preview();
                wait("the preview", || e.get_preview_open())?;
            }
        }
        "query" => {
            open_table(started, id, "customers", 2)?;
            run_query(
                ui,
                "-- customers by city\nSELECT id, name, city, '你好，世界 — 東京の顧客' AS greeting\nFROM customers\nWHERE city IN ('Berlin', 'Osaka') AND tier = 'pro'\nORDER BY city, id\nLIMIT 50;",
                false,
            );
            let q = ui.global::<QueryUi>();
            wait("the result grid", || q.get_has_result() && !q.get_running())?;
        }
        // The Query toolbar's connection menu open over the editor.
        "query-picker" => {
            open_table(started, id, "customers", 2)?;
            run_query(
                ui,
                "SELECT id, name, city FROM customers WHERE tier = 'pro' ORDER BY city, id LIMIT 50;",
                false,
            );
            let q = ui.global::<QueryUi>();
            wait("the result grid", || q.get_has_result() && !q.get_running())?;
            q.invoke_target_open(1);
            wait("the connection menu", || q.get_target_menu() == 1)?;
        }
        "query-error" => {
            open_table(started, id, "customers", 2)?;
            run_query(
                ui,
                "SELECT count(*) FROM customers;\nSELECT name, citty FROM customers WHERE id = 1;\nSELECT 2;",
                true,
            );
            let q = ui.global::<QueryUi>();
            wait("the script's error", || {
                !q.get_running() && q.get_footer_is_error()
            })?;
        }
        "plan" => {
            open_table(started, id, "customers", 2)?;
            run_query(
                ui,
                "SELECT c.name, o.total FROM customers c JOIN orders o ON o.customer_id = c.id WHERE c.city = 'Berlin' ORDER BY o.total DESC",
                false,
            );
            let q = ui.global::<QueryUi>();
            wait("the statement to finish", || {
                q.get_has_result() && !q.get_running()
            })?;
            ui.invoke_explain_query();
            wait("the plan", || q.get_has_plan() && q.get_showing_plan())?;
        }
        "structure" => {
            open_table(started, id, "orders", 0)?;
            let s = ui.global::<crate::app::StructureState>();
            wait("the structure sections", || {
                s.get_sections().row_count() > 0
            })?;
            settle();
        }
        "value-pane" => {
            open_table(started, id, "docs", 1)?;
            wait("2 rows", || rows_loaded(ui, 2))?;
            let c = ui.global::<ContentState>();
            c.set_sel_row(0);
            c.set_sel_col(column_index(ui, "payload")?);
            let v = ui.global::<ViewUi>();
            v.invoke_selection_changed();
            settle();
            v.invoke_toggle_pane();
            wait("the JSON pane", || {
                v.get_pane_open() && v.get_pane_mode() == 1
            })?;
        }
        "history" => {
            open_table(started, id, "customers", 2)?;
            fill_history(ui)?;
            ui.invoke_toggle_history();
            let q = ui.global::<QueryUi>();
            wait("the history entries", || {
                q.get_history_open() && q.get_hist_rows().row_count() >= 3
            })?;
        }
        // The library is shared by every tab: open here over an Object tab (Content of `orders`).
        "history-object" => {
            open_table(started, id, "customers", 2)?;
            fill_history(ui)?;
            ui.invoke_toggle_history();
            let nav = ui.global::<NavState>();
            nav.invoke_row_clicked(nav_row(ui, "orders").ok_or("no orders row")? as i32);
            wait("the orders rows", || rows_loaded(ui, 60))?;
            let q = ui.global::<QueryUi>();
            wait("the history entries", || {
                q.get_history_open() && q.get_hist_rows().row_count() >= 3
            })?;
        }
        "about" => ui.invoke_show_about(),
        other if other.starts_with("settings-") => {
            let pane = match other {
                "settings-general" => 0,
                "settings-connections" => 1,
                "settings-grid" => 2,
                "settings-editor" => 3,
                "settings-sidebar" => 4,
                "settings-mcp" => 5,
                _ => return Err(format!("unknown pane in {other}")),
            };
            ui.invoke_show_settings();
            settle();
            let window = started.shell.settings_window.borrow();
            let w = window.as_ref().ok_or("the Settings window was not built")?;
            w.set_pane(pane);
            w.global::<crate::app::Theme>()
                .set_appearance(if dark { 2 } else { 1 });
        }
        other => return Err(format!("no such scenario {other:?}")),
    }
    Ok(())
}

/// One line saying what state the window reached, printed next to the PNG's name so a run's log
/// shows (without looking at the image) that the grid has rows, the editor has text, and so on.
pub fn describe(ui: &AppWindow) -> String {
    let c = ui.global::<ContentState>();
    let q = ui.global::<QueryUi>();
    let e = ui.global::<EditUi>();
    let v = ui.global::<ViewUi>();
    let cols: Vec<String> = c.get_columns().iter().map(|x| x.name.to_string()).collect();
    format!(
        "empty={} form={} nav-rows={} grid-rows={} grid-cols={:?} sel=({},{}) filter-rows={} edits={:?} preview={} query-rows-footer={:?} outcomes={} plan-rows={} history-rows={} pane={}/{} status={:?}",
        ui.get_show_empty(),
        ui.get_show_form(),
        ui.global::<NavState>().get_rows().row_count(),
        c.get_rows().row_count(),
        cols,
        c.get_sel_row(),
        c.get_sel_col(),
        c.get_filter_rows().row_count(),
        e.get_summary().to_string(),
        e.get_preview_open(),
        q.get_footer().to_string(),
        q.get_outcomes().row_count(),
        q.get_plan_rows().row_count(),
        q.get_hist_rows().row_count(),
        v.get_pane_open(),
        v.get_pane_mode(),
        ui.get_status_left().to_string() + " | " + ui.get_status_right().as_str(),
    )
}
