//! V3 item 3: query buffers — double-click rename, ⌘T new, ⌘] / ⌘[ cycling (and what ⌘⇧[ / ⌘⇧] do).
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

fn active(ui: &Ui, name: &str) -> bool {
    tab(ui, name).accessible_checked() == Some(true)
}

#[test]
fn query_buffers_rename_new_and_cycle() {
    let h = Harness::init();
    let db = h.fixture_db();
    let started = h.build();
    let ui = &started.ui;
    settle();
    quick_connect_sqlite(ui, &db);
    click(ui, "Query");
    pump_until("the SQL editor", || find(ui, "SQL editor").is_some());

    let first = labels(ui)
        .into_iter()
        .find(|l| l.starts_with("Query ") && l[6..].chars().all(|c| c.is_ascii_digit()))
        .expect("a buffer tab");
    assert!(active(ui, &first));

    // ⌘T: a second buffer, active.
    chord(ui, &[Key::Control], "t");
    let mut buffers: Vec<String> = labels(ui)
        .into_iter()
        .filter(|l| l.starts_with("Query ") && l[6..].chars().all(|c| c.is_ascii_digit()))
        .collect();
    buffers.dedup();
    assert_eq!(
        buffers.len(),
        2,
        "⌘T should add one buffer: {:?}",
        labels(ui)
    );
    let second = buffers.iter().find(|b| **b != first).unwrap().clone();
    assert!(active(ui, &second), "the new buffer is active");
    assert!(!active(ui, &first));

    // Give the buffers different text so a switch is visible.
    type_into(ui, "SQL editor", "SELECT 2");

    // ⌘[ / ⌘] cycle; in the Query view ⌘[ is "Previous Query Tab".
    chord(ui, &[Key::Control], "[");
    assert!(active(ui, &first), "⌘[ goes to the previous buffer");
    assert_ne!(value(ui, "SQL editor"), "SELECT 2");
    chord(ui, &[Key::Control], "]");
    assert!(active(ui, &second), "⌘] goes to the next buffer");
    assert_eq!(value(ui, "SQL editor"), "SELECT 2");
    // Cycling wraps.
    chord(ui, &[Key::Control], "]");
    assert!(active(ui, &first), "⌘] wraps to the first");

    // What is bound for ⌘⇧] / ⌘⇧[ (parity.md's noted limitation): the menu items are `Control + ]`
    // and `Control + [`, and Slint matches the key *text*. A real keyboard sends `}` / `{` with
    // Shift held, which matches neither; `]` / `[` with Shift held (a layout where Shift leaves
    // the character alone) do match. This pins down exactly that, so the manual checklist can say it.
    assert!(active(ui, &first));
    chord(ui, &[Key::Control, Key::Shift], "}");
    assert!(
        active(ui, &first),
        "⌘⇧] as a US keyboard sends it (`}}`) is NOT bound"
    );
    chord(ui, &[Key::Control, Key::Shift], "{");
    assert!(
        active(ui, &first),
        "⌘⇧[ as a US keyboard sends it (`{{`) is NOT bound"
    );
    chord(ui, &[Key::Control, Key::Shift], "]");
    assert!(
        active(ui, &second),
        "Shift + `]` (unchanged character) cycles forward"
    );
    chord(ui, &[Key::Control, Key::Shift], "[");
    assert!(active(ui, &first), "Shift + `[` cycles back");

    // Double-click renames: field appears, Return commits.
    let t = tab(ui, &first);
    pointer_click(ui, &t);
    pointer_click(ui, &t);
    assert!(find(ui, "SQL editor").is_some(), "still in the query view");
    // The rename field is a LineEdit holding the old name.
    let old = first.clone();
    let editing = i_slint_backend_testing::ElementQuery::from_root(ui)
        .match_descendants()
        .match_predicate(move |e| e.accessible_value().is_some_and(|v| v == old.as_str()))
        .find_all();
    assert!(
        !editing.is_empty(),
        "double-click did not open the rename field: {:?}",
        labels(ui)
    );
    editing[0].set_accessible_value("Report");
    settle();
    press(ui, Key::Return);
    assert!(
        !all(ui, "Report").is_empty(),
        "renamed tab missing: {:?}",
        labels(ui)
    );
    assert!(find(ui, &first).is_none(), "old name still shown");

    // A blank name is refused.
    let t = tab(ui, "Report");
    pointer_click(ui, &t);
    pointer_click(ui, &t);
    let f = i_slint_backend_testing::ElementQuery::from_root(ui)
        .match_descendants()
        .match_predicate(|e| e.accessible_value().is_some_and(|v| v == "Report"))
        .find_all();
    f[0].set_accessible_value("");
    settle();
    press(ui, Key::Return);
    press(ui, Key::Escape);
    assert!(
        !all(ui, "Report").is_empty(),
        "blank rename must leave the name"
    );
}
