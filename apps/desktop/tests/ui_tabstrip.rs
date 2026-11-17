//! F3 item 6: more tabs than the strip can hold are scrolled to, not squeezed or cut off, and the
//! `All Tabs` list reaches every one of them. Item 7 rides along: same-name Object tabs.
mod ui_common;
use dbclient_desktop::app::AppWindow;
use i_slint_backend_testing::AccessibleRole;
use slint::ComponentHandle;
use slint::platform::WindowEvent;
use ui_common::*;

/// The strip's tab elements, left to right, with their on-screen box.
fn tab_boxes(ui: &AppWindow) -> Vec<(String, f32, f32)> {
    let mut v: Vec<_> = i_slint_backend_testing::ElementQuery::from_root(ui)
        .match_descendants()
        .match_accessible_role(AccessibleRole::Tab)
        .find_all()
        .into_iter()
        .filter(|e| e.accessible_checkable() != Some(true) && e.size().width > 0.0)
        .map(|e| {
            (
                e.accessible_label().unwrap_or_default().to_string(),
                e.absolute_position().x,
                e.size().width,
            )
        })
        .collect();
    v.sort_by(|a, b| a.1.total_cmp(&b.1));
    v.dedup_by(|a, b| a.1 == b.1);
    v
}

/// The strip's visible span: from the window's left edge to the left edge of the `All Tabs` button.
fn right_edge(ui: &AppWindow) -> f32 {
    get(ui, "New connection tab").absolute_position().x
}

#[test]
fn many_tabs_scroll_and_the_list_reaches_every_one() {
    let h = Harness::init();
    let db = h.fixture_db();
    let started = h.build();
    let ui = &started.ui;
    settle();
    quick_connect_sqlite(ui, &db);
    for _ in 0..14 {
        ui.invoke_new_query_tab();
        settle();
    }
    // The strip reveals the active tab a few milliseconds after the layout settled.
    settle();
    settle();
    let boxes = tab_boxes(ui);
    let first_title = query_tab(db.to_str().unwrap());
    assert!(
        boxes.iter().all(|b| b.2 >= 120.0),
        "tabs keep their minimum width: {boxes:?}"
    );
    // The window reports only the tabs near the visible span, so the first one being absent means
    // the strip is scrolled, and the newest tab (the active one) must be the one in view.
    assert!(
        boxes.iter().all(|b| b.0 != first_title),
        "the strip scrolled to the newest tab: {boxes:?}"
    );
    let limit = get(ui, "All Tabs").absolute_position().x;
    let (last, x, w) = boxes.last().unwrap().clone();
    assert!(last.starts_with("Query 15 · "), "{last}");
    assert!(
        x >= 0.0 && x + w <= right_edge(ui) + 0.5 && x + w <= limit,
        "the newest tab {last:?} is in view: x {x} w {w} edge {}",
        right_edge(ui)
    );

    // The wheel moves the strip: earlier tabs come back from the left.
    let first = boxes[0].clone();
    let at = slint::LogicalPosition::new(x + 10.0, 56.0);
    ui.window().dispatch_event(WindowEvent::PointerScrolled {
        position: at,
        delta_x: 0.0,
        delta_y: 300.0,
    });
    settle();
    let after = tab_boxes(ui);
    assert_ne!(
        after[0].0, first.0,
        "scrolling moved the strip: {first:?} -> {:?}",
        after[0]
    );

    // All Tabs lists every tab; choosing one activates it and the strip brings it into view.
    click(ui, "All Tabs");
    let rows: Vec<_> = i_slint_backend_testing::ElementQuery::from_root(ui)
        .match_descendants()
        .match_accessible_role(AccessibleRole::Button)
        .match_predicate(|e| {
            e.accessible_label()
                .is_some_and(|l| l.starts_with("Query ") && l.contains(" · "))
        })
        .find_all();
    let listed: std::collections::BTreeSet<_> =
        rows.iter().filter_map(|r| r.accessible_label()).collect();
    assert_eq!(listed.len(), 15, "one row per tab: {listed:?}");
    let row = rows
        .iter()
        .find(|r| r.accessible_label().as_deref() == Some(first_title.as_str()))
        .expect("the first tab is listed");
    assert!(
        row.accessible_description().is_some_and(|d| !d.is_empty()),
        "a row names its connection"
    );
    row.invoke_accessible_default_action();
    settle();
    let now = tab_boxes(ui);
    let again = now.iter().find(|b| b.0 == first_title).unwrap();
    assert!(
        again.1 >= 0.0 && again.1 + again.2 <= limit,
        "the chosen tab is in view: {again:?}"
    );
}
