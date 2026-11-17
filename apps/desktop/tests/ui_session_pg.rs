//! V3 item 10: session restore and the window-close guard end to end with PostgreSQL (V2 did SQLite).
//! First run: save the connection (password into the in-memory vault), connect, stage an edit,
//! close the window (the question, Cancel, then Discard All and Quit), write the session.
//! Second run: the tabs come back not connected, even the one in front (spec §13); its Connect button
//! dials with the saved password (no prompt), and the connection is then open and expanded.
mod ui_common;
use slint::ComponentHandle;
use slint::platform::WindowEvent;
use ui_common::*;

#[test]
#[ignore = "needs PostgreSQL: make db-up (or PG_CONTAINER / PG_PORT)"]
fn postgres_session_restore_and_close_guard() {
    psql("DROP TABLE IF EXISTS public.v3_session");
    psql("CREATE TABLE public.v3_session(id int PRIMARY KEY, label text)");
    psql("INSERT INTO public.v3_session VALUES (1,'one'),(2,'two')");
    let h = Harness::init();

    // ---- first run -------------------------------------------------------------------------
    let started = h.build();
    let ui = &started.ui;
    settle();
    open_new_form(ui);
    type_into(ui, "Name", "PgBench");
    choose(ui, "Kind", "PostgreSQL");
    type_into(ui, "Host", "127.0.0.1");
    type_into(ui, "Port", &pg_port().to_string());
    type_into(ui, "Database", "bench");
    type_into(ui, "User", "bench");
    type_into(ui, "Password", "bench");
    // "Save password" is on by default for a new connection; only switch it on if it is not.
    if get(ui, "Save password").accessible_checked() != Some(true) {
        click(ui, "Save password");
    }
    assert_eq!(get(ui, "Save password").accessible_checked(), Some(true));
    click(ui, "Save");
    pump_until("the saved connection", || in_sidebar(ui, "PgBench"));
    let saved =
        std::fs::read_to_string(h.config_dir().join("dbclient").join("connections.json")).unwrap();
    assert!(
        saved.contains("PgBench") && saved.contains(&pg_port().to_string()),
        "{saved}"
    );
    // The secret is the one string that appears nowhere but the vault: the file holds "bench" as
    // database and user only (a `"password"` key would be a leak).
    assert!(
        !saved.contains("\"password\""),
        "no password key in the file: {saved}"
    );
    assert_eq!(
        saved.matches("\"bench\"").count(),
        2,
        "\"bench\" only as database and user: {saved}"
    );
    assert_eq!(
        h.vault.0.borrow().values().collect::<Vec<_>>(),
        ["bench"],
        "the password went to the vault"
    );
    click(ui, "Connect");
    pump_until_with(&|| format!("navigator; labels {:?}", labels(ui)), || {
        find(ui, "public").is_some()
    });
    click(ui, "public");
    pump_until("the table", || find(ui, "v3_session").is_some());
    click(ui, "v3_session");
    click(ui, "Content");
    pump_until("the grid", || find(ui, "label row 1").is_some());
    wait_rows(ui, 2);
    edit_cell(ui, 1, "label", "uno");
    assert!(can_save_staged(ui));

    // The close guard.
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
    assert!(ui.window().is_visible());
    click(ui, "Cancel");
    assert!(ui.window().is_visible());
    assert_eq!(
        cell(ui, 1, "label").as_deref(),
        Some("uno"),
        "the edit survives Cancel"
    );
    ui.window().dispatch_event(WindowEvent::CloseRequested);
    settle();
    click(ui, "Discard All and Quit");
    assert!(!ui.window().is_visible(), "the window closed");
    assert_eq!(
        psql("SELECT label FROM public.v3_session WHERE id = 1"),
        "one",
        "nothing was written"
    );
    started.write_session();
    drop(started);

    // ---- second run ------------------------------------------------------------------------
    let started = h.build();
    let ui = &started.ui;
    settle();
    // F1: nothing connects at launch, not even the tab in front. It says so and offers Connect; the
    // production server is not touched until somebody has looked at the screen and pressed it.
    pump_until_with(
        &|| format!("the restored tab; labels {:?}", labels(ui)),
        || find(ui, "Close v3_session").is_some(),
    );
    settle();
    assert!(
        labels(ui)
            .iter()
            .any(|l| l.starts_with("Restored from your last session. Press Connect")),
        "{:?}",
        labels(ui)
    );
    assert!(
        find(ui, "public").is_none() && find(ui, "label row 1").is_none(),
        "no navigator and no rows before Connect: {:?}",
        labels(ui)
    );
    assert_eq!(sidebar_counts(ui).0, 0, "nothing is open before Connect");
    click(ui, "Connect");
    pump_until_with(
        &|| format!("the grid after Connect; labels {:?}", labels(ui)),
        || find(ui, "label row 1").is_some(),
    );
    assert!(
        !labels(ui)
            .iter()
            .any(|l| l.starts_with("Enter the password")),
        "the saved password should have been used, not asked for"
    );
    wait_rows(ui, 2);
    assert_eq!(cell(ui, 1, "label").as_deref(), Some("one"));
    assert!(in_sidebar(ui, "PgBench"));
    assert_eq!(sidebar_counts(ui).0, 1, "the restored connection is open");
    assert!(find(ui, "public").is_some(), "...and expanded");
    drop(started);
    let _ = std::process::Command::new("docker")
        .args([
            "exec",
            &pg_container(),
            "psql",
            "-U",
            "bench",
            "-d",
            "bench",
            "-c",
            "SET lock_timeout = '5s'; DROP TABLE IF EXISTS public.v3_session",
        ])
        .output();
}
