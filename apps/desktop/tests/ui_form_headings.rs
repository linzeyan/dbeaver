//! V7 finding 2: the connection form's section headings start at the same left edge as its field
//! labels (they used to be centred in the card).
mod ui_common;
use ui_common::*;

#[test]
fn section_headings_are_left_aligned_with_the_labels() {
    let h = Harness::init();
    let started = h.build();
    let ui = &started.ui;
    tall_window(ui);
    open_new_form(ui);
    choose(ui, "Kind", "SQLite");
    let label = texts(ui, "Timeout (seconds)");
    let heading = texts(ui, "Safety");
    assert!(
        !label.is_empty() && !heading.is_empty(),
        "labels {:?}",
        labels(ui)
    );
    let (a, b) = (
        label[0].absolute_position().x,
        heading[0].absolute_position().x,
    );
    assert!((a - b).abs() < 0.5, "label at {a}, heading at {b}");
}
