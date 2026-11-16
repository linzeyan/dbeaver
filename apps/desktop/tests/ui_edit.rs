//! Flow 4: stage an edit, an added row and a deleted row; preview; save; read the file back
//! through a second, independent connection.
mod ui_common;
use ui_common::*;

fn rows_in_file(path: &std::path::Path) -> Vec<(i64, Option<String>, Option<i64>)> {
    let c = rusqlite::Connection::open(path).unwrap();
    let mut s = c
        .prepare("SELECT id, name, qty FROM items ORDER BY id")
        .unwrap();
    s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .map(|r| r.unwrap())
        .collect()
}

#[test]
fn edit_add_delete_preview_save() {
    let h = Harness::init();
    let db = h.fixture_db();
    let started = h.build();
    let ui = &started.ui;
    settle();
    quick_connect_sqlite(ui, &db);
    open_content(ui, "items", "name row 1");
    wait_rows(ui, 5);
    assert!(
        find(ui, "Save the changes").is_none(),
        "no edit bar before an edit"
    );

    // Inline edit: apple -> apricot.
    edit_cell(ui, 1, "name", "apricot");
    assert_eq!(cell(ui, 1, "name").as_deref(), Some("apricot"));
    assert_eq!(mark(ui, 1, "name"), "edited");

    // Add a row and fill it in.
    context_item(ui, 3, "name", "Add Row");
    assert_eq!(row_count(ui), 6);
    assert_eq!(mark(ui, 6, "id"), "new row");
    edit_cell(ui, 6, "id", "6");
    edit_cell(ui, 6, "name", "fig");
    edit_cell(ui, 6, "qty", "2");

    // Delete the banana row.
    context_item(ui, 2, "name", "Delete Row");
    assert_eq!(mark(ui, 2, "name"), "deleted");

    // The statements the save would run.
    click(ui, "Preview the statements");
    let sql = value(ui, "Statements");
    for needle in ["UPDATE", "apricot", "INSERT", "fig", "DELETE"] {
        assert!(sql.contains(needle), "preview lacks {needle:?}: {sql}");
    }
    click(ui, "Close");
    assert!(find(ui, "Statements").is_none());
    // Nothing has been written yet.
    assert_eq!(rows_in_file(&db).len(), 5);
    assert_eq!(rows_in_file(&db)[0].1.as_deref(), Some("apple"));

    // Marks and the bar's summary, as the user reads them.
    assert!(
        labels(ui).contains(&"1 edited · 1 deleted · 1 new".to_owned()),
        "summary missing from {:?}",
        labels(ui)
    );

    // Save: deleting asks first; cancelling keeps everything staged and writes nothing.
    click(ui, "Save the changes");
    assert!(
        labels(ui).iter().any(|l| l.starts_with("Delete 1 row")),
        "the deletion question: {:?}",
        labels(ui)
    );
    click(ui, "Cancel");
    assert!(
        find(ui, "Save the changes").is_some(),
        "cancel keeps the edits staged"
    );
    assert_eq!(rows_in_file(&db).len(), 5);

    // Save again and confirm.
    click(ui, "Save the changes");
    click(ui, "Save");
    pump_until("the edit bar to go away after the save", || {
        find(ui, "Save the changes").is_none()
    });
    wait_rows(ui, 5);

    // What the user sees now: the file's rows.
    assert_eq!(
        column(ui, "name"),
        ["apricot", "cherry", "date", "elder", "fig"]
    );
    assert_eq!(mark(ui, 1, "name"), "");

    // And the file itself, read through a second, independent connection.
    assert_eq!(
        rows_in_file(&db),
        vec![
            (1, Some("apricot".into()), Some(5)),
            (3, Some("cherry".into()), Some(8)),
            (4, Some("date".into()), Some(3)),
            (5, Some("elder".into()), Some(1)),
            (6, Some("fig".into()), Some(2)),
        ]
    );
}
