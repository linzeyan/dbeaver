//! L3 (D5): the SQL library's open state and width are kept in settings.json, so they survive a
//! restart; dragging its left edge resizes it within the same limits the stored value is held to.
mod ui_common;
use dbclient_desktop::app::QueryUi;
use slint::ComponentHandle;
use slint::platform::{Key, PointerEventButton, WindowEvent};
use ui_common::*;

/// A real drag of the panel's left edge from where it is now to `to_x`, through the window.
fn drag_edge(ui: &dbclient_desktop::app::AppWindow, to_x: f32) {
    let width = ui.global::<QueryUi>().get_library_width();
    // The panel is flush with the window's right edge; the handle is its first few pixels.
    let from = slint::LogicalPosition::new(ui.window().size().width as f32 - width + 3.0, 400.0);
    let button = PointerEventButton::Left;
    let w = ui.window();
    w.dispatch_event(WindowEvent::PointerMoved { position: from });
    w.dispatch_event(WindowEvent::PointerPressed {
        position: from,
        button,
    });
    // In steps, as a mouse moves: each step re-reads the offset from the handle that just moved.
    let steps = 8;
    for i in 1..=steps {
        let x = from.x + (to_x - from.x) * i as f32 / steps as f32;
        w.dispatch_event(WindowEvent::PointerMoved {
            position: slint::LogicalPosition::new(x, 400.0),
        });
        settle();
    }
    w.dispatch_event(WindowEvent::PointerReleased {
        position: slint::LogicalPosition::new(to_x, 400.0),
        button,
    });
    settle();
}

fn width(ui: &dbclient_desktop::app::AppWindow) -> f32 {
    ui.global::<QueryUi>().get_library_width()
}

#[test]
fn the_panel_keeps_its_width_and_open_state_across_a_restart() {
    let h = Harness::init();
    let started = h.build();
    let ui = &started.ui;
    settle();
    assert!(
        find(ui, "SQL Library").is_none(),
        "closed until somebody opens it"
    );
    chord(ui, &[Key::Control, Key::Shift], "H");
    assert!(find(ui, "SQL Library").is_some());
    assert_eq!(width(ui), 320.0, "the default width");

    // 50 px to the left is 50 px wider.
    drag_edge(ui, 1400.0 - 320.0 + 3.0 - 50.0);
    assert!((width(ui) - 370.0).abs() <= 2.0, "{}", width(ui));
    // Past either end the width stops at the limits, which the window enforces by itself.
    drag_edge(ui, 50.0);
    assert_eq!(width(ui), 640.0);
    drag_edge(ui, 1399.0);
    assert_eq!(width(ui), 260.0);
    drag_edge(ui, 1400.0 - 260.0 + 3.0 - 140.0);
    let chosen = width(ui);
    assert!((chosen - 400.0).abs() <= 2.0, "{chosen}");
    drop(started);

    // A restart: same config dir, nothing else carried over.
    let started = h.build();
    let ui = &started.ui;
    settle();
    assert!(
        find(ui, "SQL Library").is_some(),
        "open again after the restart"
    );
    assert_eq!(width(ui), chosen.round());

    // Closing is remembered too, and the width is kept for the next time it opens.
    click(ui, "Close SQL Library");
    assert!(find(ui, "SQL Library").is_none());
    drop(started);
    let started = h.build();
    let ui = &started.ui;
    settle();
    assert!(
        find(ui, "SQL Library").is_none(),
        "closed after the restart"
    );
    chord(ui, &[Key::Control, Key::Shift], "H");
    assert_eq!(width(ui), chosen.round());
}
