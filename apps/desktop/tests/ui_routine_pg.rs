//! F1 item 2: a routine's Object tab is titled by the routine's name (its id is an oid on
//! PostgreSQL), overloads are told apart in the subtitle, and its Structure view keeps its
//! sections together instead of spreading them over the window.
mod ui_common;
use ui_common::*;

#[test]
#[ignore = "needs PostgreSQL: make db-up (or PG_CONTAINER / PG_PORT)"]
fn a_routine_tab_carries_its_name_and_its_sections_sit_together() {
    psql("DROP FUNCTION IF EXISTS public.f1_area(integer)");
    psql("DROP FUNCTION IF EXISTS public.f1_area(text)");
    psql(
        "CREATE FUNCTION public.f1_area(r integer) RETURNS integer LANGUAGE sql AS 'SELECT r * r'",
    );
    psql(
        "CREATE FUNCTION public.f1_area(r text) RETURNS integer LANGUAGE sql AS 'SELECT length(r)'",
    );
    let h = Harness::init();
    let started = h.build();
    let ui = &started.ui;
    settle();
    quick_connect_server(
        ui,
        "PostgreSQL",
        pg_port(),
        "bench",
        "bench",
        "bench",
        "public",
    );
    click(ui, "public");
    pump_until("the Routines group", || find(ui, "Routines").is_some());
    click(ui, "Routines");
    pump_until_with(&|| format!("the routine; {:?}", labels(ui)), || {
        find(ui, "f1_area(r integer)").is_some()
    });
    click(ui, "f1_area(r integer)");
    pump_until_with(&|| format!("the routine tab; {:?}", tab_titles(ui)), || {
        tab_titles(ui).iter().any(|t| t == "f1_area")
    });
    assert!(
        tab_titles(ui)
            .iter()
            .all(|t| t.chars().any(|c| !c.is_ascii_digit())),
        "no tab is titled by an oid: {:?}",
        tab_titles(ui)
    );
    click(ui, "Structure");
    pump_until_with(&|| format!("the facts; {:?}", labels(ui)), || {
        find(ui, "Kind").is_some() && find(ui, "Source").is_some()
    });
    // The signature is what tells the two overloads apart.
    assert!(
        labels(ui)
            .iter()
            .any(|l| l.contains("f1_area(r integer)") && l.contains("public @")),
        "{:?}",
        labels(ui)
    );
    // Layout: Routine heading, then its first fact, then the Source heading: each within a row or
    // two of the one before it (they were ~90px apart each when the spare height was shared out).
    let y = |label: &str| get(ui, label).absolute_position().y;
    let (routine, kind, source) = (y("Routine"), y("Kind"), y("Source"));
    assert!(
        kind - routine < 50.0,
        "Kind sits right under its heading: Routine at {routine}, Kind at {kind}"
    );
    assert!(
        source - kind < 120.0,
        "Source follows the facts: Kind at {kind}, Source at {source}"
    );
    drop(started);
    psql("DROP FUNCTION IF EXISTS public.f1_area(integer)");
    psql("DROP FUNCTION IF EXISTS public.f1_area(text)");
}
