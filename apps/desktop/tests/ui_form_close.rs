//! F3 item 9: closing a Form tab that has unsaved edits asks Save / Don't Save / Cancel, by the
//! close button, ⌘W (File ▸ Close Tab) and the window's close button.
mod ui_common;
use slint::ComponentHandle;
use slint::platform::WindowEvent;
use ui_common::*;

#[test]
fn a_form_tab_with_unsaved_edits_asks_before_it_closes() {
    let h = Harness::init();
    let db = h.fixture_db();
    let started = h.build();
    let ui = &started.ui;
    settle();

    // Nothing typed, nothing to lose: the tab closes without a question.
    open_new_form(ui);
    ui.invoke_close_active_tab();
    settle();
    assert!(tab_titles(ui).is_empty(), "{:?}", tab_titles(ui));

    // Close button: Cancel keeps the tab and what was typed.
    open_new_form(ui);
    choose(ui, "Kind", "SQLite");
    type_into(ui, "Name", "Zed");
    type_into(ui, "Path", db.to_str().unwrap());
    click(ui, "Close Zed");
    assert!(
        find(ui, "Save changes to Zed?").is_some(),
        "{:?}",
        labels(ui)
    );
    assert!(find(ui, "Don't Save").is_some());
    click(ui, "Cancel");
    assert!(find(ui, "Save changes to Zed?").is_none());
    assert_eq!(tab_titles(ui), ["Zed"]);
    assert_eq!(value(ui, "Path"), db.to_str().unwrap());

    // ⌘W: Don't Save closes it and nothing reaches the connections file.
    ui.invoke_close_active_tab();
    settle();
    assert!(find(ui, "Save changes to Zed?").is_some());
    click(ui, "Don't Save");
    assert!(tab_titles(ui).is_empty(), "{:?}", tab_titles(ui));
    assert!(
        !in_sidebar(ui, "Zed"),
        "Don't Save saved nothing: {:?}",
        labels(ui)
    );

    // Save writes the connection, then closes the tab.
    open_new_form(ui);
    choose(ui, "Kind", "SQLite");
    type_into(ui, "Name", "Zed");
    type_into(ui, "Path", db.to_str().unwrap());
    ui.invoke_close_active_tab();
    settle();
    click_last(ui, "Save");
    pump_until("Zed in the sidebar", || in_sidebar(ui, "Zed"));
    assert!(tab_titles(ui).is_empty(), "{:?}", tab_titles(ui));

    // The window's close button asks the same question: Cancel keeps the window.
    open_new_form(ui);
    type_into(ui, "Name", "Yak");
    ui.window().dispatch_event(WindowEvent::CloseRequested);
    settle();
    assert!(
        find(ui, "Save changes to Yak?").is_some(),
        "{:?}",
        labels(ui)
    );
    assert!(ui.window().is_visible());
    click(ui, "Cancel");
    assert!(ui.window().is_visible());
    ui.window().dispatch_event(WindowEvent::CloseRequested);
    settle();
    click(ui, "Don't Save");
    assert!(
        !ui.window().is_visible(),
        "Don't Save lets the window close"
    );
}
