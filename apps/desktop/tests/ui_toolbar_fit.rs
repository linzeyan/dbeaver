//! L3b: with the SQL Library open the content area is narrow (700 px at the default panel width in
//! a 1280 px window), and the toolbars give up captions, then wrap, instead of clipping. Every
//! button is still found by its accessible label, lies inside the content area and does not sit on
//! its neighbour; the pickers keep room for a connection and a database name.
mod ui_common;
use dbclient_desktop::app::QueryUi;
use slint::ComponentHandle;
use ui_common::*;

const WINDOW: f32 = 1280.0;

/// The edge of the content area: the panel is its stored width, but the window keeps 600 px for
/// the content (the narrowest the toolbars fit in) and the sidebar's 260 px.
fn content_right(ui: &dbclient_desktop::app::AppWindow) -> f32 {
    if find(ui, "SQL Library").is_none() {
        return WINDOW;
    }
    let stored = ui.global::<QueryUi>().get_library_width();
    WINDOW - stored.clamp(260.0, WINDOW - 260.0 - 600.0)
}

/// Left and right edge of each labelled control, which must all be in the content area and in
/// order without overlap (the order the row lays them out in).
fn assert_row_fits(ui: &dbclient_desktop::app::AppWindow, what: &str, row: &[&str]) {
    let right = content_right(ui);
    let mut edge = 0.0_f32;
    for label in row {
        let Some(e) = find(ui, label) else {
            panic!("{what}: no {label:?}; on screen: {:?}", labels(ui));
        };
        let (x, w) = (e.absolute_position().x, e.size().width);
        eprintln!("{what}: {label:?} x={x:.0} w={w:.0} right={:.0}", x + w);
        assert!(
            x + w <= right + 0.5,
            "{what}: {label:?} ends at {:.0}, past the content edge {right:.0}",
            x + w
        );
        assert!(
            x >= edge - 0.5,
            "{what}: {label:?} starts at {x:.0}, on top of the previous control ending at {edge:.0}"
        );
        edge = x + w;
    }
}

fn set_library(h: &Harness, open: bool, width: u32) {
    let dir = h.config_dir().join("dbclient");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("settings.json"),
        format!(r#"{{"sql_library_open":{open},"sql_library_width":{width}}}"#),
    )
    .unwrap();
}

#[test]
fn toolbars_fit_the_content_area_with_the_library_open() {
    let h = Harness::init();
    let db = h.fixture_db();
    // Default width, the stored maximum, and no panel at all (labels shown, as in L2c).
    for (open, width) in [(true, 320), (true, 420), (false, 320)] {
        set_library(&h, open, width);
        let started = h.build();
        let ui = &started.ui;
        ui.window()
            .set_size(slint::PhysicalSize::new(WINDOW as u32, 800));
        settle();
        quick_connect_sqlite(ui, &db);
        let case = format!("panel open={open} width={width}");
        assert_eq!(find(ui, "SQL Library").is_some(), open, "{case}");

        // The Query tab: execution target, then the actions, then the transaction controls. A
        // collapsed caption must not take the accessible label with it, so the lookup is by label.
        show_query(ui);
        assert_row_fits(
            ui,
            &format!("query toolbar, {case}"),
            &[
                "Query connection",
                "Query database",
                "Run",
                "Run Script",
                "Explain",
                "Format",
                "History and Favorites",
                "Manual Commit",
                "Commit",
                "Rollback",
            ],
        );
        // A picker keeps its badge and about ten characters: it does not shrink to "…".
        let conn = get(ui, "Query connection");
        assert!(
            conn.size().width >= 140.0,
            "{case}: the connection picker is {} px wide",
            conn.size().width
        );
        assert!(
            get(ui, "Query database").size().width >= 40.0,
            "{case}: the database picker is {} px wide",
            get(ui, "Query database").size().width
        );

        // The Object tab on Content: name and scope chips, the toggle, the transaction controls,
        // and the filter row.
        open_content(ui, "items", "apple");
        assert_row_fits(
            ui,
            &format!("object toolbar, {case}"),
            &[
                "Content",
                "Structure",
                "Back",
                "Forward",
                "Manual Commit",
                "Commit",
                "Rollback",
            ],
        );
        // The grid's footer: the pager at its right edge, whole and in dbx's order.
        assert_row_fits(
            ui,
            &format!("content footer, {case}"),
            &[
                "Rows per page",
                "First page",
                "Previous page",
                "Page",
                "Next page",
            ],
        );
        // The scope chip ("main @ Fixture (SQLite)") keeps room for ~15 characters.
        let scope = i_slint_backend_testing::ElementQuery::from_root(ui)
            .match_descendants()
            .match_predicate(|e| {
                e.accessible_label()
                    .is_some_and(|l| l.starts_with("main @"))
            })
            .find_all()
            .into_iter()
            .next();
        {
            let scope = scope.unwrap_or_else(|| panic!("{case}: no scope chip: {:?}", labels(ui)));
            assert!(
                scope.size().width >= 100.0,
                "{case}: the scope chip text is {} px wide",
                scope.size().width
            );
        }
        // Both fields keep 160 px; the buttons follow on the same line or, when the row is too
        // short for all of it, on a second one (never clipped).
        let right = content_right(ui);
        for field in ["Custom WHERE", "ORDER BY"] {
            let f = get(ui, field);
            assert!(
                f.size().width >= 160.0,
                "{case}: {field} is {} px wide",
                f.size().width
            );
            assert!(
                f.absolute_position().x + f.size().width <= right + 0.5,
                "{case}: {field}"
            );
        }
        for label in [
            "Reload rows",
            "Add a row",
            "Save the changes",
            "Discard the changes",
        ] {
            let b = get(ui, label);
            eprintln!(
                "filter bar, {case}: {label:?} x={:.0} y={:.0} w={:.0}",
                b.absolute_position().x,
                b.absolute_position().y,
                b.size().width
            );
            assert!(
                b.absolute_position().x + b.size().width <= right + 0.5,
                "{case}: {label:?} is clipped by the content edge {right:.0}"
            );
        }
        drop(started);
    }
}
