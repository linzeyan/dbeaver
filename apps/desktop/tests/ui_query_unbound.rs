//! L2c / D2: a Query tab may have no connection. New Query from the empty state, and ⌘T with no
//! session, open one with an empty picker; Run is disabled until a connection is chosen. Also the
//! restore round trip of an unbound tab and of one rebound to another connection.
mod ui_common;
use dbclient_desktop::store::connections::{self, ConnectionFile, SavedConnection};
use slint::platform::Key;
use ui_common::*;

fn saved(name: &str, db: &std::path::Path) -> SavedConnection {
    SavedConnection {
        name: name.into(),
        scheme: "sqlite".into(),
        path: db.to_string_lossy().into_owned(),
        ..SavedConnection::default()
    }
}

#[test]
fn an_unbound_query_tab_cannot_run_until_a_connection_is_chosen_and_restores_as_it_was() {
    let h = Harness::init();
    let shop = h.fixture_db();
    let other = h.dir.path().join("other.db");
    rusqlite::Connection::open(&other)
        .unwrap()
        .execute_batch("CREATE TABLE items(id INTEGER PRIMARY KEY, name TEXT); INSERT INTO items VALUES (1,'other');")
        .unwrap();
    connections::save(
        &h.config_dir(),
        &ConnectionFile {
            connections: vec![saved("Shop", &shop), saved("Other", &other)],
            ..Default::default()
        },
    )
    .unwrap();
    let started = h.build();
    let ui = &started.ui;
    settle();

    // The empty state's New Query is always there; with no connection selected it opens a tab
    // with nothing to run on.
    assert_eq!(get(ui, "New Query").accessible_enabled(), Some(true));
    click(ui, "New Query");
    assert_eq!(tab_titles(ui), ["Query 1"], "no connection in the title");
    assert_eq!(value(ui, "Query connection"), "");
    assert!(
        labels(ui).iter().any(|l| l == "Query connection"),
        "the picker is there, empty"
    );
    assert!(
        find(ui, "Query database").is_none(),
        "no database without a connection"
    );
    type_into(ui, "SQL editor", "SELECT name FROM items ORDER BY id");
    assert_eq!(get(ui, "Run").accessible_enabled(), Some(false));
    assert_eq!(get(ui, "Run Script").accessible_enabled(), Some(false));

    // ⌘T on the unbound tab (no session) opens another unbound one.
    chord(ui, &[Key::Control], "t");
    assert_eq!(
        tab_titles(ui),
        ["Query 1", "Query 2"],
        "two unbound tabs never share a title"
    );
    click_tab(ui, "Query 1");

    // Choosing a connection enables Run, and the tab is named after it.
    click(ui, "Query connection");
    click(ui, "Use connection Shop");
    pump_until_with(
        &|| format!("the tab to bind to Shop; {:?}", tab_titles(ui)),
        || {
            tab_titles(ui)
                .first()
                .is_some_and(|t| t == &query_tab("Shop"))
        },
    );
    assert_eq!(get(ui, "Run").accessible_enabled(), Some(true));
    click(ui, "Run");
    pump_until("Shop's row", || {
        cell(ui, 1, "name").as_deref() == Some("apple")
    });
    wait_idle(ui);

    // The second, still unbound tab goes to Other; both are then written as they stand.
    click_tab(ui, "Query 2");
    type_into(ui, "SQL editor", "SELECT 1");
    click(ui, "Query connection");
    click(ui, "Use connection Other");
    pump_until_with(
        &|| format!("the second tab to bind to Other; {:?}", tab_titles(ui)),
        || tab_titles(ui).len() == 2 && tab_titles(ui)[1] == "Query 2 · Other",
    );
    // ⌘T on a tab whose session has no connection (a form) opens an unbound tab: that one is what
    // must come back unbound.
    open_new_form(ui);
    chord(ui, &[Key::Control], "t");
    assert_eq!(tab_titles(ui).len(), 4, "{:?}", tab_titles(ui));
    assert_eq!(tab_titles(ui)[3], "Query 1");
    type_into(ui, "SQL editor", "SELECT 3");
    started.write_session();
    drop(started);

    // A new run of the app: the tabs come back, unconnected; the unbound ones still unbound.
    let again = h.build();
    let ui = &again.ui;
    settle();
    let titles = tab_titles(ui);
    assert_eq!(titles.len(), 4, "{titles:?}");
    assert_eq!(titles[0], query_tab("Shop"));
    assert_eq!(titles[1], "Query 2 · Other", "a bound tab keeps its number");
    assert_eq!(titles[3], "Query 1", "unbound stays unbound");
    click_tab(ui, "Query 1");
    assert_eq!(value(ui, "Query connection"), "");
    assert_eq!(value(ui, "SQL editor"), "SELECT 3");
    assert_eq!(get(ui, "Run").accessible_enabled(), Some(false));
}
