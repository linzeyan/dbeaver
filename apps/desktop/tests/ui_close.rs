//! Flow 7: closing the window with a staged edit asks first; Cancel keeps the window and the edit,
//! "Discard All and Quit" closes it.
mod ui_common;
use slint::ComponentHandle;
use slint::platform::WindowEvent;
use ui_common::*;

#[test]
fn close_with_staged_edit_asks() {
    let h = Harness::init();
    let db = h.fixture_db();
    let started = h.build();
    let ui = &started.ui;
    settle();

    quick_connect_sqlite(ui, &db);
    open_content(ui, "items", "name row 1");
    wait_rows(ui, 5);
    edit_cell(ui, 1, "name", "apricot");
    assert!(find(ui, "Save the changes").is_some());

    // The window manager asks to close.
    ui.window().dispatch_event(WindowEvent::CloseRequested);
    settle();
    assert!(
        find(ui, "Quit with unsaved work?").is_some(),
        "{:?}",
        labels(ui)
    );
    assert!(
        labels(ui).iter().any(|l| l.contains(": 1 staged change")),
        "the question names what would be lost: {:?}",
        labels(ui)
    );
    assert!(
        ui.window().is_visible(),
        "the window stays up while the question is open"
    );
    assert!(find(ui, "Discard All and Quit").is_some());

    // Cancel keeps the window and the staged edit.
    click(ui, "Cancel");
    assert!(
        find(ui, "Discard All and Quit").is_none(),
        "the question is gone"
    );
    assert!(ui.window().is_visible());
    assert_eq!(cell(ui, 1, "name").as_deref(), Some("apricot"));
    assert!(
        find(ui, "Save the changes").is_some(),
        "the edit is still staged"
    );

    // Ask again and agree: the window closes, nothing is written.
    ui.window().dispatch_event(WindowEvent::CloseRequested);
    settle();
    click(ui, "Discard All and Quit");
    assert!(
        !ui.window().is_visible(),
        "Discard All and Quit closes the window"
    );
    let c = rusqlite::Connection::open(&db).unwrap();
    let name: String = c
        .query_row("SELECT name FROM items WHERE id=1", [], |r| r.get(0))
        .unwrap();
    assert_eq!(name, "apple");
}
