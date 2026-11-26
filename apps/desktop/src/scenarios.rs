//! `--screenshot-scenario <name>`: puts the real window into a named state, against a SQLite file
//! made here, so that `--screenshot` can show the app with data in it.
//!
//! The state is reached the way a user reaches it: through the callbacks the window's controls
//! call (`invoke_*` on the Slint globals), not by writing into the model. Async work (a connect, a
//! page of rows) is waited for by draining the headless event queue (`screenshot::pump`).

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use slint::{ComponentHandle, Model};
use uuid::Uuid;

use crate::app::{
    AppWindow, AskUi, BrokerUi, ConnectionsState, ContentState, DiffUi, EditUi, LiveUi, NavState,
    ProcessesUi, QueryUi, QuickOpenUi, Started, StructureState, TransferUi, TxUi, ViewUi,
};
use crate::store::connections::{self, SavedConnection};
use crate::store::secrets::Vault;

/// Every scenario, in the order `make desktop-shots` renders them.
pub const NAMES: &[&str] = &[
    "empty-state",
    "connections",
    "navigator-grid",
    "two-connections",
    "filter",
    "pager-first",
    "pager-middle",
    "pager-size-menu",
    "pager-empty",
    "edits",
    "save-preview",
    "query",
    "query-picker",
    "query-error",
    "plan",
    "structure",
    "value-pane",
    "history",
    "history-object",
    "settings-general",
    "settings-connections",
    "settings-grid",
    "settings-editor",
    "settings-sidebar",
    "settings-mcp",
    "about",
    // Offline: SQLite fixtures only.
    "create-table",
    "import-preview",
    "schema-diff",
    "quickopen",
    "quit-question",
    "readonly",
    "tabs-marks",
    "tabs-many",
    "tabs-list",
    "tabs-same-name",
    "script-results",
    // Each needs a server (see `server_var`) and is skipped, with a printed reason, without it.
    "mongo-documents",
    "redis-keys",
    "elastic-documents",
    "broker-mqtt",
    "etcd-watch",
    "processes",
    "routine",
];

/// The scenarios that need a server, and the environment variable (`host:port`) that says where
/// it is. A laptop with no containers leaves them unset, so `make desktop-shots` never needs them.
const SERVER_SCENARIOS: &[(&str, &[&str])] = &[
    ("mongo-documents", &["SHOT_MONGO"]),
    ("redis-keys", &["SHOT_REDIS"]),
    ("elastic-documents", &["SHOT_ELASTIC"]),
    ("broker-mqtt", &["SHOT_MQTT"]),
    ("etcd-watch", &["SHOT_ETCD"]),
    // Either one will do; PostgreSQL wins when both are set.
    ("processes", &["SHOT_PG", "SHOT_MYSQL"]),
    ("routine", &["SHOT_PG"]),
];

/// Why `name` cannot run here, or `None` when it can.
pub fn skip_reason(name: &str) -> Option<String> {
    let (_, vars) = SERVER_SCENARIOS.iter().find(|(n, _)| *n == name)?;
    if vars
        .iter()
        .any(|v| std::env::var(v).is_ok_and(|x| !x.is_empty()))
    {
        return None;
    }
    Some(format!("{} is not set", vars.join(" or ")))
}

/// `host:port` from `var`.
fn endpoint(var: &str) -> Option<(String, String)> {
    let v = std::env::var(var).ok().filter(|v| !v.is_empty())?;
    let (h, p) = v.rsplit_once(':')?;
    Some((h.to_owned(), p.to_owned()))
}

/// A saved connection to the server `var` points at, named `name`.
fn shot_server(
    name: &str,
    scheme: &str,
    var: &str,
    db: &str,
    user: &str,
) -> Option<SavedConnection> {
    let (host, port) = endpoint(var)?;
    let mut c = server_conn(name, "", scheme, &port, db, user);
    c.host = host;
    Some(c)
}

/// An in-memory credential store: a screenshot must never touch the Keychain.
#[derive(Default)]
pub struct MemVault(RefCell<HashMap<String, String>>);

impl Vault for MemVault {
    fn password(&self, id: &Uuid) -> Option<String> {
        self.0.borrow().get(&id.to_string()).cloned()
    }
    fn set_password(&self, id: &Uuid, secret: &str) -> Result<(), String> {
        self.0
            .borrow_mut()
            .insert(id.to_string(), secret.to_owned());
        Ok(())
    }
    fn ssh_secret(&self, id: &Uuid) -> Option<String> {
        self.0.borrow().get(&format!("{id}/ssh")).cloned()
    }
    fn set_ssh_secret(&self, id: &Uuid, secret: &str) -> Result<(), String> {
        self.0
            .borrow_mut()
            .insert(format!("{id}/ssh"), secret.to_owned());
        Ok(())
    }
    fn forget(&self, id: &Uuid) {
        self.0.borrow_mut().remove(&id.to_string());
    }
}

/// What a scenario run needs on disk, made before the window starts.
pub struct Prepared {
    pub dir: PathBuf,
    /// The saved SQLite connection the data scenarios open.
    pub id: Uuid,
}

/// Points `XDG_CONFIG_HOME` at a fresh directory, so the run reads and writes nothing of the
/// user's, then writes the SQLite fixture and the saved-connections file there. Called before the
/// first thing that reads a path.
pub fn prepare(scenario: Option<&str>) -> Result<Prepared, Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("dbclient-shots-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("config"))?;
    // SAFETY: nothing has started a thread yet (the tokio runtime is built on first use, later).
    unsafe {
        std::env::set_var("XDG_CONFIG_HOME", dir.join("config"));
    }
    let db = dir.join("shots.db");
    make_fixture(&db)?;
    let main = sqlite_conn("Shop (SQLite)", "demo", &db.to_string_lossy());
    let id = main.id;
    let archive_db = dir.join("archive.db");
    make_archive(&archive_db)?;
    if scenario == Some("tabs-same-name") {
        // A second `customers`, so that two Object tabs have one name.
        rusqlite::Connection::open(&archive_db)?.execute_batch(
            "CREATE TABLE customers(id INTEGER PRIMARY KEY, name TEXT);
             INSERT INTO customers VALUES (1, 'Ada Alder'), (2, 'Brook Bishop');",
        )?;
    }
    let archive = sqlite_conn("Archive (SQLite)", "demo", &archive_db.to_string_lossy());
    let mut extra = Vec::new();
    // Only the scenarios that open them: every other image keeps the sidebar it always had.
    match scenario {
        Some("readonly") => {
            let mut c = sqlite_conn(READONLY, "demo", &db.to_string_lossy());
            c.read_only = true;
            extra.push(c);
        }
        Some("tabs-marks") => {
            let mut c = sqlite_conn(PRODUCTION, "demo", &db.to_string_lossy());
            c.production = true;
            extra.push(c);
        }
        Some("mongo-documents") => {
            extra.extend(shot_server(MONGO, "mongodb", "SHOT_MONGO", "", ""))
        }
        Some("redis-keys") => extra.extend(shot_server(REDIS, "redis", "SHOT_REDIS", "", "")),
        Some("elastic-documents") => extra.extend(shot_server(
            ELASTIC,
            "elasticsearch",
            "SHOT_ELASTIC",
            "",
            "",
        )),
        Some("broker-mqtt") => extra.extend(shot_server(MQTT, "mqtt", "SHOT_MQTT", "", "")),
        Some("etcd-watch") => extra.extend(shot_server(ETCD, "etcd", "SHOT_ETCD", "", "")),
        Some("processes" | "routine") => {
            extra.extend(shot_server(PG, "postgres", "SHOT_PG", "bench", "bench"));
            if extra.is_empty() {
                extra.extend(shot_server(MYSQL, "mysql", "SHOT_MYSQL", "", "root"));
            }
        }
        Some("import-preview" | "create-table") => {
            let csv = dir.join("people.csv");
            std::fs::write(
                &csv,
                "id,name,email,signup,score,active\n\
                 1,Ada Alder,ada@example.com,2024-03-01,91.5,true\n\
                 2,Brook Bishop,brook@example.com,2024-03-04,78,false\n\
                 3,Chen Castro,chen@example.com,2024-04-12,84.25,true\n\
                 4,Dara Dube,dara@example.com,2024-05-20,66,true\n",
            )?;
            // SAFETY: as above, no thread exists yet. Debug builds only read it (`forced_path`),
            // in place of the native file chooser that a headless run cannot answer.
            unsafe {
                std::env::set_var("DBCLIENT_TEST_FILE", &csv);
            }
        }
        _ => {}
    }
    let file = connections::ConnectionFile {
        connections: vec![
            server_conn(
                "Analytics",
                "work/postgres",
                "postgres",
                "5432",
                "analytics",
                "report",
            ),
            server_conn("Staging", "work", "mysql", "3306", "staging", "app"),
            main,
            archive,
        ]
        .into_iter()
        .chain(extra)
        .collect(),
        ..Default::default()
    };
    connections::save(&dir.join("config"), &file)?;
    Ok(Prepared { dir, id })
}

pub fn cleanup(dir: &Path) {
    let _ = std::fs::remove_dir_all(dir);
}

/// The saved SQLite connection the data scenarios open.
const SHOP: &str = "Shop (SQLite)";
const ARCHIVE: &str = "Archive (SQLite)";
const READONLY: &str = "Shop (read-only)";
const PRODUCTION: &str = "Shop (production)";
const MONGO: &str = "Mongo (shots)";
const REDIS: &str = "Redis (shots)";
const ELASTIC: &str = "Elastic (shots)";
const MQTT: &str = "Mosquitto (shots)";
const ETCD: &str = "etcd (shots)";
const PG: &str = "PostgreSQL (shots)";
const MYSQL: &str = "MySQL (shots)";

const CITIES: [&str; 8] = [
    "Berlin", "Lisbon", "Osaka", "Toronto", "Nairobi", "Oslo", "Lima", "Hanoi",
];
const TIERS: [&str; 3] = ["free", "pro", "team"];
const FIRST: [&str; 10] = [
    "Ada", "Brook", "Chen", "Dara", "Emil", "Farah", "Gus", "Hana", "Ivo", "June",
];
const LAST: [&str; 10] = [
    "Alder", "Bishop", "Castro", "Dube", "Ek", "Fischer", "Gray", "Haas", "Ito", "Jansen",
];

/// The database every scenario opens. `customers` has 200 rows, `orders` 60 (foreign key to
/// customers), `products` 12, `docs` holds JSON text.
fn make_fixture(path: &Path) -> Result<(), rusqlite::Error> {
    let c = rusqlite::Connection::open(path)?;
    c.execute_batch(
        "CREATE TABLE customers(
             id INTEGER PRIMARY KEY, name TEXT NOT NULL, email TEXT, city TEXT, tier TEXT, balance REAL);
         CREATE INDEX customers_city ON customers(city);
         CREATE TABLE orders(
             id INTEGER PRIMARY KEY, customer_id INTEGER NOT NULL REFERENCES customers(id),
             total REAL, status TEXT);
         CREATE UNIQUE INDEX orders_ref ON orders(customer_id, id);
         CREATE TABLE products(id INTEGER PRIMARY KEY, name TEXT, qty INTEGER);
         CREATE TABLE docs(id INTEGER PRIMARY KEY, title TEXT, payload TEXT);
         CREATE VIEW big_orders AS SELECT * FROM orders WHERE total > 100;",
    )?;
    let tx = c.unchecked_transaction()?;
    for i in 0..200usize {
        let name = format!("{} {}", FIRST[i % 10], LAST[(i / 10) % 10]);
        let email = format!(
            "{}.{}{}@example.com",
            FIRST[i % 10].to_lowercase(),
            LAST[(i / 10) % 10].to_lowercase(),
            i
        );
        tx.execute(
            "INSERT INTO customers VALUES (?1,?2,?3,?4,?5,?6)",
            rusqlite::params![
                i as i64 + 1,
                name,
                email,
                CITIES[(i * 3) % 8],
                TIERS[(i * 7) % 3],
                ((i * 37) % 1000) as f64 / 4.0
            ],
        )?;
    }
    for i in 0..60usize {
        tx.execute(
            "INSERT INTO orders VALUES (?1,?2,?3,?4)",
            rusqlite::params![
                i as i64 + 1,
                (i * 11) as i64 % 200 + 1,
                ((i * 53) % 400) as f64 + 9.5,
                ["paid", "shipped", "refunded", "open"][i % 4]
            ],
        )?;
    }
    for (i, (n, q)) in [
        ("Anvil", 14),
        ("Bellows", 3),
        ("Chisel", 40),
        ("Drill", 8),
        ("Easel", 0),
        ("File", 120),
        ("Gauge", 17),
        ("Hammer", 22),
        ("Ink", 64),
        ("Jig", 5),
        ("Kiln", 1),
        ("Lathe", 2),
    ]
    .iter()
    .enumerate()
    {
        tx.execute(
            "INSERT INTO products VALUES (?1,?2,?3)",
            rusqlite::params![i as i64 + 1, n, q],
        )?;
    }
    tx.execute(
        "INSERT INTO docs VALUES (1, 'order 17', ?1)",
        [r#"{"order":{"id":17,"lines":[{"sku":"A-1","qty":2},{"sku":"B-9","qty":1}],"ship":{"city":"東京","express":true}},"note":null}"#],
    )?;
    tx.execute("INSERT INTO docs VALUES (2, 'empty', '{}')", [])?;
    tx.commit()
}

/// A second, small database, so the sidebar can show two connections open at once.
fn make_archive(path: &Path) -> Result<(), rusqlite::Error> {
    rusqlite::Connection::open(path)?.execute_batch(
        "CREATE TABLE invoices(id INTEGER PRIMARY KEY, customer TEXT, total REAL);
         INSERT INTO invoices VALUES (1, 'Ada Alder', 120.5), (2, 'Brook Bishop', 80);
         CREATE TABLE audit_log(id INTEGER PRIMARY KEY, at TEXT, what TEXT);",
    )
}

/// Waits (draining the headless queue) until `cond` holds, or fails after 30 s.
fn wait(what: &str, mut cond: impl FnMut() -> bool) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        crate::screenshot::pump();
        if cond() {
            return Ok(());
        }
        if Instant::now() > deadline {
            return Err(format!("timed out waiting for {what}"));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Lets queued follow-ups run for a moment.
fn settle() {
    for _ in 0..8 {
        crate::screenshot::pump();
        std::thread::sleep(Duration::from_millis(8));
    }
}

fn sqlite_conn(name: &str, folder: &str, path: &str) -> SavedConnection {
    SavedConnection {
        name: name.into(),
        folder: folder.into(),
        scheme: "sqlite".into(),
        path: path.into(),
        ..SavedConnection::default()
    }
}

fn server_conn(
    name: &str,
    folder: &str,
    scheme: &str,
    port: &str,
    db: &str,
    user: &str,
) -> SavedConnection {
    SavedConnection {
        name: name.into(),
        folder: folder.into(),
        scheme: scheme.into(),
        host: "127.0.0.1".into(),
        port: port.into(),
        database: db.into(),
        user: user.into(),
        ..SavedConnection::default()
    }
}

/// The index of the first navigator row labelled `label`.
fn nav_row(ui: &AppWindow, label: &str) -> Option<usize> {
    let rows = ui.global::<NavState>().get_rows();
    (0..rows.row_count()).find(|&i| rows.row_data(i).is_some_and(|r| r.label == label))
}

/// Like `nav_row`, but only below row `after`.
fn nav_row_after(ui: &AppWindow, after: usize, label: &str) -> Option<usize> {
    let rows = ui.global::<NavState>().get_rows();
    (after + 1..rows.row_count()).find(|&i| rows.row_data(i).is_some_and(|r| r.label == label))
}

/// Rows of a table's first page: `customers` (200 rows) and `orders` (60) open on this many.
const PAGE: usize = 50;

fn rows_loaded(ui: &AppWindow, n: usize) -> bool {
    let c = ui.global::<ContentState>();
    !c.get_busy() && !c.get_veil() && c.get_rows().row_count() == n
}

fn column_index(ui: &AppWindow, name: &str) -> Result<i32, String> {
    let cols = ui.global::<ContentState>().get_columns();
    (0..cols.row_count())
        .find(|&i| cols.row_data(i).is_some_and(|c| c.name == name))
        .map(|i| i as i32)
        .ok_or_else(|| format!("no column {name}"))
}

/// The index of the connection row titled `title`.
fn conn_row(ui: &AppWindow, title: &str) -> Option<usize> {
    let rows = ui.global::<NavState>().get_rows();
    (0..rows.row_count()).find(|&i| {
        rows.row_data(i)
            .is_some_and(|r| r.kind == 21 && r.label == title)
    })
}

/// Expands the saved connection `title` (which connects it) and waits for its tree.
fn open_connection(ui: &AppWindow, title: &str, expect: &str) -> Result<(), String> {
    open_server(ui, title, "", expect)
}

/// Lists what the sidebar holds, for a timeout message that says what was there instead.
fn nav_labels(ui: &AppWindow) -> String {
    let rows = ui.global::<NavState>().get_rows();
    rows.iter()
        .map(|r| format!("{}{}", " ".repeat(r.depth as usize), r.label))
        .collect::<Vec<_>>()
        .join(" | ")
}

/// [`open_connection`] for a server: answers the "Enter the password" question the app asks of a
/// connection with none saved (empty for a server that has none).
fn open_server(ui: &AppWindow, title: &str, password: &str, expect: &str) -> Result<(), String> {
    let row = conn_row(ui, title).ok_or_else(|| format!("no connection row {title:?}"))?;
    ui.global::<NavState>()
        .invoke_row_double_clicked(row as i32);
    let g = ui.global::<ConnectionsState>();
    wait(&format!("{title}'s tree to list {expect:?}"), || {
        if g.get_dialog_kind() == 3 {
            g.invoke_dialog_accept(password.into());
        }
        match (expect.is_empty(), conn_row(ui, title)) {
            (false, _) => nav_row(ui, expect).is_some(),
            // Anything below the connection but the "Loading…" note: a tree, or "No databases".
            (true, Some(c)) => ui
                .global::<NavState>()
                .get_rows()
                .row_data(c + 1)
                .is_some_and(|r| r.label != "Loading…" && r.depth > 0 && r.kind != 21),
            (true, None) => false,
        }
    })
    .map_err(|e| format!("{e}; the sidebar: {}", nav_labels(ui)))
}

/// Opens a Query tab on the connection row `title` (which must be connected).
fn new_query_on(ui: &AppWindow, title: &str) -> Result<(), String> {
    let row = conn_row(ui, title).ok_or_else(|| format!("no connection row {title:?}"))?;
    ui.global::<NavState>()
        .invoke_conn_action(row as i32, "new-query".into());
    settle();
    Ok(())
}

/// Runs `sql` in the Query tab in front and waits for it to end (with or without a grid).
fn run_to_end(ui: &AppWindow, sql: &str, script: bool) -> Result<(), String> {
    run_query(ui, sql, script);
    let q = ui.global::<QueryUi>();
    settle();
    wait("the statement to end", || !q.get_running())?;
    settle();
    Ok(())
}

/// Toggles the first sidebar row `label` below row `after` open, if it is not open already.
fn expand_after(ui: &AppWindow, after: usize, label: &str) -> Result<(), String> {
    let nav = ui.global::<NavState>();
    wait(&format!("{label} in the sidebar"), || {
        nav_row_after(ui, after, label).is_some()
    })
    .map_err(|e| format!("{e}; the sidebar: {}", nav_labels(ui)))?;
    let i = nav_row_after(ui, after, label).unwrap();
    if !nav.get_rows().row_data(i).is_some_and(|r| r.expanded) {
        nav.invoke_row_toggled(i as i32);
    }
    settle();
    Ok(())
}

/// The first row of `kind` below row `after`.
fn kind_after(ui: &AppWindow, after: usize, kind: i32) -> Option<usize> {
    let rows = ui.global::<NavState>().get_rows();
    (after + 1..rows.row_count()).find(|&i| rows.row_data(i).is_some_and(|r| r.kind == kind))
}

/// The id of the first tab whose icon is `icon` (5 Query), or, with `not`, the first that is not.
fn tab_with_icon(ui: &AppWindow, icon: i32, not: bool) -> Option<i32> {
    ui.get_tabs()
        .iter()
        .find(|t| (t.icon == icon) != not && t.icon != 0)
        .map(|t| t.id)
}

/// Shop's `customers` in Content, then Archive's `invoices` in a tab of its own: two connections
/// open, the second one in front.
fn open_both(started: &Started, id: Uuid) -> Result<(), String> {
    let ui = &started.ui;
    open_table(started, id, "customers", 1)?;
    wait("the first page", || rows_loaded(ui, PAGE))?;
    // Both trees hold a `main`; the archive's is the one below its own connection row.
    let row = conn_row(ui, ARCHIVE).ok_or("no Archive row")?;
    let nav = ui.global::<NavState>();
    nav.invoke_row_double_clicked(row as i32);
    wait("the archive's main", || {
        nav_row_after(ui, row, "main").is_some()
    })?;
    nav.invoke_row_toggled(nav_row_after(ui, row, "main").unwrap() as i32);
    wait("the archive's tables", || {
        nav_row_after(ui, row, "invoices").is_some()
    })?;
    nav.invoke_row_clicked(nav_row_after(ui, row, "invoices").unwrap() as i32);
    settle();
    wait("the archive's rows", || rows_loaded(ui, 2))
}

/// Waits for the first row `label` below row `after` and returns its index.
fn wait_row_after(ui: &AppWindow, after: usize, label: &str) -> Result<usize, String> {
    wait(&format!("{label} below its connection"), || {
        nav_row_after(ui, after, label).is_some()
    })
    .map_err(|e| format!("{e}; the sidebar: {}", nav_labels(ui)))?;
    Ok(nav_row_after(ui, after, label).unwrap())
}

fn refresh_nav(ui: &AppWindow) {
    ui.global::<NavState>().invoke_refresh();
    settle();
}

/// Connects the saved SQLite connection and opens `table` in `view` (0 Structure, 1 Content, 2 Query).
fn open_table(started: &Started, _id: Uuid, table: &str, view: i32) -> Result<(), String> {
    open_table_in(started, SHOP, table, view)
}

fn open_table_in(started: &Started, conn: &str, table: &str, view: i32) -> Result<(), String> {
    let ui = &started.ui;
    open_connection(ui, conn, "main")?;
    let nav = ui.global::<NavState>();
    if nav_row(ui, table).is_none() {
        nav.invoke_row_toggled(nav_row(ui, "main").unwrap() as i32);
    }
    wait("the table in the navigator", || {
        nav_row(ui, table).is_some()
    })?;
    nav.invoke_row_clicked(nav_row(ui, table).unwrap() as i32);
    settle();
    ui.invoke_select_view(view);
    settle();
    Ok(())
}

fn run_query(ui: &AppWindow, sql: &str, script: bool) {
    let q = ui.global::<QueryUi>();
    q.set_editor_text(sql.into());
    q.invoke_text_edited(sql.into());
    settle();
    if script {
        ui.invoke_run_script();
    } else {
        ui.invoke_run_query();
    }
}

/// Stages the edits the `edits` and `save-preview` scenarios show on `products`.
fn stage_edits(ui: &AppWindow) -> Result<(), String> {
    let e = ui.global::<EditUi>();
    let name = column_index(ui, "name")?;
    let qty = column_index(ui, "qty")?;
    e.invoke_begin_edit(1, name);
    settle();
    e.invoke_commit_edit("Bellows (rev. 2)".into());
    settle();
    e.invoke_begin_edit(1, qty);
    settle();
    e.invoke_commit_edit("30".into());
    settle();
    e.invoke_add_row();
    settle();
    let new_row = ui.global::<ContentState>().get_rows().row_count() as i32 - 1;
    for (col, text) in [
        (column_index(ui, "id")?, "13"),
        (name, "Mallet"),
        (qty, "9"),
    ] {
        e.invoke_begin_edit(new_row, col);
        settle();
        e.invoke_commit_edit(text.into());
        settle();
    }
    e.invoke_delete_row(4);
    settle();
    wait("the staged edits to be counted", || {
        e.get_summary().contains("1 deleted") && e.get_summary().contains("1 new")
    })
}

/// Runs a few statements so the history panel has entries (two succeed, one fails).
fn fill_history(ui: &AppWindow) -> Result<(), String> {
    let q = ui.global::<QueryUi>();
    for sql in [
        "SELECT city, count(*) AS n FROM customers GROUP BY city ORDER BY n DESC",
        "SELECT * FROM orders WHERE status = 'refunded'",
    ] {
        run_query(ui, sql, false);
        wait("a statement to finish", || {
            q.get_has_result() && !q.get_running()
        })?;
    }
    run_query(ui, "SELECT * FROM no_such_table", false);
    wait("the failing statement to finish", || {
        !q.get_running() && q.get_footer_is_error()
    })
}

pub fn drive(started: &Started, name: &str, prep: &Prepared, dark: bool) -> Result<(), String> {
    let ui = &started.ui;
    let id = prep.id;
    match name {
        // Nothing open: the empty state, with the saved connections listed.
        "empty-state" => settle(),
        // A saved connection's form beside the sidebar's folders.
        "connections" => {
            let row = conn_row(ui, SHOP).ok_or("no Shop row")?;
            ui.global::<NavState>()
                .invoke_conn_action(row as i32, "edit".into());
            settle();
        }
        // Two connections open at once, each with its own tree, and a table of the second one.
        "two-connections" => open_both(started, id)?,
        "navigator-grid" => {
            open_table(started, id, "customers", 1)?;
            wait("the first page", || rows_loaded(ui, PAGE))?;
            let c = ui.global::<ContentState>();
            c.invoke_sort_clicked(column_index(ui, "city")?);
            wait("the sort to land", || {
                let cols = c.get_columns();
                cols.row_data(column_index(ui, "city").unwrap_or(0) as usize)
                    .is_some_and(|x| x.sort == 1)
                    && rows_loaded(ui, PAGE)
            })?;
            settle();
            c.set_sel_row(2);
            c.set_sel_col(column_index(ui, "name")?);
            ui.global::<ViewUi>().invoke_selection_changed();
            settle();
        }
        "filter" => {
            open_table(started, id, "customers", 1)?;
            wait("the first page", || rows_loaded(ui, PAGE))?;
            let c = ui.global::<ContentState>();
            for (row, col, value) in [(0, "city", "Berlin"), (1, "tier", "pro")] {
                c.invoke_filter_add();
                settle();
                c.invoke_filter_column_changed(row, column_index(ui, col)?);
                settle();
                c.invoke_filter_value_edited(row, value.into());
                settle();
            }
            c.invoke_filter_apply();
            wait("the filtered rows", || {
                let n = c.get_rows().row_count();
                !c.get_busy() && n > 0 && n < PAGE
            })?;
            settle();
        }
        // The pager in the grid's footer: the first page of many (nothing before it), a middle
        // page with the page-size menu closed and open, and a page past the end.
        "pager-first" | "pager-middle" | "pager-size-menu" | "pager-empty" => {
            open_table(started, id, "customers", 1)?;
            wait("the first page", || rows_loaded(ui, PAGE))?;
            let c = ui.global::<ContentState>();
            match name {
                "pager-first" => {}
                "pager-empty" => {
                    c.invoke_page_jump("9".into());
                    wait("the empty page", || {
                        !c.get_busy() && c.get_message() == "No rows on page 9"
                    })?;
                }
                _ => {
                    c.invoke_page_next();
                    wait("the second page", || {
                        c.get_page() == 2 && rows_loaded(ui, PAGE)
                    })?;
                    if name == "pager-size-menu" {
                        c.set_size_menu_open(true);
                    }
                }
            }
            settle();
        }
        "edits" | "save-preview" => {
            open_table(started, id, "products", 1)?;
            wait("12 rows", || rows_loaded(ui, 12))?;
            stage_edits(ui)?;
            if name == "save-preview" {
                let e = ui.global::<EditUi>();
                e.invoke_preview();
                wait("the preview", || e.get_preview_open())?;
            }
        }
        "query" => {
            open_table(started, id, "customers", 2)?;
            run_query(
                ui,
                "-- customers by city\nSELECT id, name, city, '你好，世界 — 東京の顧客' AS greeting\nFROM customers\nWHERE city IN ('Berlin', 'Osaka') AND tier = 'pro'\nORDER BY city, id\nLIMIT 50;",
                false,
            );
            let q = ui.global::<QueryUi>();
            wait("the result grid", || q.get_has_result() && !q.get_running())?;
        }
        // The Query toolbar's connection menu open over the editor.
        "query-picker" => {
            open_table(started, id, "customers", 2)?;
            run_query(
                ui,
                "SELECT id, name, city FROM customers WHERE tier = 'pro' ORDER BY city, id LIMIT 50;",
                false,
            );
            let q = ui.global::<QueryUi>();
            wait("the result grid", || q.get_has_result() && !q.get_running())?;
            q.invoke_target_open(1);
            wait("the connection menu", || q.get_target_menu() == 1)?;
        }
        "query-error" => {
            open_table(started, id, "customers", 2)?;
            run_query(
                ui,
                "SELECT count(*) FROM customers;\nSELECT name, citty FROM customers WHERE id = 1;\nSELECT 2;",
                true,
            );
            let q = ui.global::<QueryUi>();
            wait("the script's error", || {
                !q.get_running() && q.get_footer_is_error()
            })?;
        }
        "plan" => {
            open_table(started, id, "customers", 2)?;
            run_query(
                ui,
                "SELECT c.name, o.total FROM customers c JOIN orders o ON o.customer_id = c.id WHERE c.city = 'Berlin' ORDER BY o.total DESC",
                false,
            );
            let q = ui.global::<QueryUi>();
            wait("the statement to finish", || {
                q.get_has_result() && !q.get_running()
            })?;
            ui.invoke_explain_query();
            wait("the plan", || q.get_has_plan() && q.get_showing_plan())?;
        }
        "structure" => {
            open_table(started, id, "orders", 0)?;
            let s = ui.global::<crate::app::StructureState>();
            wait("the structure sections", || {
                s.get_sections().row_count() > 0
            })?;
            settle();
        }
        "value-pane" => {
            open_table(started, id, "docs", 1)?;
            wait("2 rows", || rows_loaded(ui, 2))?;
            let c = ui.global::<ContentState>();
            c.set_sel_row(0);
            c.set_sel_col(column_index(ui, "payload")?);
            let v = ui.global::<ViewUi>();
            v.invoke_selection_changed();
            settle();
            v.invoke_toggle_pane();
            wait("the JSON pane", || {
                v.get_pane_open() && v.get_pane_mode() == 1
            })?;
        }
        "history" => {
            open_table(started, id, "customers", 2)?;
            fill_history(ui)?;
            ui.invoke_toggle_history();
            let q = ui.global::<QueryUi>();
            wait("the history entries", || {
                q.get_history_open() && q.get_hist_rows().row_count() >= 3
            })?;
        }
        // The library is shared by every tab: open here over an Object tab (Content of `orders`).
        "history-object" => {
            open_table(started, id, "customers", 2)?;
            fill_history(ui)?;
            ui.invoke_toggle_history();
            let nav = ui.global::<NavState>();
            nav.invoke_row_clicked(nav_row(ui, "orders").ok_or("no orders row")? as i32);
            wait("the orders rows", || rows_loaded(ui, PAGE))?;
            let q = ui.global::<QueryUi>();
            wait("the history entries", || {
                q.get_history_open() && q.get_hist_rows().row_count() >= 3
            })?;
        }
        // File ▸ Create Table from File…: the columns inferred from a CSV, and the statement.
        "create-table" | "import-preview" => {
            open_table(started, id, "products", 1)?;
            wait("12 rows", || rows_loaded(ui, 12))?;
            let t = ui.global::<TransferUi>();
            if name == "create-table" {
                t.invoke_create_table();
                wait("the create-table sheet", || {
                    t.get_sheet() == 3 && !t.get_sql().is_empty()
                })?;
            } else {
                t.invoke_import();
                wait("the import mapping", || {
                    t.get_sheet() == 2 && t.get_rows().row_count() > 0
                })?;
            }
            settle();
        }
        // Database ▸ Compare Schemas… between the two open SQLite files.
        "schema-diff" => {
            open_both(started, id)?;
            let d = ui.global::<DiffUi>();
            wait("Compare Schemas to be available", || d.get_can_open())?;
            d.invoke_show();
            wait("the sheet", || d.get_open())?;
            settle();
            d.invoke_compare();
            wait("the differences", || {
                !d.get_busy() && !d.get_summary().is_empty()
            })?;
            settle();
        }
        // ⇧⌘O with a few letters typed.
        "quickopen" => {
            open_table(started, id, "customers", 1)?;
            wait("the first page", || rows_loaded(ui, PAGE))?;
            let q = ui.global::<QuickOpenUi>();
            q.invoke_show();
            wait("the palette", || q.get_open())?;
            q.invoke_query_edited("cust".into());
            wait("matches", || q.get_rows().row_count() > 0)?;
            settle();
        }
        // The close guard with a manual-commit transaction holding an uncommitted write.
        "quit-question" => {
            open_table(started, id, "customers", 2)?;
            let tx = ui.global::<TxUi>();
            wait("a transactional connection", || tx.get_transactional())?;
            tx.invoke_set_manual(true);
            wait("manual commit", || tx.get_manual())?;
            run_to_end(ui, "INSERT INTO products VALUES (99, 'Temp', 1);", false)?;
            wait("the transaction to open", || tx.get_open())?;
            ui.invoke_quit_requested();
            let ask = ui.global::<AskUi>();
            wait("the quit question", || ask.get_open())?;
        }
        // A connection marked read-only: the write is refused, and the Query tab says so.
        "readonly" => {
            open_table_in(started, READONLY, "products", 2)?;
            run_to_end(ui, "UPDATE products SET qty = 0 WHERE id = 1;", false)?;
            let q = ui.global::<QueryUi>();
            wait("the refusal", || q.get_message().contains("Not run"))?;
        }
        // The active tab's line is on top, a production tab's is red along the bottom: the last
        // tab is both, the one before it only production, the first only neither.
        "tabs-marks" => {
            open_table(started, id, "customers", 1)?;
            wait("the first page", || rows_loaded(ui, PAGE))?;
            // Both trees hold these tables: the ones below the production row are the ones to open.
            let nav = ui.global::<NavState>();
            let row = conn_row(ui, PRODUCTION).ok_or("no production row")?;
            nav.invoke_row_double_clicked(row as i32);
            let main = wait_row_after(ui, row, "main")?;
            nav.invoke_row_toggled(main as i32);
            for (table, rows) in [("products", 12), ("orders", PAGE)] {
                let at = wait_row_after(ui, row, table)?;
                nav.invoke_row_clicked(at as i32);
                wait("the rows", || rows_loaded(ui, rows))?;
            }
        }
        // More tabs than the strip holds: it scrolls to the newest, and ⌄ lists them all.
        "tabs-many" | "tabs-list" => {
            open_table(started, id, "customers", 1)?;
            wait("the first page", || rows_loaded(ui, PAGE))?;
            for _ in 0..12 {
                ui.invoke_new_query_tab();
                settle();
            }
            settle();
            if name == "tabs-list" {
                ui.set_tab_list_open(true);
                settle();
            }
        }
        // The same table name on two connections: both tabs say whose.
        "tabs-same-name" => {
            open_table(started, id, "customers", 1)?;
            wait("the first page", || rows_loaded(ui, PAGE))?;
            let row = conn_row(ui, ARCHIVE).ok_or("no Archive row")?;
            let nav = ui.global::<NavState>();
            nav.invoke_row_double_clicked(row as i32);
            let main = wait_row_after(ui, row, "main")?;
            nav.invoke_row_toggled(main as i32);
            let table = wait_row_after(ui, row, "customers")?;
            nav.invoke_row_clicked(table as i32);
            wait("2 rows", || rows_loaded(ui, 2))?;
        }
        // A script keeps each result: the first of three is on show, with its own rows.
        "script-results" => {
            open_table(started, id, "customers", 2)?;
            run_query(
                ui,
                "SELECT id, name, city FROM customers ORDER BY id LIMIT 6;\nSELECT count(*) AS orders FROM orders;\nSELECT name, qty FROM products ORDER BY id LIMIT 4;",
                true,
            );
            let q = ui.global::<QueryUi>();
            wait("the script to finish", || {
                !q.get_running() && q.get_outcomes().row_count() == 3
            })?;
            q.invoke_outcome_selected(0);
            q.set_showing_summary(false);
            settle();
        }
        "mongo-documents" => {
            // A fresh server lists no databases (the system ones are hidden); a rerun lists `shots`.
            open_server(ui, MONGO, "", "")?;
            new_query_on(ui, MONGO)?;
            run_to_end(ui, r#"{"dropDatabase": 1, "$db": "shots"}"#, false)?;
            run_to_end(
                ui,
                r#"{"insert": "items", "$db": "shots", "documents": [
                    {"name": "apple", "qty": 5, "meta": {"color": "red"}, "tags": ["a", "b"]},
                    {"name": "banana", "qty": 3, "meta": {"color": "yellow"}, "tags": []},
                    {"name": "cherry", "qty": 8, "meta": {"color": "red"}, "tags": ["c"]}]}"#,
                false,
            )?;
            refresh_nav(ui);
            let c = conn_row(ui, MONGO).ok_or("no connection row")?;
            expand_after(ui, c, "shots")?;
            let items = wait_row_after(ui, c, "items")?;
            ui.global::<NavState>().invoke_row_clicked(items as i32);
            settle();
            ui.invoke_select_view(1);
            wait("3 documents", || rows_loaded(ui, 3))?;
        }
        "redis-keys" => {
            open_server(ui, REDIS, "", "db0")?;
            new_query_on(ui, REDIS)?;
            for cmd in [
                "DEL shots:str shots:hash shots:list",
                "SET shots:str hello",
                "HSET shots:hash f1 one f2 two f3 three",
                "RPUSH shots:list a b c",
            ] {
                run_to_end(ui, cmd, false)?;
            }
            refresh_nav(ui);
            let c = conn_row(ui, REDIS).ok_or("no connection row")?;
            expand_after(ui, c, "db0")?;
            let hash = wait_row_after(ui, c, "hash")?;
            ui.global::<NavState>().invoke_row_clicked(hash as i32);
            settle();
            ui.invoke_select_view(1);
            wait("the hash key", || rows_loaded(ui, 1))?;
        }
        "elastic-documents" => {
            open_server(ui, ELASTIC, "", "indices")?;
            new_query_on(ui, ELASTIC)?;
            run_to_end(ui, "DELETE /shots", false)?;
            for (i, (n, q)) in [("apple", 5), ("banana", 3), ("cherry", 8)]
                .iter()
                .enumerate()
            {
                run_to_end(
                    ui,
                    &format!(
                        "PUT /shots/_doc/{}?refresh=true\n{{\"name\": \"{n}\", \"qty\": {q}}}",
                        i + 1
                    ),
                    false,
                )?;
            }
            refresh_nav(ui);
            let c = conn_row(ui, ELASTIC).ok_or("no connection row")?;
            expand_after(ui, c, "indices")?;
            let shots = wait_row_after(ui, c, "shots")?;
            ui.global::<NavState>().invoke_row_clicked(shots as i32);
            settle();
            ui.invoke_select_view(1);
            wait("3 documents", || rows_loaded(ui, 3))?;
        }
        "broker-mqtt" => {
            let row = conn_row(ui, MQTT).ok_or("no connection row")?;
            ui.global::<NavState>().invoke_row_clicked(row as i32);
            let g = ui.global::<ConnectionsState>();
            wait("the broker pane", || {
                if g.get_dialog_kind() == 3 {
                    g.invoke_dialog_accept("".into());
                }
                ui.get_show_broker()
            })?;
            let b = ui.global::<BrokerUi>();
            b.invoke_subscribe("shots/#".into(), 0);
            wait("the subscription", || b.get_chips().row_count() == 1)?;
            for (topic, payload) in [
                ("shots/kitchen/temp", r#"{"celsius": 21.5, "unit": "C"}"#),
                ("shots/kitchen/humidity", "48"),
                ("shots/garage/door", "open"),
                ("shots/garage/door", "closed"),
            ] {
                b.invoke_publish(topic.into(), payload.into(), "".into(), "".into(), 0, false);
                settle();
            }
            wait("4 messages", || b.get_messages().row_count() >= 4)?;
            let first = b.get_messages().row_data(0).ok_or("no message")?;
            b.invoke_select(first.seq);
            wait("the detail", || b.get_has_detail())?;
        }
        "etcd-watch" => {
            open_server(ui, ETCD, "", "keys")?;
            new_query_on(ui, ETCD)?;
            for cmd in [
                // A rerun against the same server must show the same keys.
                "del /shots/ --prefix",
                "put /shots/a one",
                "put /shots/b two",
                "put /shots/limits rps=50",
            ] {
                run_to_end(ui, cmd, false)?;
            }
            refresh_nav(ui);
            let c = conn_row(ui, ETCD).ok_or("no connection row")?;
            expand_after(ui, c, "keys")?;
            let group = wait_row_after(ui, c, "/shots/")?;
            ui.global::<NavState>().invoke_row_clicked(group as i32);
            settle();
            ui.invoke_select_view(1);
            wait("the keys", || {
                let c = ui.global::<ContentState>();
                !c.get_busy() && !c.get_veil() && c.get_rows().row_count() >= 3
            })
            .map_err(|e| {
                let c = ui.global::<ContentState>();
                format!(
                    "{e}: {} rows, busy={}, sidebar: {}",
                    c.get_rows().row_count(),
                    c.get_busy(),
                    nav_labels(ui)
                )
            })?;
            let object = tab_with_icon(ui, 5, true).ok_or("no object tab")?;
            ui.global::<ContentState>().invoke_watch();
            let live = ui.global::<LiveUi>();
            wait("the watch pane", || live.get_open())?;
            settle();
            // Events the watch sees: puts from the Query tab, then back to the watch.
            ui.invoke_activate_tab(tab_with_icon(ui, 5, false).ok_or("no query tab")?);
            settle();
            run_to_end(ui, "put /shots/c three", false)?;
            run_to_end(ui, "put /shots/a one-again", false)?;
            ui.invoke_activate_tab(object);
            wait("the watch's events", || {
                live.get_messages().row_count() >= 2
            })?;
        }
        "processes" => {
            let (title, password) = if conn_row(ui, PG).is_some() {
                (PG, "bench")
            } else {
                (MYSQL, "test")
            };
            open_server(ui, title, password, "")?;
            new_query_on(ui, title)?;
            let p = ui.global::<ProcessesUi>();
            wait("Server Processes to be available", || p.get_can_open())?;
            p.invoke_show();
            wait("the process list", || {
                p.get_open() && !p.get_busy() && p.get_rows().row_count() > 0
            })?;
            settle();
        }
        "routine" => {
            open_server(ui, PG, "bench", "")?;
            new_query_on(ui, PG)?;
            run_to_end(
                ui,
                "CREATE OR REPLACE FUNCTION shots_order_total(qty integer, unit_price numeric, tax_rate numeric DEFAULT 0.2)\n\
                 RETURNS numeric LANGUAGE sql IMMUTABLE AS $$\n  SELECT round(qty * unit_price * (1 + tax_rate), 2)\n$$;",
                true,
            )?;
            refresh_nav(ui);
            let c = conn_row(ui, PG).ok_or("no connection row")?;
            // Down to the function: schema, then its routines group (kind 6), then the routine (7).
            for label in ["public", "bench"] {
                if nav_row_after(ui, c, label).is_some() {
                    expand_after(ui, c, label)?;
                }
            }
            let nav = ui.global::<NavState>();
            wait("the routines group", || kind_after(ui, c, 6).is_some())
                .map_err(|e| format!("{e}; the sidebar: {}", nav_labels(ui)))?;
            let group = kind_after(ui, c, 6).unwrap();
            if !nav.get_rows().row_data(group).is_some_and(|r| r.expanded) {
                nav.invoke_row_toggled(group as i32);
            }
            wait("the routine", || kind_after(ui, c, 7).is_some())
                .map_err(|e| format!("{e}; the sidebar: {}", nav_labels(ui)))?;
            nav.invoke_row_clicked(kind_after(ui, c, 7).unwrap() as i32);
            settle();
            let s = ui.global::<StructureState>();
            wait("the routine's sections", || {
                s.get_sections().row_count() > 0
            })?;
            settle();
        }
        "about" => ui.invoke_show_about(),
        other if other.starts_with("settings-") => {
            let pane = match other {
                "settings-general" => 0,
                "settings-connections" => 1,
                "settings-grid" => 2,
                "settings-editor" => 3,
                "settings-sidebar" => 4,
                "settings-mcp" => 5,
                _ => return Err(format!("unknown pane in {other}")),
            };
            ui.invoke_show_settings();
            settle();
            let window = started.shell.settings_window.borrow();
            let w = window.as_ref().ok_or("the Settings window was not built")?;
            w.set_pane(pane);
            w.global::<crate::app::Theme>()
                .set_appearance(if dark { 2 } else { 1 });
        }
        other => return Err(format!("no such scenario {other:?}")),
    }
    Ok(())
}

/// One line saying what state the window reached, printed next to the PNG's name so a run's log
/// shows (without looking at the image) that the grid has rows, the editor has text, and so on.
pub fn describe(ui: &AppWindow) -> String {
    let c = ui.global::<ContentState>();
    let q = ui.global::<QueryUi>();
    let e = ui.global::<EditUi>();
    let v = ui.global::<ViewUi>();
    let cols: Vec<String> = c.get_columns().iter().map(|x| x.name.to_string()).collect();
    format!(
        "empty={} form={} nav-rows={} grid-rows={} grid-cols={:?} sel=({},{}) filter-rows={} edits={:?} preview={} query-rows-footer={:?} outcomes={} plan-rows={} history-rows={} pane={}/{} status={:?}",
        ui.get_show_empty(),
        ui.get_show_form(),
        ui.global::<NavState>().get_rows().row_count(),
        c.get_rows().row_count(),
        cols,
        c.get_sel_row(),
        c.get_sel_col(),
        c.get_filter_rows().row_count(),
        e.get_summary().to_string(),
        e.get_preview_open(),
        q.get_footer().to_string(),
        q.get_outcomes().row_count(),
        q.get_plan_rows().row_count(),
        q.get_hist_rows().row_count(),
        v.get_pane_open(),
        v.get_pane_mode(),
        ui.get_status_left().to_string() + " | " + ui.get_status_right().as_str(),
    )
}
