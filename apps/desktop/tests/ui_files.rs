//! V6 flow 5: export a table as CSV / JSON Lines / SQL, import files back through the mapping
//! sheet, and Create Table from File. The OS file picker is replaced by the debug-only
//! `DBCLIENT_TEST_FILE` seam in `transfer_ui.rs`; menus are not drivable, so the menu items'
//! own `TransferUi` callbacks are invoked.
mod ui_common;
use dbclient_desktop::app::{AppWindow, TransferUi};
use slint::ComponentHandle;
use std::path::Path;
use ui_common::*;

fn pick(path: &Path) {
    // SAFETY: the process has a single test, and the app only reads it on this thread.
    unsafe { std::env::set_var("DBCLIENT_TEST_FILE", path) };
}

fn wait_notice(ui: &AppWindow, prefix: &str) {
    pump_until_with(
        &|| format!("a notice starting {prefix:?}; labels {:?}", labels(ui)),
        || labels(ui).iter().any(|l| l.starts_with(prefix)),
    );
}

fn count(db: &Path, table: &str) -> i64 {
    rusqlite::Connection::open(db)
        .unwrap()
        .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
        .unwrap()
}

#[test]
fn export_import_and_create_from_file() {
    let h = Harness::init();
    let db = h.fixture_db();
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute_batch("CREATE TABLE items2(id INTEGER PRIMARY KEY, name TEXT, qty INTEGER);")
        .unwrap();
    let started = h.build();
    let ui = &started.ui;
    settle();
    quick_connect_sqlite(ui, &db);
    open_content(ui, "items", "name row 1");
    wait_rows(ui, 5);
    let g = ui.global::<TransferUi>();
    let out = h.dir.path();

    // Export CSV.
    let csv = out.join("items.csv");
    pick(&csv);
    g.invoke_export(0);
    wait_notice(ui, "Exported 5 rows to items.csv");
    let text = std::fs::read_to_string(&csv).unwrap();
    assert_eq!(text.lines().next(), Some("id,name,qty"), "{text}");
    assert!(text.contains("2,banana,3"), "{text}");
    assert_eq!(text.lines().count(), 6, "{text}");

    // Export JSON Lines.
    let jsonl = out.join("items.jsonl");
    pick(&jsonl);
    g.invoke_export(2);
    wait_notice(ui, "Exported 5 rows to items.jsonl");
    let text = std::fs::read_to_string(&jsonl).unwrap();
    assert_eq!(text.lines().count(), 5, "{text}");
    assert!(text.contains("\"banana\""), "{text}");

    // Export SQL: the sheet asks for the table the INSERTs write into.
    let sql = out.join("items.sql");
    pick(&sql);
    g.invoke_export(4);
    pump_until_with(&|| format!("the SQL name sheet; {:?}", labels(ui)), || {
        find(ui, "Table name").is_some()
    });
    type_into(ui, "Table name", "items_copy");
    click(ui, "Choose File…");
    wait_notice(ui, "Exported 5 rows to items.sql");
    let text = std::fs::read_to_string(&sql).unwrap();
    assert!(text.starts_with("INSERT INTO items_copy"), "{text}");
    assert_eq!(
        text.lines().filter(|l| l.starts_with('(')).count(),
        5,
        "{text}"
    );
    assert!(text.contains("items_copy"), "{text}");

    // Import the CSV into items2: the mapping preview pairs the columns by name.
    click(ui, "items2");
    pick(&csv);
    g.invoke_import();
    pump_until_with(&|| format!("the mapping sheet; {:?}", labels(ui)), || {
        find(ui, "Target for qty").is_some()
    });
    for c in ["id", "name", "qty"] {
        assert_eq!(value(ui, &format!("Target for {c}")), c);
    }
    click(ui, "Import");
    wait_notice(ui, "Imported 5 rows from items.csv into items2");
    assert_eq!(count(&db, "items2"), 5);

    // A file column the table lacks is skipped: the sheet says what the orange dot means, with the
    // count, so a silent drop of data is never a surprise.
    let extra = out.join("extra.csv");
    std::fs::write(&extra, "id,name,qty,bonus,note\n1,a,1,x,y\n").unwrap();
    pick(&extra);
    g.invoke_import();
    pump_until_with(&|| format!("the mapping sheet; {:?}", labels(ui)), || {
        find(ui, "Target for bonus").is_some()
    });
    assert!(
        labels(ui)
            .iter()
            .any(|l| l == "2 file columns are not mapped to a table column and are skipped."),
        "{:?}",
        labels(ui)
    );
    click(ui, "Cancel");
    pump_until_with(&|| format!("the sheet closed; {:?}", labels(ui)), || {
        find(ui, "Target for bonus").is_none()
    });

    // Create Table from File: a JSON Lines file with a new shape.
    let people = out.join("people.jsonl");
    std::fs::write(
        &people,
        "{\"id\":1,\"city\":\"Oslo\"}\n{\"id\":2,\"city\":\"Rome\"}\n{\"id\":3,\"city\":\"Lima\"}\n",
    )
    .unwrap();
    pick(&people);
    g.invoke_create_table();
    pump_until_with(&|| format!("the create sheet; {:?}", labels(ui)), || {
        find(ui, "SQL that will run").is_some() && !value(ui, "SQL that will run").is_empty()
    });
    let ddl = value(ui, "SQL that will run");
    assert!(
        ddl.contains("CREATE TABLE") && ddl.contains("people") && ddl.contains("city"),
        "{ddl}"
    );
    click(ui, "Create and Import…");
    pump_until_with(&|| format!("the mapping sheet; {:?}", labels(ui)), || {
        find(ui, "Target for city").is_some()
    });
    click(ui, "Import");
    wait_notice(ui, "Imported 3 rows from people.jsonl into people");
    assert_eq!(count(&db, "people"), 3);
}
