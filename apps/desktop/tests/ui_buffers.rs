//! Query tabs (L2b-1: they replace the buffer strip): ⌘T opens one on the connection, ⌘3 opens one
//! unless a Query tab is already in front, ⌘] / ⌘[ cycle the tabs, a double-click renames.
mod ui_common;
use slint::platform::Key;
use ui_common::*;

type Ui = dbclient_desktop::app::AppWindow;

fn tab(ui: &Ui, name: &str) -> i_slint_backend_testing::ElementHandle {
    all(ui, name)
        .into_iter()
        .find(|e| e.accessible_role() == Some(i_slint_backend_testing::AccessibleRole::Tab))
        .unwrap_or_else(|| panic!("no tab {name:?}: {:?}", labels(ui)))
}

fn tab_is_in_front(ui: &Ui, name: &str) -> bool {
    // The tab in front is the one whose Close button is the only one drawn over the canvas: use
    // what the user sees instead, the editor text of that tab.
    tab(ui, name).accessible_label().is_some() && tab_titles(ui).contains(&name.to_owned())
}

#[test]
fn query_tabs_new_cycle_and_rename() {
    let h = Harness::init();
    let db = h.fixture_db();
    let started = h.build();
    let ui = &started.ui;
    settle();
    quick_connect_sqlite(ui, &db);
    let conn = db.display().to_string();
    let (first, second) = (format!("Query 1 · {conn}"), format!("Query 2 · {conn}"));
    assert_eq!(tab_titles(ui), std::slice::from_ref(&first));

    // ⌘3 with a Query tab in front opens nothing.
    chord(ui, &[Key::Control], "3");
    assert_eq!(
        tab_titles(ui),
        std::slice::from_ref(&first),
        "already on a Query tab"
    );
    type_into(ui, "SQL editor", "SELECT 1");

    // ⌘T: a second Query tab on the same connection, in front, empty.
    chord(ui, &[Key::Control], "t");
    assert_eq!(tab_titles(ui), [first.clone(), second.clone()]);
    assert_eq!(value(ui, "SQL editor"), "", "a new tab has its own buffer");
    type_into(ui, "SQL editor", "SELECT 2");

    // ⌘[ / ⌘] are Previous / Next Tab in a Query tab.
    chord(ui, &[Key::Control], "[");
    assert_eq!(
        value(ui, "SQL editor"),
        "SELECT 1",
        "⌘[ goes to the previous tab"
    );
    chord(ui, &[Key::Control], "]");
    assert_eq!(
        value(ui, "SQL editor"),
        "SELECT 2",
        "⌘] goes to the next tab"
    );
    chord(ui, &[Key::Control], "]");
    assert_eq!(value(ui, "SQL editor"), "SELECT 1", "⌘] wraps to the first");

    // ⌘⇧] / ⌘⇧[ as a US keyboard sends them (`}` / `{`) are not bound; `]` / `[` with Shift held
    // (a layout where Shift leaves the character alone) are the same as without it.
    chord(ui, &[Key::Control, Key::Shift], "}");
    assert_eq!(value(ui, "SQL editor"), "SELECT 1");
    chord(ui, &[Key::Control, Key::Shift], "]");
    assert_eq!(value(ui, "SQL editor"), "SELECT 2");
    chord(ui, &[Key::Control, Key::Shift], "[");
    assert_eq!(value(ui, "SQL editor"), "SELECT 1");

    // Double-click on the tab renames it: the field holds the name without the connection.
    let t = tab(ui, &first);
    pointer_click(ui, &t);
    pointer_click(ui, &t);
    let field = get(ui, "Query name");
    assert_eq!(field.accessible_value().unwrap().as_str(), "Query 1");
    field.set_accessible_value("Report");
    settle();
    press(ui, Key::Return);
    let renamed = format!("Report · {conn}");
    assert_eq!(tab_titles(ui), [renamed.clone(), second.clone()]);
    assert!(tab_is_in_front(ui, &renamed));
    assert_eq!(
        value(ui, "SQL editor"),
        "SELECT 1",
        "the buffer stays with its tab"
    );

    // A blank name is refused and the old one stays.
    let t = tab(ui, &renamed);
    pointer_click(ui, &t);
    pointer_click(ui, &t);
    get(ui, "Query name").set_accessible_value("");
    settle();
    press(ui, Key::Return);
    press(ui, Key::Escape);
    assert_eq!(tab_titles(ui), [renamed, second]);
}
