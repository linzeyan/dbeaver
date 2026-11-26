//! Headless UI test harness. DECISION (Verification V2 spike) — read before adding a flow.
//!
//! What this drives: the real `AppWindow` with every callback wired (`app::start_with_vault`),
//! under Slint's testing backend (`i-slint-backend-testing`, `init_integration_test_with_system_time`).
//! No display and no winit. Elements are found by accessible label / role through
//! `ElementHandle`; they are *acted on* the way an assistive technology would:
//!   * click a button / row / cell  -> `invoke_accessible_default_action()` (every clickable
//!     TouchArea in the .slint files declares `accessible-action-default`; where one did not,
//!     the file was changed — that is an accessibility fix, not test noise);
//!   * type into a field            -> `set_accessible_value()` (a std `LineEdit`'s text; fires
//!     `edited`, like typing does) — and key shortcuts / Return / Escape through
//!     `window().dispatch_event(KeyPressed)` to whatever has focus, as winit would deliver them;
//!   * close the window             -> `WindowEvent::CloseRequested`, which reaches the handler the
//!     app registered with `on_close_requested`;
//!   * read what the user sees      -> `accessible_label()` / `accessible_value()` of the same
//!     elements (cells carry their displayed text as value, the status bar its text as label).
//!
//! What it cannot drive: native things — the OS file picker (`rfd`), the menu bar and context
//! menus (`ContextMenuArea` items are not in the accessibility tree: use the toolbar buttons or
//! keys instead), the real Keychain (a `MemVault` is injected), real pointer hit-testing of
//! overlapping popups (we invoke the element's own action instead of clicking at its pixel), and
//! `session_ui::install_backend` (the macOS app delegate, only used by `run`). Pixel output is
//! not checked here (that is `--screenshot`).
//!
//! Process model: the platform can be set once per process and every Slint object lives on the
//! thread that made it, so each `tests/ui_*.rs` file holds exactly ONE `#[test]` and cargo runs
//! the files as separate processes, in parallel. That also isolates `XDG_CONFIG_HOME`
//! (process-global): each file points it at its own temp dir in `Harness::init` before the app
//! reads any path. Nothing here touches the real `~/.config/dbclient`.
//!
//! Async work: `dbengine::runtime()` tasks post back with `slint::invoke_from_event_loop`, so
//! results only appear while the event loop runs. `pump_until(what, cond)` runs the testing
//! backend's loop in 20 ms slices (a one-shot `Timer` that calls `quit_event_loop`) and
//! re-checks `cond` between slices, panicking with `what` after `TIMEOUT`.
#![allow(dead_code)]

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use dbclient_desktop::Args;
use dbclient_desktop::app::{AppWindow, Started, start_with_vault};
use dbclient_desktop::store::secrets::Vault;
use i_slint_backend_testing::ElementHandle;
use slint::platform::{Key, WindowEvent};
use slint::{ComponentHandle, Timer, TimerMode};
use uuid::Uuid;

pub const TIMEOUT: Duration = Duration::from_secs(20);

/// An in-memory credential store shared across "restarts" of the app object.
#[derive(Clone, Default)]
pub struct MemVault(pub Rc<RefCell<HashMap<String, String>>>);

impl Vault for MemVault {
    fn password(&self, id: &Uuid) -> Option<String> {
        self.0.borrow().get(&id.to_string()).cloned()
    }
    fn set_password(&self, id: &Uuid, secret: &str) -> Result<(), String> {
        let mut m = self.0.borrow_mut();
        if secret.is_empty() {
            m.remove(&id.to_string());
        } else {
            m.insert(id.to_string(), secret.to_owned());
        }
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
        self.0.borrow_mut().remove(&format!("{id}/ssh"));
    }
}

pub struct Harness {
    pub dir: tempfile::TempDir,
    pub vault: MemVault,
}

impl Harness {
    /// Call first in the file's only test: config dir, then the testing backend.
    pub fn init() -> Harness {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        std::fs::create_dir_all(&config).unwrap();
        // SAFETY: first statement of a single-test process; no other thread exists yet.
        unsafe {
            std::env::set_var("XDG_CONFIG_HOME", &config);
        }
        i_slint_backend_testing::init_integration_test_with_system_time();
        Harness {
            dir,
            vault: MemVault::default(),
        }
    }

    pub fn config_dir(&self) -> PathBuf {
        self.dir.path().join("config")
    }

    /// Builds the real window (all callbacks wired) and shows it at 1400x900.
    pub fn build(&self) -> Started {
        let args = Args::default();
        let started = start_with_vault(&args, Box::new(self.vault.clone())).expect("window");
        started.ui.show().unwrap();
        started
            .ui
            .window()
            .set_size(slint::PhysicalSize::new(1400, 900));
        started
    }

    /// A SQLite file with `items(id INTEGER PRIMARY KEY, name TEXT, qty INTEGER)`, rows
    /// (1,'apple',5) (2,'banana',3) (3,'cherry',8) (4,'date',3) (5,'elder',1).
    pub fn fixture_db(&self) -> PathBuf {
        let path = self.dir.path().join("fixture.db");
        let c = rusqlite::Connection::open(&path).unwrap();
        c.execute_batch(
            "CREATE TABLE items(id INTEGER PRIMARY KEY, name TEXT, qty INTEGER);
             INSERT INTO items VALUES (1,'apple',5),(2,'banana',3),(3,'cherry',8),(4,'date',3),(5,'elder',1);",
        )
        .unwrap();
        path
    }
}

// ---- driving ------------------------------------------------------------------------------

/// Runs the event loop until `cond` holds. Panics with `what` after [`TIMEOUT`].
pub fn pump_until(what: &str, cond: impl FnMut() -> bool) {
    pump_until_with(&|| what.to_owned(), cond)
}

/// [`pump_until`] with a failure message built only when it is needed.
pub fn pump_until_with(what: &dyn Fn() -> String, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if cond() {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for: {}",
            what()
        );
        let t = Timer::default();
        t.start(TimerMode::SingleShot, Duration::from_millis(20), || {
            let _ = slint::quit_event_loop();
        });
        slint::run_event_loop().unwrap();
    }
}

/// Lets queued work (callbacks' follow-ups) run for a moment without waiting for anything.
pub fn settle() {
    let t = Timer::default();
    t.start(TimerMode::SingleShot, Duration::from_millis(30), || {
        let _ = slint::quit_event_loop();
    });
    slint::run_event_loop().unwrap();
}

/// Elements the user could see: a zero-sized element (a hidden branch) does not count.
fn shown(e: &ElementHandle) -> bool {
    let s = e.size();
    s.width > 0.0 && s.height > 0.0 && e.computed_opacity() > 0.0
}

pub fn all(ui: &AppWindow, label: &str) -> Vec<ElementHandle> {
    ElementHandle::find_by_accessible_label(ui, label)
        .filter(shown)
        .collect()
}

/// The element a user would act on: a control (button, field, row...) in preference to the plain
/// `Text` that happens to carry the same words (a form's caption, a button's caption).
pub fn find(ui: &AppWindow, label: &str) -> Option<ElementHandle> {
    let mut found = all(ui, label);
    let at = found
        .iter()
        .position(|e| e.accessible_role() != Some(i_slint_backend_testing::AccessibleRole::Text))
        .unwrap_or(0);
    if found.is_empty() {
        None
    } else {
        Some(found.swap_remove(at))
    }
}

/// The plain text elements with this label (status lines, captions).
pub fn texts(ui: &AppWindow, label: &str) -> Vec<ElementHandle> {
    all(ui, label)
        .into_iter()
        .filter(|e| e.accessible_role() == Some(i_slint_backend_testing::AccessibleRole::Text))
        .collect()
}

pub fn get(ui: &AppWindow, label: &str) -> ElementHandle {
    find(ui, label).unwrap_or_else(|| {
        panic!(
            "no visible element labelled {label:?}; labels on screen: {:?}",
            labels(ui)
        )
    })
}

/// Every non-empty accessible label currently shown, for failure messages.
pub fn labels(ui: &AppWindow) -> Vec<String> {
    let mut out: Vec<String> = i_slint_backend_testing::ElementQuery::from_root(ui)
        .match_descendants()
        .match_predicate(|e| e.accessible_label().is_some_and(|l| !l.is_empty()))
        .find_all()
        .into_iter()
        .filter(shown)
        .filter_map(|e| e.accessible_label().map(|l| l.to_string()))
        .collect();
    let mut seen = std::collections::HashSet::new();
    out.retain(|l| seen.insert(l.clone()));
    out.retain(|l| !matches!(l.as_str(), "File" | "View" | "Database" | "Edit" | "Query"));
    out
}

pub fn click(ui: &AppWindow, label: &str) {
    get(ui, label).invoke_accessible_default_action();
    settle();
}

pub fn type_into(ui: &AppWindow, label: &str, text: &str) {
    get(ui, label).set_accessible_value(text);
    settle();
}

pub fn value(ui: &AppWindow, label: &str) -> String {
    get(ui, label)
        .accessible_value()
        .map(|v| v.to_string())
        .unwrap_or_default()
}

/// Delivers a key to whatever has focus, as the windowing system would.
pub fn press(ui: &AppWindow, key: Key) {
    let text: slint::SharedString = key.into();
    ui.window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    ui.window()
        .dispatch_event(WindowEvent::KeyReleased { text });
    settle();
}

pub fn exists(path: &Path) -> bool {
    path.exists()
}

/// Picks `item` in a `ComboBox`: a click opens its popup (and gives it the focus), Down moves the
/// selection as it does for a user at the keyboard, Return closes the popup. A std ComboBox has no
/// "set value" accessibility action, so this is the way in.
pub fn choose(ui: &AppWindow, label: &str, item: &str) {
    for _ in 0..80 {
        if value(ui, label) == item {
            break;
        }
        // Some pickers rebuild after each selection (the filter bar's), which closes the popup:
        // open it again whenever it is not open, as the user would.
        if get(ui, label).accessible_expanded() != Some(true) {
            pointer_click(ui, &get(ui, label));
        }
        press(ui, Key::DownArrow);
    }
    assert_eq!(value(ui, label), item, "no such entry in {label:?}");
    if get(ui, label).accessible_expanded() == Some(true) {
        press(ui, Key::Return);
    }
}

/// A real pointer press + release at the element's centre, through the window (the element's
/// own `mock_single_click` advances mock time, which a system-time backend cannot take).
pub fn pointer_click(ui: &AppWindow, e: &ElementHandle) {
    let (p, s) = (e.absolute_position(), e.size());
    let position = slint::LogicalPosition::new(p.x + s.width / 2.0, p.y + s.height / 2.0);
    let button = slint::platform::PointerEventButton::Left;
    ui.window()
        .dispatch_event(WindowEvent::PointerPressed { position, button });
    ui.window()
        .dispatch_event(WindowEvent::PointerReleased { position, button });
    settle();
}

/// A right-click at the element's centre (opens a `ContextMenuArea`).
pub fn right_click(ui: &AppWindow, e: &ElementHandle) {
    let (p, s) = (e.absolute_position(), e.size());
    let position = slint::LogicalPosition::new(p.x + s.width / 2.0, p.y + s.height / 2.0);
    let button = slint::platform::PointerEventButton::Right;
    ui.window()
        .dispatch_event(WindowEvent::PointerPressed { position, button });
    ui.window()
        .dispatch_event(WindowEvent::PointerReleased { position, button });
    settle();
}

// ---- the main flows' shared steps ---------------------------------------------------------------

/// How many controls (rows, buttons; not plain captions) carry `label`.
pub fn count(ui: &AppWindow, label: &str) -> usize {
    all(ui, label)
        .iter()
        .filter(|e| e.accessible_role() != Some(i_slint_backend_testing::AccessibleRole::Text))
        .count()
}

/// Opens a blank connection form unless one is showing (L2b-2: the window starts on the empty
/// state, and a connect turns the form's tab into a Query tab, so a form is always one click away
/// and never already there on a second connection).
pub fn open_new_form(ui: &AppWindow) {
    if find(ui, "Kind").is_none() {
        click(ui, "New Connection");
    }
    pump_until("the connection form", || find(ui, "Kind").is_some());
}

/// How many connection rows of the sidebar have a session open, and how many tree rows
/// (databases, schemas, objects) are listed under them.
pub fn sidebar_counts(ui: &AppWindow) -> (usize, usize) {
    use slint::Model;
    let rows = ui.global::<dbclient_desktop::app::NavState>().get_rows();
    let connected = rows.iter().filter(|r| r.kind == 21 && r.connected).count();
    let tree = rows.iter().filter(|r| r.kind < 20).count();
    (connected, tree)
}

/// Quick connect to a SQLite file: a blank form, Kind, Path, Connect. Waits for the sidebar to
/// list the new connection's schema (`main`) — one more than before, for a second connection.
pub fn quick_connect_sqlite(ui: &AppWindow, path: &Path) {
    open_new_form(ui);
    let before = count(ui, "main");
    choose(ui, "Kind", "SQLite");
    type_into(ui, "Path", path.to_str().unwrap());
    click(ui, "Connect");
    pump_until(
        "the sidebar to list the schema `main` of the new connection",
        || count(ui, "main") > before,
    );
}

/// Clicks the last control labelled `label`: with two connections open, the sidebar lists a
/// `main` per connection, and the one just connected is the newest (listed after the older).
pub fn click_last(ui: &AppWindow, label: &str) {
    let e = all(ui, label)
        .into_iter()
        .rfind(|e| e.accessible_role() != Some(i_slint_backend_testing::AccessibleRole::Text))
        .unwrap_or_else(|| panic!("no control labelled {label:?}; {:?}", labels(ui)));
    e.invoke_accessible_default_action();
    settle();
}

/// The index of the sidebar row (connection, folder or tree row) labelled `label`.
pub fn side_row(ui: &AppWindow, label: &str) -> i32 {
    use slint::Model;
    let rows = ui.global::<dbclient_desktop::app::NavState>().get_rows();
    rows.iter()
        .position(|r| r.label == label && r.kind < 22)
        .unwrap_or_else(|| panic!("no sidebar row {label:?}; labels {:?}", labels(ui))) as i32
}

/// A connection row's context-menu item ("connect", "disconnect", "edit", "new-query", "delete"):
/// the native menu is out of reach, so this invokes what its items call.
pub fn conn_action(ui: &AppWindow, connection: &str, action: &str) {
    ui.global::<dbclient_desktop::app::NavState>()
        .invoke_conn_action(side_row(ui, connection), action.into());
    settle();
}

/// Whether a connection row labelled `label` is in the sidebar (the strip's tab of the same name
/// does not count, unlike `listed`).
pub fn in_sidebar(ui: &AppWindow, label: &str) -> bool {
    use slint::Model;
    ui.global::<dbclient_desktop::app::NavState>()
        .get_rows()
        .iter()
        .any(|r| r.label == label && r.kind == 21)
}

/// The sidebar's Drop for the selected object (the header has no button for it; the row's own
/// context menu is out of reach, so this invokes what both call).
pub fn drop_selected(ui: &AppWindow) {
    ui.global::<dbclient_desktop::app::NavState>()
        .invoke_drop_selected();
    settle();
}

/// Clicks the strip's tab titled `title` (a connection's row may carry the same words).
pub fn click_tab(ui: &AppWindow, title: &str) {
    let tab = all(ui, title)
        .into_iter()
        .find(|e| e.accessible_role() == Some(i_slint_backend_testing::AccessibleRole::Tab))
        .unwrap_or_else(|| panic!("no tab {title:?}; tabs {:?}", tab_titles(ui)));
    tab.invoke_accessible_default_action();
    settle();
}

/// Whether the toolbar's Save control exists and can be pressed: there are staged changes. (The
/// Content toolbar's pair is always there, so "none staged" is "disabled", not "absent".)
pub fn can_save_staged(ui: &AppWindow) -> bool {
    find(ui, "Save the changes").is_some_and(|e| e.accessible_enabled() == Some(true))
}

/// Waits until the Query tab's statement has ended: Run is back in place of Stop. The grid shows
/// its rows a moment before that, and the target pickers stay disabled until then.
pub fn wait_idle(ui: &AppWindow) {
    pump_until("the Query tab to be idle (Run, not Stop)", || {
        find(ui, "Stop").is_none() && find(ui, "Run").is_some()
    });
}

/// The title of the Query tab a connect leaves behind: `Query 1 · <connection>` (L2b: connecting a
/// Form tab turns it into the first Query tab of the connection).
pub fn query_tab(connection: &str) -> String {
    format!("Query 1 · {connection}")
}

/// Whether a control (not just a caption that happens to say the same) carries `label`.
pub fn listed(ui: &AppWindow, label: &str) -> bool {
    all(ui, label)
        .iter()
        .any(|e| e.accessible_role() != Some(i_slint_backend_testing::AccessibleRole::Text))
}

/// Expands `main`, opens `table` (a click on its row opens or focuses its Object tab, on Content for
/// a relation) and waits for the first row.
pub fn open_content(ui: &AppWindow, table: &str, first_cell: &str) {
    if find(ui, table).is_none() {
        click(ui, "main");
    }
    pump_until("the table in the navigator", || find(ui, table).is_some());
    click(ui, table);
    click(ui, "Content");
    pump_until("the first grid row", || find(ui, first_cell).is_some());
    settle();
}

/// Opens `object` on its Structure view: its Object tab, then the Structure half of the toggle.
pub fn open_structure(ui: &AppWindow, object: &str) {
    if find(ui, object).is_none() {
        click(ui, "main");
    }
    pump_until("the object in the navigator", || find(ui, object).is_some());
    click(ui, object);
    click(ui, "Structure");
}

/// The tabs in the strip, left to right, by title.
pub fn tab_titles(ui: &AppWindow) -> Vec<String> {
    let mut tabs: Vec<_> = i_slint_backend_testing::ElementQuery::from_root(ui)
        .match_descendants()
        .match_accessible_role(i_slint_backend_testing::AccessibleRole::Tab)
        .find_all()
        .into_iter()
        .filter(shown)
        .filter(|e| e.accessible_checkable() != Some(true))
        .map(|e| {
            (
                e.absolute_position().x,
                e.accessible_label().unwrap_or_default().to_string(),
            )
        })
        .collect();
    tabs.sort_by(|a, b| a.0.total_cmp(&b.0));
    // The tree reports an element once per path to it: one entry per place on screen.
    tabs.dedup_by(|a, b| a.0 == b.0);
    tabs.into_iter().map(|(_, l)| l).collect()
}

/// The grid as the user reads it: `(row number from 1, column) -> text`, from the cells'
/// accessible labels (`<column> row <n>`) and values.
pub fn grid(ui: &AppWindow) -> std::collections::BTreeMap<(usize, String), String> {
    let mut out = std::collections::BTreeMap::new();
    for e in i_slint_backend_testing::ElementQuery::from_root(ui)
        .match_descendants()
        .match_accessible_role(i_slint_backend_testing::AccessibleRole::Button)
        .match_predicate(|e| e.accessible_label().is_some_and(|l| l.contains(" row ")))
        .find_all()
    {
        let label = e.accessible_label().unwrap().to_string();
        let (col, n) = label.rsplit_once(" row ").unwrap();
        if let Ok(n) = n.parse::<usize>() {
            out.insert(
                (n, col.to_owned()),
                e.accessible_value()
                    .map(|v| v.to_string())
                    .unwrap_or_default(),
            );
        }
    }
    out
}

pub fn cell(ui: &AppWindow, row: usize, col: &str) -> Option<String> {
    grid(ui).get(&(row, col.to_owned())).cloned()
}

/// How many data rows the grid shows (rows 1..n with a cell in them).
pub fn row_count(ui: &AppWindow) -> usize {
    grid(ui)
        .keys()
        .map(|(n, _)| *n)
        .collect::<std::collections::BTreeSet<_>>()
        .len()
}

/// A column's values from the first row down, in display order.
pub fn column(ui: &AppWindow, col: &str) -> Vec<String> {
    grid(ui)
        .into_iter()
        .filter(|((_, c), _)| c == col)
        .map(|(_, v)| v)
        .collect()
}

/// Text of the status bar's right/left readout that mentions rows ("… │ 5 rows · 4 ms").
pub fn status(ui: &AppWindow) -> String {
    labels(ui)
        .into_iter()
        .find(|l| l.contains(" rows ·") || l.contains(" row ·") || l.contains("No rows"))
        .unwrap_or_default()
}

/// The Content footer's counts: `37 rows · 4 ms` when the page is the whole table, otherwise the
/// rows the page holds (`Rows 51–100 · 4 ms`).
pub fn page_counts(ui: &AppWindow) -> String {
    labels(ui)
        .into_iter()
        .find(|l| {
            (l.starts_with("Rows ") && l.contains(" · "))
                || l.contains(" rows ·")
                || l.contains(" row ·")
        })
        .unwrap_or_default()
}

/// Waits for the footer to say the grid holds these rows (`"Rows 51–100"`, `"37 rows"`).
pub fn wait_page(ui: &AppWindow, counts: &str) {
    let want = format!("{counts} · ");
    pump_until_with(
        &|| format!("the footer to say {counts:?}; labels {:?}", labels(ui)),
        || page_counts(ui).starts_with(&want),
    );
    settle();
}

/// Whether a pager control (or any button) can be pressed.
pub fn enabled(ui: &AppWindow, label: &str) -> bool {
    get(ui, label).accessible_enabled() == Some(true)
}

/// Waits for the grid to hold exactly `n` rows and the load to be finished.
pub fn wait_rows(ui: &AppWindow, n: usize) {
    let why = || {
        format!(
            "the grid to show {n} rows (status {:?}, labels {:?})",
            status(ui),
            labels(ui)
        )
    };
    pump_until_with(&why, || {
        row_count(ui) == n
            && status(ui).contains(&format!("{n} row"))
            && !status(ui).contains("loading")
    });
}

/// Focuses a text field with a pointer click and presses Return in it (`accepted`).
pub fn submit(ui: &AppWindow, label: &str) {
    pointer_click(ui, &get(ui, label));
    press(ui, Key::Return);
}

/// The staged mark of a grid cell as the user would hear it ("edited", "new row", "deleted", "").
pub fn mark(ui: &AppWindow, row: usize, col: &str) -> String {
    get(ui, &format!("{col} row {row}"))
        .accessible_description()
        .map(|d| d.to_string())
        .unwrap_or_default()
}

/// Selects a cell, presses Return to open the inline editor, types, and commits with Return.
pub fn edit_cell(ui: &AppWindow, row: usize, col: &str, text: &str) {
    click(ui, &format!("{col} row {row}"));
    press(ui, Key::Return);
    type_into(ui, "Cell value", text);
    press(ui, Key::Return);
    assert!(
        find(ui, "Cell value").is_none(),
        "the inline editor should have closed"
    );
}

/// The grid cell's context menu, in order (separators left out: keyboard navigation skips them).
const CELL_MENU: [&str; 11] = [
    "Edit Cell",
    "Set NULL",
    "Add Row",
    "Duplicate Row",
    "Delete Row",
    "Restore Row",
    "Copy Value",
    "Copy Row as CSV",
    "Copy Row as TSV",
    "Copy Row as INSERT",
    "Filter by This Value",
];

/// Opens the cell's context menu (right-click) and runs an item the way a keyboard user does:
/// Down to the entry, Return. (A popup's elements report positions relative to the popup, so
/// clicking them by coordinates would miss; the entries are also plain text with no default
/// action.) The entry must be on screen, which also proves the menu opened.
pub fn context_item(ui: &AppWindow, row: usize, col: &str, item: &str) {
    right_click(ui, &get(ui, &format!("{col} row {row}")));
    assert!(
        find(ui, item).is_some(),
        "the context menu did not offer {item:?}"
    );
    let at = CELL_MENU.iter().position(|i| *i == item).unwrap();
    for _ in 0..=at {
        press(ui, Key::DownArrow);
    }
    press(ui, Key::Return);
}

/// A chord as winit would deliver it: modifier keys down, the key, then everything released.
/// (Slint tracks the modifier state from the modifier keys' own events.)
pub fn chord(ui: &AppWindow, mods: &[Key], key: &str) {
    for m in mods {
        let text: slint::SharedString = (*m).into();
        ui.window().dispatch_event(WindowEvent::KeyPressed { text });
    }
    let text: slint::SharedString = key.into();
    ui.window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    ui.window()
        .dispatch_event(WindowEvent::KeyReleased { text });
    for m in mods.iter().rev() {
        let text: slint::SharedString = (*m).into();
        ui.window()
            .dispatch_event(WindowEvent::KeyReleased { text });
    }
    settle();
}

/// Quick connect to a server kind through the form: Kind, Host, Port, Database, User, Password.
/// Waits for the navigator to show `expect` (a schema / database name).
pub fn quick_connect_server(
    ui: &AppWindow,
    kind: &str,
    port: u16,
    database: &str,
    user: &str,
    password: &str,
    expect: &str,
) {
    open_new_form(ui);
    let before = count(ui, expect);
    choose(ui, "Kind", kind);
    type_into(ui, "Host", "127.0.0.1");
    type_into(ui, "Port", &port.to_string());
    if !database.is_empty() {
        type_into(ui, "Database", database);
    }
    type_into(ui, "User", user);
    type_into(ui, "Password", password);
    click(ui, "Connect");
    pump_until_with(
        &|| format!("the sidebar to list {expect:?}; labels {:?}", labels(ui)),
        || count(ui, expect) > before,
    );
}

/// Runs `sql` in a fresh external client inside the server's container; returns stdout.
pub fn docker_exec(container: &str, args: &[&str]) -> String {
    let out = std::process::Command::new("docker")
        .arg("exec")
        .arg(container)
        .args(args)
        .output()
        .expect("docker");
    assert!(
        out.status.success(),
        "docker exec {container} {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// Opens Database ▸ Server Processes… (the menu item has no shortcut and the native menu is out
/// of reach, so this invokes the same `ProcessesUi.show` the item does) and returns the labels
/// of its rows once they are listed.
pub fn open_processes(ui: &AppWindow) -> Vec<String> {
    use slint::ComponentHandle;
    let g = ui.global::<dbclient_desktop::app::ProcessesUi>();
    assert!(
        g.get_can_open(),
        "Server Processes… is disabled for this connection"
    );
    g.invoke_show();
    pump_until_with(
        &|| format!("the processes sheet to list rows; labels {:?}", labels(ui)),
        || g.get_open() && !g.get_busy() && g.get_rows().row_count() > 0,
    );
    use slint::Model;
    g.get_rows()
        .iter()
        .map(|r| format!("{}\t{}", r.id, r.statement))
        .collect()
}

/// V3 item 5, shared by the PostgreSQL and MySQL files: the "this connection" mark is on exactly
/// one row, and that row is the id the app's own session reports for itself (`own_id_sql`), a
/// session that also appears in the server's own process list.
pub fn check_processes_mark(ui: &AppWindow, own_id_sql: &str) {
    show_query(ui);
    type_into(ui, "SQL editor", own_id_sql);
    click(ui, "Run");
    pump_until("the id result", || {
        find(ui, "Row 1").is_some() || !grid(ui).is_empty()
    });
    let own = grid(ui).values().next().cloned().expect("the id cell");
    let rows = open_processes(ui);
    let marked: Vec<&String> = rows
        .iter()
        .filter(|r| r.contains("this connection"))
        .collect();
    assert_eq!(
        marked.len(),
        1,
        "exactly one row must carry the mark; rows: {rows:?}"
    );
    let id = marked[0].split('\t').next().unwrap();
    assert_eq!(
        id, own,
        "the mark is on {id}, the app's own session is {own}; rows: {rows:?}"
    );
}

/// Connects the quick-connect form to a message broker (`host` is the Host field, or Kafka's
/// "Bootstrap servers") and waits for the broker pane (its Subscribe button).
pub fn connect_broker(ui: &AppWindow, kind: &str, host: &str, port: Option<u16>) {
    open_new_form(ui);
    choose(ui, "Kind", kind);
    match port {
        Some(p) => {
            type_into(ui, "Host", host);
            type_into(ui, "Port", &p.to_string());
        }
        None => type_into(ui, "Bootstrap servers", host),
    }
    click(ui, "Connect");
    // A kind with no password in the form asks for one for this attempt ("empty for none"): answer
    // it empty with the dialog's own Connect button (the last "Connect" in the tree is on top).
    settle();
    if labels(ui)
        .iter()
        .any(|l| l.starts_with("Enter the password for"))
    {
        all(ui, "Connect")
            .last()
            .expect("the dialog's Connect")
            .invoke_accessible_default_action();
        settle();
    }
    pump_until_with(
        &|| format!("the broker pane; labels {:?}", labels(ui)),
        || find(ui, "Subscribe").is_some(),
    );
}

/// Number of ESTABLISHED TCP connections this process holds to 127.0.0.1:`port` (a closed tab
/// must leave none).
pub fn connections_to(port: u16) -> usize {
    let out = std::process::Command::new("lsof")
        .args(["-nP", "-a", "-p", &std::process::id().to_string()])
        .arg(format!("-iTCP@127.0.0.1:{port}"))
        .arg("-sTCP:ESTABLISHED")
        .output()
        .expect("lsof");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| l.contains("ESTABLISHED"))
        .count()
}

/// Subscribes in the broker pane to `pattern`, publishes `payload` to `topic` from the pane's
/// Publish panel, and waits for the message to appear in the table (a row labelled with the
/// topic and a preview holding the payload). Returns that row's label.
pub fn subscribe_publish_see(ui: &AppWindow, pattern: &str, topic: &str, payload: &str) -> String {
    type_into(ui, "Subscribe pattern", pattern);
    click(ui, "Subscribe");
    pump_until_with(
        &|| format!("the subscription chip; labels {:?}", labels(ui)),
        || find(ui, &format!("Unsubscribe {pattern}")).is_some(),
    );
    if find(ui, "Publish topic").is_none() {
        // The header has no default action (only expand/collapse): a real click.
        pointer_click(ui, &get(ui, "Publish panel"));
    }
    type_into(ui, "Publish topic", topic);
    type_into(ui, "Publish payload", payload);
    // Kafka: give the consumer a moment to be assigned partitions before the record exists
    // only matters for "Latest"; the caller picks the start mode.
    click(ui, "Publish");
    let mut row = String::new();
    pump_until_with(
        &|| format!("the message {payload:?} to appear; labels {:?}", labels(ui)),
        || match labels(ui)
            .into_iter()
            .find(|l| l.contains(payload) && l.starts_with(topic))
        {
            Some(l) => {
                row = l;
                true
            }
            None => false,
        },
    );
    row
}

// ---- SQL servers (V5): one flow, run against MySQL and SQL Server -------------------------------

/// What differs between the SQL servers the V5 flow is run against.
pub struct SqlServer<'a> {
    pub kind: &'a str,
    pub port: u16,
    pub database: &'a str,
    pub user: &'a str,
    pub password: &'a str,
    /// Navigator rows to click, outermost first, to reach the tables (database, schema ...).
    pub path: &'a [&'a str],
    /// Runs SQL in a fresh client inside the container; returns stdout (tab separated, no header).
    pub external: &'a dyn Fn(&str) -> String,
    /// Statements that (re)create `v5_items` with the five fixture rows and the index `v5_items_qty`.
    pub setup: &'a [&'a str],
    /// A substring of the server's own message for `SELECT * FROM v5_nope`.
    pub missing_table: &'a str,
    /// The server blocks a reader on another session's uncommitted write (SQL Server's default
    /// READ COMMITTED), so the "invisible outside" check cannot be made while it is open.
    pub readers_block: bool,
    /// Pick SSL mode Require (encrypt, do not verify) before connecting.
    pub trust_certificate: bool,
}

pub const V5_ROWS: &str = "1\tapple\t5\n2\tbanana\t3\n3\tcherry\t8\n4\tdate\t3\n5\telder\t1";

impl SqlServer<'_> {
    pub fn items(&self) -> String {
        (self.external)("SELECT id, name, qty FROM v5_items ORDER BY id")
            .replace('\r', "")
            .trim()
            .to_owned()
    }

    pub fn reset(&self) {
        for s in self.setup {
            (self.external)(s);
        }
        assert_eq!(self.items(), V5_ROWS, "fixture table");
    }

    /// Quick connect with the given safety flags, then walk the navigator to the fixture table.
    pub fn connect(&self, ui: &AppWindow, read_only: bool, production: bool) {
        open_new_form(ui);
        if read_only || production {
            tall_window(ui);
            choose(ui, "Kind", self.kind);
        }
        if read_only {
            click(ui, "Read-only");
        }
        if production {
            click(ui, "Production");
        }
        if self.trust_certificate {
            // A development server's self-signed certificate: the Mode picker is the only way in.
            choose(ui, "Kind", self.kind);
            choose(ui, "Mode", "Require");
        }
        quick_connect_server(
            ui,
            self.kind,
            self.port,
            self.database,
            self.user,
            self.password,
            self.path[0],
        );
    }

    pub fn open_table(&self, ui: &AppWindow) {
        for (i, step) in self.path.iter().enumerate() {
            if find(ui, "v5_items").is_some() {
                break;
            }
            let next = self.path.get(i + 1).copied().unwrap_or("v5_items");
            // A level the app opened on its own (the database it connected to) is already
            // showing what is under it: clicking again would fold it.
            if find(ui, next).is_none() {
                click(ui, step);
            }
            pump_until_with(
                &|| format!("{next:?} after {step:?}; labels {:?}", labels(ui)),
                || find(ui, next).is_some(),
            );
        }
        click(ui, "v5_items");
        click(ui, "Content");
        pump_until_with(
            &|| format!("the first grid row; labels {:?}", labels(ui)),
            || find(ui, "name row 1").is_some(),
        );
        wait_rows(ui, 5);
    }
}

/// Runs `sql` in the Query tab with the toolbar button `button` ("Run" / "Run Script").
pub fn run_in_query_tab(ui: &AppWindow, sql: &str, button: &str) {
    show_query(ui);
    type_into(ui, "SQL editor", sql);
    click(ui, button);
}

/// View ▸ Query (⌘3): the Query tab in front, a new one unless one already is.
pub fn show_query(ui: &AppWindow) {
    if find(ui, "SQL editor").is_none() {
        chord(ui, &[Key::Control], "3");
    }
    pump_until("the SQL editor", || find(ui, "SQL editor").is_some());
}

/// L1 7a: the Structure tab prints a key column as "<name>  PK" in one cell. Asserts the column
/// is there with the badge. (A bare "<name>" label may legitimately remain: the key's own index
/// lists the column unbadged.)
pub fn assert_pk_column(ls: &[String], name: &str) {
    let badged = format!("{name}  PK");
    assert!(
        ls.iter().any(|l| l == &badged),
        "{name:?} should show the PK badge ({badged:?}); labels {ls:?}"
    );
}

/// The V5 flow for a SQL server: navigator → Content → filter → edit/add/delete → Save → re-read
/// externally → Query tab (SELECT, script with an error) → Structure → Manual Commit + Rollback.
pub fn sql_server_flow(ui: &AppWindow, srv: &SqlServer) {
    srv.connect(ui, false, false);
    srv.open_table(ui);
    assert_eq!(
        column(ui, "name"),
        ["apple", "banana", "cherry", "date", "elder"]
    );
    assert_eq!(column(ui, "qty"), ["5", "3", "8", "3", "1"]);

    // Filter rule: qty = 3.
    click(ui, "Add a condition");
    choose(ui, "Filter column", "qty");
    assert_eq!(value(ui, "Filter operator"), "=");
    type_into(ui, "Filter value", "3");
    submit(ui, "Filter value");
    wait_rows(ui, 2);
    assert_eq!(column(ui, "name"), ["banana", "date"]);
    click(ui, "Remove this condition");
    submit(ui, "Custom WHERE");
    wait_rows(ui, 5);

    // Edit, add, delete; nothing is written until Save.
    edit_cell(ui, 1, "name", "apricot");
    assert_eq!(mark(ui, 1, "name"), "edited");
    context_item(ui, 3, "name", "Add Row");
    assert_eq!(row_count(ui), 6);
    edit_cell(ui, 6, "id", "6");
    edit_cell(ui, 6, "name", "fig");
    edit_cell(ui, 6, "qty", "2");
    context_item(ui, 2, "name", "Delete Row");
    assert_eq!(mark(ui, 2, "name"), "deleted");
    assert_eq!(srv.items(), V5_ROWS, "staged edits are not written");
    click(ui, "Save the changes");
    click(ui, "Save");
    pump_until_with(
        &|| format!("the edit bar to go away; labels {:?}", labels(ui)),
        || !can_save_staged(ui),
    );
    wait_rows(ui, 5);
    assert_eq!(
        column(ui, "name"),
        ["apricot", "cherry", "date", "elder", "fig"]
    );
    assert_eq!(
        srv.items(),
        "1\tapricot\t5\n3\tcherry\t8\n4\tdate\t3\n5\telder\t1\n6\tfig\t2",
        "the server's own view after Save"
    );

    // Query tab: a SELECT.
    run_in_query_tab(
        ui,
        "SELECT name, qty FROM v5_items WHERE qty > 3 ORDER BY id",
        "Run",
    );
    pump_until_with(
        &|| format!("the result grid; labels {:?}", labels(ui)),
        || find(ui, "name row 2").is_some(),
    );
    assert_eq!(column(ui, "name"), ["apricot", "cherry"]);
    assert_eq!(column(ui, "qty"), ["5", "8"]);
    // A script whose second statement fails: the outcome row names the statement.
    type_into(
        ui,
        "SQL editor",
        "SELECT 1;\nSELECT * FROM v5_nope;\nSELECT 2;",
    );
    click(ui, "Run Script");
    pump_until_with(
        &|| format!("outcome lines; labels {:?}", labels(ui)),
        || labels(ui).iter().any(|l| l.starts_with("Statement 2:")),
    );
    let ls = labels(ui);
    assert!(
        ls.iter().any(|l| l.starts_with("Statement 1: 1 row")),
        "{ls:?}"
    );
    assert!(
        ls.iter()
            .any(|l| l.starts_with("Statement 2:") && l.contains(srv.missing_table)),
        "the server's message in the outcome row: {ls:?}"
    );
    assert!(!ls.iter().any(|l| l.starts_with("Statement 3")), "{ls:?}");
    assert!(
        ls.iter().any(|l| l.starts_with("statement 2 failed")),
        "{ls:?}"
    );

    // Structure: columns and the index (the table's own tab, then the toggle's other half).
    open_structure(ui, "v5_items");
    pump_until_with(&|| format!("structure; labels {:?}", labels(ui)), || {
        find(ui, "v5_items_qty").is_some()
    });
    let ls = labels(ui);
    assert_pk_column(&ls, "id");
    for c in ["name", "qty", "v5_items_qty"] {
        assert!(ls.iter().any(|l| l == c), "{c:?} missing from {ls:?}");
        assert!(
            !ls.iter().any(|l| l == &format!("{c}  PK")),
            "{c:?} must not carry the PK badge: {ls:?}"
        );
    }

    // Manual Commit: an UPDATE, then Rollback leaves the row unchanged.
    let before = srv.items();
    click(ui, "Manual Commit");
    run_in_query_tab(ui, "UPDATE v5_items SET qty = 99 WHERE id = 1", "Run");
    pump_until_with(
        &|| format!("a transaction open; labels {:?}", labels(ui)),
        || find(ui, "⚠ transaction open").is_some(),
    );
    if !srv.readers_block {
        assert_eq!(
            srv.items(),
            before,
            "an uncommitted UPDATE is invisible outside"
        );
    }
    click(ui, "Rollback");
    // (The Content tab then re-reads, and in manual-commit mode that read opens a transaction of
    // its own — by design, see `ops::browse` — so the mark may come back; the status line is the
    // evidence that the rollback ran.)
    pump_until_with(
        &|| format!("the rollback to finish; labels {:?}", labels(ui)),
        || find(ui, "Rolled back").is_some(),
    );
    assert_eq!(srv.items(), before, "after Rollback");
    type_into(ui, "SQL editor", "SELECT qty FROM v5_items WHERE id = 1");
    click(ui, "Run");
    pump_until_with(&|| format!("qty; labels {:?}", labels(ui)), || {
        cell(ui, 1, "qty").is_some()
    });
    assert_eq!(
        cell(ui, 1, "qty").as_deref(),
        Some("5"),
        "the app's own view after Rollback"
    );
}

fn mysql_external(sql: &str) -> String {
    docker_exec(
        "mysql-test",
        &["mysql", "-uroot", "-ptest", "-N", "-B", "test", "-e", sql],
    )
}

/// The MySQL container's `test` database with the V5 fixture table (`make db-up-mysql`).
pub fn mysql_fixture() -> SqlServer<'static> {
    SqlServer {
        kind: "MySQL",
        port: 53306,
        database: "test",
        user: "root",
        password: "test",
        path: &["test"],
        external: &mysql_external,
        setup: &[
            "DROP TABLE IF EXISTS v5_items",
            "CREATE TABLE v5_items(id INT PRIMARY KEY, name VARCHAR(50), qty INT, INDEX v5_items_qty (qty))",
            "INSERT INTO v5_items VALUES (1,'apple',5),(2,'banana',3),(3,'cherry',8),(4,'date',3),(5,'elder',1)",
        ],
        missing_table: "v5_nope",
        readers_block: false,
        trust_certificate: false,
    }
}

fn mssql_external(sql: &str) -> String {
    let db = if sql.contains("DB_ID") {
        "master"
    } else {
        "v5db"
    };
    docker_exec(
        "mssql-test",
        &[
            "/opt/mssql-tools18/bin/sqlcmd",
            "-S",
            "localhost",
            "-U",
            "sa",
            "-P",
            "Str0ng!Passw0rd",
            "-C",
            "-b",
            "-d",
            db,
            "-h",
            "-1",
            "-W",
            "-s",
            "\t",
            "-Q",
            &format!("SET NOCOUNT ON; {sql}"),
        ],
    )
}

/// The SQL Server container (`make db-up-mssql`): database `v5db`, schema `dbo`, the V5 table.
pub fn mssql_fixture() -> SqlServer<'static> {
    SqlServer {
        kind: "SQL Server",
        port: 51433,
        database: "v5db",
        user: "sa",
        password: "Str0ng!Passw0rd",
        path: &["v5db", "dbo"],
        external: &mssql_external,
        setup: &[
            "IF DB_ID('v5db') IS NULL CREATE DATABASE v5db",
            "DROP TABLE IF EXISTS dbo.v5_items",
            "CREATE TABLE dbo.v5_items(id INT PRIMARY KEY, name VARCHAR(50), qty INT)",
            "CREATE INDEX v5_items_qty ON dbo.v5_items(qty)",
            "INSERT INTO dbo.v5_items VALUES (1,'apple',5),(2,'banana',3),(3,'cherry',8),(4,'date',3),(5,'elder',1)",
        ],
        missing_table: "v5_nope",
        readers_block: true,
        trust_certificate: true,
    }
}

/// Quick connect to a server that needs no credentials (Redis, Elasticsearch, MongoDB without
/// auth): fills Host and Port, presses Connect, and answers the "Enter the password" prompt the
/// app puts up for a connection with none saved by pressing the prompt's own Connect.
pub fn connect_open_server(ui: &AppWindow, kind: &str, port: u16) {
    open_new_form(ui);
    let (connected, tree) = sidebar_counts(ui);
    choose(ui, "Kind", kind);
    type_into(ui, "Host", "127.0.0.1");
    type_into(ui, "Port", &port.to_string());
    click(ui, "Connect");
    settle();
    if labels(ui)
        .iter()
        .any(|l| l.starts_with("Enter the password for"))
    {
        all(ui, "Connect")
            .last()
            .unwrap()
            .invoke_accessible_default_action();
        settle();
    }
    // The Form tab is a Query tab now; the connection's row being open, with its tree listed
    // under it, is what says it is connected.
    pump_until_with(
        &|| format!("the sidebar tree; labels {:?}", labels(ui)),
        || {
            let (c, t) = sidebar_counts(ui);
            c > connected && t > tree
        },
    );
    settle();
}

/// The connection form's Safety checkboxes sit below the fold of the 900 px window, where the
/// form's scroll area leaves them out of the accessibility tree: give the window the room.
pub fn tall_window(ui: &AppWindow) {
    ui.window().set_size(slint::PhysicalSize::new(1400, 1500));
    settle();
}

// ---- V6: sheets ----
pub fn boxes(ui: &AppWindow, label: &str) -> Vec<ElementHandle> {
    all(ui, label)
        .into_iter()
        .filter(|e| e.accessible_checked().is_some())
        .collect()
}

pub fn set_check(ui: &AppWindow, label: &str, i: usize, want: bool) {
    let e = &boxes(ui, label)[i];
    if e.accessible_checked() != Some(want) {
        e.invoke_accessible_default_action();
        settle();
    }
    assert_eq!(
        boxes(ui, label)[i].accessible_checked(),
        Some(want),
        "{label} #{i}"
    );
}

pub fn pick_kind(ui: &AppWindow, e: &ElementHandle, want: &str) {
    for _ in 0..10 {
        if e.accessible_value().as_deref() == Some(want) {
            break;
        }
        pointer_click(ui, e);
        press(ui, Key::DownArrow);
        press(ui, Key::Return);
    }
}

// ---- V5b ----

/// [`connect_open_server`] with the Read-only safety box ticked.
pub fn connect_open_server_read_only(ui: &AppWindow, kind: &str, port: u16) {
    tall_window(ui);
    open_new_form(ui);
    choose(ui, "Kind", kind);
    click(ui, "Read-only");
    connect_open_server(ui, kind, port);
}

/// Runs `text` in the Query tab and waits until the tab shows a message starting `Not run:`.
pub fn assert_refused_read_only(ui: &AppWindow, text: &str) {
    run_in_query_tab(ui, text, "Run");
    pump_until_with(
        &|| format!("{text:?} to be refused; labels {:?}", labels(ui)),
        || {
            labels(ui)
                .iter()
                .any(|l| l.starts_with("Not run: this connection is read-only"))
        },
    );
}

// ---- V6 ----

/// The PostgreSQL container the ignored PostgreSQL tests use: `pg-bench` on 55432 (`make db-up`)
/// unless `PG_CONTAINER` / `PG_PORT` name another one.
pub fn pg_container() -> String {
    std::env::var("PG_CONTAINER").unwrap_or_else(|_| "pg-bench".into())
}

pub fn pg_port() -> u16 {
    std::env::var("PG_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(55432)
}

/// Runs `sql` through `psql` inside the PostgreSQL container (database `bench`); stdout.
pub fn psql(sql: &str) -> String {
    docker_exec(
        &pg_container(),
        &["psql", "-U", "bench", "-d", "bench", "-At", "-c", sql],
    )
}

/// Selects the Structure tab's row with a cell equal to `first_cell` in section `section_id`
/// ("columns", "indexes", "constraints", "foreign_keys").
pub fn select_structure_row(ui: &AppWindow, section_id: &str, first_cell: &str) {
    use slint::Model;
    let g = ui.global::<dbclient_desktop::app::StructureState>();
    let sections = g.get_sections();
    let (si, section) = sections
        .iter()
        .enumerate()
        .find(|(_, s)| s.id == section_id)
        .unwrap_or_else(|| panic!("no section {section_id:?}; {:?}", labels(ui)));
    let ri = section
        .rows
        .iter()
        .position(|r| r.iter().any(|c| c == first_cell))
        .unwrap_or_else(|| panic!("no row {first_cell:?} in {section_id:?}; {:?}", labels(ui)));
    g.invoke_row_clicked(si as i32, ri as i32);
    settle();
}

/// Opens a Structure-tab menu action's sheet and waits until it is on screen.
pub fn open_structure_sheet(ui: &AppWindow, action: &str) {
    // The pane reads the relation again after each change and refuses ("still loading; try again")
    // until it has: ask again, as the user would, until the sheet is up.
    pump_until_with(&|| format!("the {action} sheet; {:?}", labels(ui)), || {
        if find(ui, "SQL that will run").is_none() {
            ui.global::<dbclient_desktop::app::StructureState>()
                .invoke_menu_action(action.into());
            settle();
        }
        find(ui, "SQL that will run").is_some()
    });
}

/// Waits until the open DDL sheet has closed, i.e. the app has handled the statement's answer.
/// Waiting on the server's catalogue instead returns while the answer is still on its way, and
/// the next sheet opened in that gap is closed by the late answer.
pub fn wait_sheet_closed(ui: &AppWindow) {
    pump_until_with(&|| format!("the sheet to close; {:?}", labels(ui)), || {
        find(ui, "SQL that will run").is_none()
    });
}

/// The open DDL sheet's statement, once the core has written it (it is empty until the form is
/// satisfied, and written asynchronously).
pub fn sheet_sql(ui: &AppWindow) -> String {
    pump_until_with(&|| format!("the sheet's SQL; {:?}", labels(ui)), || {
        find(ui, "SQL that will run").is_some() && !value(ui, "SQL that will run").is_empty()
    });
    value(ui, "SQL that will run")
}
