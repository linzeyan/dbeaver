//! Builds the window and wires its callbacks to [`AppState`].

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use slint::{ComponentHandle, ModelRc, SharedString, Timer, TimerMode, VecModel};

use crate::Args;
use crate::bridge;
use crate::broker_ui;
use crate::connect_ui::{self, Dialog};
use crate::content;
use crate::ddl_ui;
use crate::editor_ui;
use crate::navigator;
use crate::page::Page;
use crate::query;
use crate::state::{AppState, TabId, TabKind, ViewTab};
use crate::store::{paths, secrets};
use crate::structure;

slint::include_modules!();

fn view_index(view: ViewTab) -> i32 {
    match view {
        ViewTab::Structure => 0,
        ViewTab::Content => 1,
        ViewTab::Query => 2,
    }
}

/// Updates the strip row by row when only values changed. A rebuilt strip replaces its tab
/// elements, which would swallow the second click of a double-click (the rename) and close a name
/// field that is open.
fn sync_tabs(model: &VecModel<TabItem>, items: Vec<TabItem>) {
    use slint::Model;
    if model.row_count() != items.len() {
        model.set_vec(items);
        return;
    }
    for (i, item) in items.into_iter().enumerate() {
        if model.row_data(i).as_ref() != Some(&item) {
            model.set_row_data(i, item);
        }
    }
}

/// The kind icon of a tab (`TabItem.icon`).
fn tab_icon(tab: &crate::state::tabs::TabState) -> i32 {
    use crate::state::navigator::SelectedObject;
    use dbconn::RelationKind;
    match (tab.kind, &tab.selected) {
        (TabKind::Form, _) => 0,
        (TabKind::Object, Some(SelectedObject::Relation { kind, .. })) => match kind {
            RelationKind::View | RelationKind::MaterializedView => 2,
            _ => 1,
        },
        (TabKind::Object, Some(SelectedObject::Routine { .. })) => 3,
        (TabKind::Object, Some(SelectedObject::Sequence { .. })) => 4,
        (TabKind::Object, None) => 1,
        (TabKind::Query, _) => 5,
        (TabKind::Broker, _) => 6,
    }
}

fn view_from_index(index: i32) -> Option<ViewTab> {
    match index {
        0 => Some(ViewTab::Structure),
        1 => Some(ViewTab::Content),
        2 => Some(ViewTab::Query),
        _ => None,
    }
}

/// Everything the callbacks share. Lives on the UI thread only.
pub(crate) struct Shell {
    pub(crate) state: RefCell<AppState>,
    pub(crate) tabs: Rc<VecModel<TabItem>>,
    pub(crate) ui: slint::Weak<AppWindow>,
    /// The saved connections and the form, shared by every Form tab: the one in front is on it.
    pub(crate) page: RefCell<Page>,
    pub(crate) dialog: RefCell<Dialog>,
    /// The sidebar's rows as drawn, so a click on row `i` finds what it stands for.
    pub(crate) nav_rows: Rc<VecModel<NavRow>>,
    pub(crate) nav_nodes: RefCell<Vec<crate::sidebar::SideNode>>,
    /// Which connections the sidebar has open, which one is selected, and what it says under them.
    pub(crate) side: crate::sidebar::Side,
    /// The Content tab's results, one per tab.
    pub(crate) content: content::Controller,
    /// The Structure tab's sections, one set per tab.
    pub(crate) structure: structure::Controller,
    /// The Query view's runs, one per buffer.
    pub(crate) query: query::Controller,
    /// The Query tab's connection and database pickers.
    pub(crate) target: crate::query_target::Controller,
    /// The broker pane: per-tab message rings and the one drain timer.
    pub(crate) broker: broker_ui::Controller,
    /// The Watch pane under the Content tab (etcd).
    pub(crate) live: crate::live_ui::Controller,
    /// Row editing, transactions and the questions they ask (Phase 12).
    pub(crate) editing: crate::editing::Controller,
    /// The DDL sheet (Phase 13).
    pub(crate) ddl: ddl_ui::Controller,
    /// Export, import, create-table-from-file and transfer (Phase 15).
    pub(crate) transfer: crate::transfer_ui::Controller,
    /// The value pane, record view, find bar and the foreign-key menu (Phase 16).
    pub(crate) viewing: crate::valuepane::Viewing,
    /// Server Processes, Server Variables, Connection Privileges, Compare Schemas (Phase 17).
    pub(crate) processes: crate::processes::Controller,
    pub(crate) variables: crate::variables::Controller,
    pub(crate) privileges: crate::privileges::Controller,
    pub(crate) diff: crate::diff::Controller,
    pub(crate) quickopen: crate::quickopen::Controller,
    /// Completion, the history panel and the plan.
    pub(crate) editor: editor_ui::Controller,
    pub(crate) history: RefCell<crate::store::history::History>,
    pub(crate) favorites: RefCell<crate::store::favorites::Favorites>,
    /// Where history.json and favorites.json live.
    pub(crate) config_dir: std::path::PathBuf,
    /// `settings.json` as it is now (Phase 18).
    pub(crate) settings: RefCell<crate::store::settings::Settings>,
    /// The Settings window, built the first time it is asked for.
    pub(crate) settings_window: RefCell<Option<SettingsWindow>>,
    /// The MCP server while it runs (Phase 19), or why it is not (`mcp_status`).
    pub(crate) mcp: RefCell<Option<crate::mcp::McpHandle>>,
    pub(crate) mcp_status: RefCell<String>,
    /// Ping, keep-alive timers and Reconnect.
    pub(crate) health: crate::health::Controller,
    pub(crate) session: crate::session_ui::Controller,
    /// Whether quitting writes `session-slint.json` (not for `--smoke`, `--screenshot`, `--bench-scroll`).
    pub(crate) persist_session: bool,
}

impl Shell {
    /// The active tab's id and connection, if it has one.
    pub(crate) fn active_conn(&self) -> Option<(TabId, std::sync::Arc<dbengine::Connection>)> {
        let state = self.state.borrow();
        let t = state.tabs.active();
        Some((t.id, state.session_of(t.id)?.conn.clone()?))
    }

    /// Pushes the state into the window. Called after every change.
    pub(crate) fn render(self: &Rc<Self>) {
        let Some(ui) = self.ui.upgrade() else { return };
        // Before the strip is drawn: a Form tab's title is its form's name, and the sidebar
        // reveals the connection of the tab that has just come to the front.
        crate::session_ui::sync_form(self);
        crate::sidebar::follow_active_tab(self);
        let state = self.state.borrow();
        let active = state.tabs.active().id;
        sync_tabs(
            &self.tabs,
            state
                .tabs
                .iter()
                .filter_map(|t| {
                    let s = state.sessions.get(t.session)?;
                    let (title, subtitle) = state.tab_label(t);
                    Some(TabItem {
                        id: t.id.0 as i32,
                        title: SharedString::from(title),
                        subtitle: SharedString::from(subtitle),
                        active: t.id == active,
                        color_index: s.color as i32,
                        status: crate::health::dot(s.link, &s.health),
                        read_only: s.safety.read_only,
                        production: s.safety.production,
                        icon: tab_icon(t),
                        renamable: t.kind == TabKind::Query,
                        edit_text: SharedString::from(t.query.active().name.as_str()),
                        connection: SharedString::from(s.title.as_str()),
                    })
                })
                .collect::<Vec<_>>(),
        );
        let tab = state.tabs.active();
        ui.set_active_view(view_index(tab.view));
        let session = state.active_session();
        match (&tab.kind, &tab.selected) {
            (TabKind::Object, Some(o)) => {
                ui.set_object_name(SharedString::from(o.name()));
                ui.set_object_scope(SharedString::from(o.scope(&session.title)));
            }
            _ => {
                ui.set_object_name(SharedString::new());
                ui.set_object_scope(SharedString::new());
            }
        }
        ui.set_can_show_query(session.conn.is_some());
        // Nothing connection-specific while no tab is open.
        ui.set_status_left(if state.tabs.is_empty() {
            SharedString::new()
        } else {
            SharedString::from(session.title.as_str())
        });
        ui.set_can_close_tab(state.can_close_tab());
        ui.set_show_empty(state.tabs.is_empty());
        ui.set_show_form(!state.tabs.is_empty() && tab.kind == TabKind::Form);
        drop(state);
        crate::health::sync(self);
        connect_ui::render_page(self, &ui);
        crate::session_ui::push(self, &ui);
        crate::sidebar::render(self, &ui);
        // After the navigator: it is what `selected` and `conn` have just settled. `sync`
        // may start a load; `push` then says what the Content tab holds.
        content::sync(self);
        content::push(self);
        structure::sync(self);
        structure::push(self);
        query::push(self);
        broker_ui::push(self, &ui);
        crate::live_ui::push(self, &ui);
        ddl_ui::push(self, &ui);
        crate::processes::push_menu(self, &ui);
        crate::variables::push_menu(self, &ui);
        crate::privileges::push_menu(self, &ui);
        crate::diff::push_menu(self, &ui);
        // Last: a down connection's sentence wins over what any pane said in the status bar.
        crate::health::render(self, &ui);
    }

    /// Runs a state change and re-renders.
    pub(crate) fn update(self: &Rc<Self>, change: impl FnOnce(&mut AppState)) {
        change(&mut self.state.borrow_mut());
        self.render();
    }
}

/// A built main window plus the state its callbacks share. `shell` is held so the
/// state outlives the callbacks that point at it for as long as the caller keeps this.
pub struct Started {
    pub ui: AppWindow,
    pub(crate) shell: Rc<Shell>,
}

impl Started {
    /// Whether the Settings window (once opened) resolves to the dark theme; a test seam.
    pub fn settings_window_dark(&self) -> Option<bool> {
        let window = self.shell.settings_window.borrow();
        window.as_ref().map(|w| w.global::<Theme>().get_dark())
    }

    /// What `run` does once the event loop has ended: write the session the next start restores.
    /// A method so a test can end a "run" the same way without an event loop of its own.
    pub fn write_session(&self) {
        crate::session_ui::write(&self.shell);
    }

    /// What the window-activation handler does (`session_ui`, macOS app delegate): ask every
    /// connected tab whether its connection is still there. A method so a test can trigger the
    /// same ping without a native window event.
    pub fn ping_all(&self) {
        crate::health::ping_all(&self.shell);
    }
}

/// The number of connection kinds the status bar reports. Async because the real
/// startup work of later phases will be; the bridge runs it on the tokio runtime.
async fn catalog_kinds() -> usize {
    dbengine::registry::CATALOG.len()
}

fn show_catalog_kinds(ui: &AppWindow, kinds: usize) {
    ui.set_status_right(SharedString::from(format!("{kinds} connection kinds")));
}

/// Screenshot mode: runs the startup work to completion right here, on the calling
/// thread, so nothing is pending when the window is rendered.
pub fn finish_startup_blocking(ui: &AppWindow) {
    show_catalog_kinds(ui, dbengine::runtime().block_on(catalog_kinds()));
}

/// Builds the main window with the initial state and every callback wired. Does not
/// show it and does not start background work: [`run`] and the screenshot mode
/// differ only in what they do next.
pub fn start(args: &Args) -> Result<Started, Box<dyn std::error::Error>> {
    start_with_vault(args, Box::new(secrets::Keyring))
}

/// [`start`] with the credential store chosen by the caller: the integration tests pass an
/// in-memory one, because the real Keychain must not be touched from a test.
pub fn start_with_vault(
    args: &Args,
    vault: Box<dyn secrets::Vault>,
) -> Result<Started, Box<dyn std::error::Error>> {
    let ui = AppWindow::new()?;
    if let Some(dark) = args.dark {
        ui.global::<Theme>()
            .set_appearance(if dark { 2 } else { 1 });
    }

    let config_dir = paths::config_dir();
    let settings = crate::store::settings::load(&config_dir);
    let tabs = Rc::new(VecModel::<TabItem>::default());
    ui.set_tabs(ModelRc::from(tabs.clone()));
    let shell = Rc::new(Shell {
        state: RefCell::new({
            let mut state = AppState::new();
            state.show_system = settings.show_system_schemas;
            state
        }),
        tabs,
        ui: ui.as_weak(),
        page: RefCell::new(Page::load(paths::config_dir(), vault)),
        dialog: RefCell::new(Dialog::None),
        nav_rows: Rc::new(VecModel::default()),
        nav_nodes: RefCell::new(Vec::new()),
        side: crate::sidebar::Side::default(),
        content: content::Controller::default(),
        structure: structure::Controller::default(),
        query: query::Controller::default(),
        target: crate::query_target::Controller::default(),
        broker: broker_ui::Controller::default(),
        live: crate::live_ui::Controller::default(),
        editing: crate::editing::Controller::default(),
        ddl: ddl_ui::Controller::default(),
        transfer: crate::transfer_ui::Controller::default(),
        viewing: crate::valuepane::Viewing::default(),
        processes: crate::processes::Controller::default(),
        variables: crate::variables::Controller::default(),
        privileges: crate::privileges::Controller::default(),
        diff: crate::diff::Controller::default(),
        quickopen: crate::quickopen::Controller::default(),
        editor: editor_ui::Controller::default(),
        history: RefCell::new(crate::store::history::load(
            &config_dir,
            settings.history_limit as usize,
        )),
        favorites: RefCell::new(crate::store::favorites::load(&config_dir)),
        config_dir,
        settings: RefCell::new(settings),
        settings_window: RefCell::new(None),
        mcp: RefCell::new(None),
        mcp_status: RefCell::new(String::new()),
        health: crate::health::Controller::default(),
        session: crate::session_ui::Controller::default(),
        persist_session: !args.smoke && args.screenshot.is_none() && args.bench_scroll.is_none(),
    });
    // `--appearance` on the command line beats the stored setting for this run.
    crate::settings_ui::apply(&shell, &ui, args.dark.is_none());
    connect_ui::wire(&ui, &shell);
    navigator::wire(&ui, &shell);
    crate::sidebar::wire(&ui, &shell);
    content::wire(&ui, &shell);
    structure::wire(&ui, &shell);
    query::wire(&ui, &shell);
    crate::query_target::wire(&ui, &shell);
    editor_ui::wire(&ui, &shell);
    broker_ui::wire(&ui, &shell);
    crate::live_ui::wire(&ui, &shell);
    crate::editing::wire(&ui, &shell);
    ddl_ui::wire(&ui, &shell);
    crate::transfer_ui::wire(&ui, &shell);
    crate::valuepane::wire(&ui, &shell);
    crate::processes::wire(&ui, &shell);
    crate::variables::wire(&ui, &shell);
    crate::privileges::wire(&ui, &shell);
    crate::diff::wire(&ui, &shell);
    crate::quickopen::wire(&ui, &shell);
    crate::settings_ui::wire(&ui, &shell);
    // Not for `--smoke`, `--screenshot` or `--bench-scroll`: a check must not open a port.
    if shell.persist_session {
        crate::settings_ui::sync_mcp(&shell);
    }
    crate::session_ui::wire(&ui, &shell);
    crate::health::wire(&ui, &shell);
    // Phase 18: tabs of the last session, not connected.
    let restored = if args.fresh {
        0
    } else {
        crate::session_ui::restore(&shell)
    };

    ui.on_new_tab({
        let shell = shell.clone();
        move || {
            shell.update(|s| {
                s.add_tab();
            })
        }
    });
    ui.on_close_tab({
        let shell = shell.clone();
        move |id| crate::editing::request_close_tab(&shell, TabId(id as u64))
    });
    ui.on_close_active_tab({
        let shell = shell.clone();
        move || {
            let id = shell.state.borrow().tabs.active().id;
            crate::editing::request_close_tab(&shell, id)
        }
    });
    ui.on_activate_tab({
        let shell = shell.clone();
        move |id| shell.update(|s| s.tabs.activate(TabId(id as u64)))
    });
    ui.on_next_tab({
        let shell = shell.clone();
        move || shell.update(|s| s.tabs.next())
    });
    ui.on_previous_tab({
        let shell = shell.clone();
        move || shell.update(|s| s.tabs.previous())
    });
    // ⌘1 / ⌘2 flip the active Object tab between Structure and Content; ⌘3 is a Query tab.
    ui.on_select_view({
        let shell = shell.clone();
        move |index| match view_from_index(index) {
            Some(ViewTab::Query) => shell.update(|s| {
                if s.active_session().conn.is_some() && !s.tabs.is_empty() {
                    s.show_query();
                }
            }),
            Some(view) => shell.update(|s| {
                if s.tabs.active().kind == TabKind::Object {
                    s.tabs.set_view(view);
                }
            }),
            None => {}
        }
    });
    ui.on_new_query_tab({
        let shell = shell.clone();
        move || {
            shell.update(|s| {
                s.new_query_tab_on_active();
            })
        }
    });
    ui.on_rename_tab({
        let shell = shell.clone();
        move |id, name| {
            let ok = shell
                .state
                .borrow_mut()
                .tabs
                .get_mut(TabId(id as u64))
                .is_some_and(|t| t.query.rename(name.as_str()).is_ok());
            if ok {
                // Not now: this runs inside the name field, and the redraw replaces that field.
                let shell = shell.clone();
                Timer::single_shot(Duration::ZERO, move || shell.render());
            }
            ok
        }
    });

    let about = AboutDialog::new()?;
    about.set_version(SharedString::from(env!("CARGO_PKG_VERSION")));
    about.on_dismiss({
        let about = about.as_weak();
        move || {
            if let Some(about) = about.upgrade() {
                let _ = about.hide();
            }
        }
    });
    ui.on_show_about({
        let ui = ui.as_weak();
        move || {
            // The dialog is a window of its own with its own `Theme`: give it the main window's
            // appearance each time (`--appearance`, or the Appearance setting), or it stays light.
            if let Some(ui) = ui.upgrade() {
                about
                    .global::<Theme>()
                    .set_appearance(ui.global::<Theme>().get_appearance());
            }
            let _ = about.show();
        }
    });

    shell.render();
    if restored > 0 {
        eprintln!("dbclient: reopened {restored} tab(s) from the last session, not connected");
    }
    Ok(Started { ui, shell })
}

pub fn run(args: &Args) -> Result<(), Box<dyn std::error::Error>> {
    // Before the first window: the handler hears about window activation (to ping the tabs) and
    // the Quit item is pointed at the window's own close, which asks about unsaved work.
    crate::session_ui::install_backend()?;
    let started = start(args)?;
    let ui = &started.ui;
    let shell = &started.shell;

    // The round trip every later phase relies on: work on the tokio runtime, result
    // applied on the UI thread.
    bridge::spawn(&ui.as_weak(), catalog_kinds(), |ui, kinds| {
        show_catalog_kinds(&ui, kinds)
    });

    ui.show()?;

    let _smoke_timer = Timer::default();
    if args.smoke {
        _smoke_timer.start(TimerMode::SingleShot, Duration::from_millis(1500), || {
            let _ = slint::quit_event_loop();
        });
    }
    slint::run_event_loop()?;
    // The window is gone, and with it any unsaved-work question: write what was open.
    started.write_session();

    if args.smoke {
        println!(
            "dbclient smoke ok: tabs={} keep-alive-timers={}",
            shell.state.borrow().tabs.len(),
            shell.health.timer_len()
        );
    }
    Ok(())
}
