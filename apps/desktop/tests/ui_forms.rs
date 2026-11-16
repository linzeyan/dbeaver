//! L2b-2: the Form tab shows only the form. Its title is the connection's name once it has one;
//! Save updates the sidebar; Edit on a connection focuses the Form tab that already edits it.
mod ui_common;
use ui_common::*;

#[test]
fn a_form_tab_is_titled_by_its_name_and_edit_focuses_the_one_that_exists() {
    let h = Harness::init();
    let db = h.fixture_db();
    let started = h.build();
    let ui = &started.ui;
    settle();

    open_new_form(ui);
    assert_eq!(tab_titles(ui), ["New Connection"]);
    assert!(
        find(ui, "Filter connections").is_none() && find(ui, "Quick connect").is_none(),
        "the list left the form: {:?}",
        labels(ui)
    );
    type_into(ui, "Name", "Zed");
    assert_eq!(
        tab_titles(ui),
        ["Zed"],
        "the title follows the name as it is typed"
    );
    type_into(ui, "Name", "");
    assert_eq!(
        tab_titles(ui),
        ["New Connection"],
        "and goes back when it is cleared"
    );
    type_into(ui, "Name", "Zed");
    choose(ui, "Kind", "SQLite");
    type_into(ui, "Path", db.to_str().unwrap());
    click(ui, "Save");
    pump_until("Zed in the sidebar", || in_sidebar(ui, "Zed"));

    // A second, blank form tab; Edit on Zed goes back to the first instead of opening a third.
    click(ui, "New connection tab");
    assert_eq!(tab_titles(ui), ["Zed", "New Connection"]);
    assert_eq!(value(ui, "Name"), "");
    conn_action(ui, "Zed", "edit");
    assert_eq!(tab_titles(ui), ["Zed", "New Connection"], "no third tab");
    assert_eq!(
        value(ui, "Name"),
        "Zed",
        "the tab that edits Zed is in front"
    );
    assert_eq!(value(ui, "Kind"), "SQLite");
    // Its sibling kept what it had.
    click_tab(ui, "New Connection");
    assert_eq!(value(ui, "Name"), "");

    // Delete asks, and takes the row away.
    conn_action(ui, "Zed", "delete");
    assert!(find(ui, "Delete connection").is_some(), "{:?}", labels(ui));
    click(ui, "Delete");
    // The Form tab of the same name is still open and `listed` counts tabs, so ask the rows.
    pump_until("Zed gone from the sidebar", || !in_sidebar(ui, "Zed"));
}
