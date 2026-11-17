//! The connection form's behaviour: form <-> saved connection, Save / Revert, the questions it
//! asks (Delete, the password), and Test / Connect on the tokio runtime, for a Form tab and for a
//! connection opened from the sidebar.
//!
//! Everything here runs on the UI thread except the connect futures, which come back through
//! `bridge::spawn`. The rules that do not need a window live in `page.rs` and are unit tested.

use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::Duration;

use dbengine::registry::{CATALOG, Shape};
use dbengine::{BrokerConnection, ConnectRequest, Connection, Kind, kind_of, registry};
use slint::{ComponentHandle, SharedString};
use uuid::Uuid;

use crate::app::{AppWindow, ConnForm, ConnectionsState, KindInfo, Shell};
use crate::bridge;
use crate::page::{Page, Selection};
use crate::state::sessions::{Dial, Link, Notice, Safety};
use crate::state::{SessionId, TabId, TabKind};
use crate::store::connections::{self as store, COLORS, SSL_MODES, SavedConnection};
use crate::store::paths;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Test,
    Connect,
}

/// What a Test or Connect needs to run, held while the password question is open.
#[derive(Clone, Debug)]
pub struct Pending {
    pub session: SessionId,
    pub action: Action,
    pub conn: SavedConnection,
    pub ssh_secret: String,
    pub saved: Option<Uuid>,
    pub after: After,
}

/// What a connect leaves behind besides the open session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum After {
    Nothing,
    /// New Query on a connection that was not open: its first Query tab.
    NewQuery,
    /// A broker clicked in the tree: its Broker tab (a Form tab becomes one by itself).
    Broker,
    /// The Query tab's connection picker chose this connection: the tab moves onto the session
    /// that opens (and a failure is said on that tab, not in the sidebar).
    Rebind(TabId),
}

/// The question being asked, if any.
#[derive(Clone, Debug, Default)]
pub enum Dialog {
    #[default]
    None,
    Delete(Uuid),
    /// A password nothing could supply, before this connection's Test or Connect.
    Password(Box<Pending>),
}

thread_local! {
    /// Results of connect futures arrive on the UI thread without access to the `Rc` the
    /// callbacks hold (a `Send` closure cannot capture it), so they look it up here.
    static SHELL: RefCell<Weak<Shell>> = const { RefCell::new(Weak::new()) };
}

pub(crate) fn with_shell(f: impl FnOnce(&Rc<Shell>)) {
    if let Some(shell) = SHELL.with(|s| s.borrow().upgrade()) {
        f(&shell);
    }
}

// ---- form <-> connection -----------------------------------------------------------------

pub fn to_form(c: &SavedConnection, password: &str, ssh_secret: &str) -> ConnForm {
    ConnForm {
        name: c.name.as_str().into(),
        folder: c.folder.as_str().into(),
        color: store::color_index(&c.color) as i32,
        kind: CATALOG
            .iter()
            .position(|d| d.scheme == c.scheme)
            .map_or(-1, |i| i as i32),
        host: c.host.as_str().into(),
        port: c.port.as_str().into(),
        database: c.database.as_str().into(),
        user: c.user.as_str().into(),
        password: password.into(),
        saves_password: c.saves_password,
        path: c.path.as_str().into(),
        ssl_mode: SSL_MODES.iter().position(|m| *m == c.ssl_mode).unwrap_or(1) as i32,
        ssl_root_cert: c.ssl_root_cert.as_str().into(),
        ssh_host: c.ssh_host.as_str().into(),
        ssh_port: c.ssh_port.as_str().into(),
        ssh_user: c.ssh_user.as_str().into(),
        ssh_secret: ssh_secret.into(),
        ssh_key_path: c.ssh_key_path.as_str().into(),
        timeout: c.timeout_seconds.to_string().into(),
        read_only: c.read_only,
        production: c.production,
    }
}

/// The form's values laid over `base`, which keeps what the form does not show: the id,
/// `server`, `keepAliveSeconds` and any field a newer build wrote.
pub fn from_form(f: &ConnForm, base: &SavedConnection) -> SavedConnection {
    let mut c = base.clone();
    c.name = f.name.to_string();
    c.folder = f.folder.to_string();
    c.color = COLORS
        .get(f.color.max(0) as usize)
        .copied()
        .unwrap_or("none")
        .to_owned();
    if let Some(driver) = usize::try_from(f.kind).ok().and_then(|i| CATALOG.get(i)) {
        c.scheme = driver.scheme.to_owned();
    }
    c.host = f.host.to_string();
    c.port = f.port.to_string();
    c.database = f.database.to_string();
    c.user = f.user.to_string();
    c.saves_password = f.saves_password;
    c.path = f.path.to_string();
    c.ssl_mode = SSL_MODES
        .get(f.ssl_mode.max(0) as usize)
        .copied()
        .unwrap_or("prefer")
        .to_owned();
    c.ssl_root_cert = f.ssl_root_cert.to_string();
    c.ssh_host = f.ssh_host.to_string();
    c.ssh_port = f.ssh_port.to_string();
    c.ssh_user = f.ssh_user.to_string();
    c.ssh_key_path = f.ssh_key_path.to_string();
    // Empty or unreadable is the default ten seconds; `0` is "the driver's own patience".
    c.timeout_seconds = f
        .timeout
        .trim()
        .parse::<i64>()
        .ok()
        .filter(|n| *n >= 0)
        .unwrap_or(10);
    c.read_only = f.read_only;
    c.production = f.production;
    c
}

pub fn kinds() -> (Vec<SharedString>, Vec<KindInfo>) {
    let labels = CATALOG.iter().map(|d| d.label.into()).collect();
    let info = CATALOG
        .iter()
        .map(|d| KindInfo {
            is_file: matches!(d.shape, Shape::File),
            // SQL Server has no `sslmode`, but a development server's self-signed certificate
            // can only be accepted from this Mode picker (see `store::connections::url`).
            honours_ssl: d.honours_sslmode || d.scheme == "sqlserver",
            api_key: matches!(d.scheme, "elasticsearch" | "nats"),
            bootstrap: d.scheme == "kafka",
            default_port: d
                .default_port
                .map(|p| p.to_string())
                .unwrap_or_default()
                .into(),
        })
        .collect();
    (labels, info)
}

// ---- pushing state into the window --------------------------------------------------------

/// Puts the form's fields into the window. Only after something other than typing changed
/// them (row switch, revert, save): pushing during typing would fight the cursor.
pub fn push_form(ui: &AppWindow, page: &Page) {
    ui.global::<ConnectionsState>().set_form(to_form(
        &page.draft,
        &page.password,
        &page.ssh_secret,
    ));
}

/// Everything on the page except the form's fields.
pub fn render_page(shell: &Shell, ui: &AppWindow) {
    let page = shell.page.borrow();
    let state = shell.state.borrow();
    let tab = state.active_session();

    let (status_kind, status_text) = match &tab.notice {
        Notice::None => (0, String::new()),
        Notice::Progress(t) | Notice::Note(t) => (1, t.clone()),
        Notice::Success(t) => (2, t.clone()),
        Notice::Error(t) => (3, t.clone()),
    };
    let g = ui.global::<ConnectionsState>();
    g.set_banner(page.banner().unwrap_or_default().into());
    g.set_dirty(page.dirty());
    g.set_busy(tab.busy);
    g.set_status_kind(status_kind);
    g.set_status_text(status_text.into());
    g.set_heading(page.heading().into());
    g.set_is_saved(page.is_saved());
}

fn set_notice(shell: &Rc<Shell>, notice: Notice) {
    shell.update(|s| {
        s.active_session_mut().notice = notice;
    });
}

fn show_dialog(shell: &Shell, dialog: Dialog) {
    let Some(ui) = shell.ui.upgrade() else { return };
    let page = shell.page.borrow();
    let (kind, title, message) = match &dialog {
        Dialog::None => (0, String::new(), String::new()),
        Dialog::Delete(id) => (
            1,
            "Delete connection".to_owned(),
            format!(
                "Delete “{}”? Its saved password is removed too. This cannot be undone.",
                page.saved_by_id(id).map_or_else(String::new, |c| c.title())
            ),
        ),
        Dialog::Password(p) => (
            3,
            "Password".to_owned(),
            format!(
                "Enter the password for {}. It is used for this attempt only; to keep it, \
                 type it in the form and Save.",
                p.conn.address()
            ),
        ),
    };
    let g = ui.global::<ConnectionsState>();
    g.set_dialog_title(title.into());
    g.set_dialog_message(message.into());
    g.set_dialog_kind(kind);
    drop(page);
    *shell.dialog.borrow_mut() = dialog;
}

/// The sidebar's Delete: asks first.
pub(crate) fn ask_delete(shell: &Rc<Shell>, id: Uuid) {
    show_dialog(shell, Dialog::Delete(id));
}

// ---- the form ------------------------------------------------------------------------------

pub(crate) fn save(shell: &Rc<Shell>) -> bool {
    let result = shell.page.borrow_mut().save();
    match result {
        Ok(None) => set_notice(shell, Notice::Success("Saved.".into())),
        Ok(Some(warning)) => set_notice(shell, Notice::Error(warning)),
        Err(error) => {
            set_notice(shell, Notice::Error(error));
            return false;
        }
    }
    if let Some(ui) = shell.ui.upgrade() {
        push_form(&ui, &shell.page.borrow());
    }
    true
}

// ---- Test / Connect -----------------------------------------------------------------------

enum Outcome {
    Tested(String),
    Opened(Arc<Connection>),
    OpenedBroker(Arc<BrokerConnection>),
}

/// D1: Connect on a saved connection that is already open on the same database joins that
/// session instead of dialling a second connection, so Manual Commit, the tree and the health of
/// the two tabs are one.
fn join_open(shell: &Rc<Shell>) -> bool {
    let (saved, database) = {
        let page = shell.page.borrow();
        let saved = match page.selection {
            Selection::Saved(id) => Some(id),
            _ => None,
        };
        (saved, page.draft.database.clone())
    };
    {
        let mut state = shell.state.borrow_mut();
        let Some(open) = state.sessions.find_open(saved, &database) else {
            return false;
        };
        let tab = state.tabs.active().id;
        state.join_session(tab, open);
    }
    shell.render();
    true
}

/// Test or Connect for the active tab: asks for a password first when nothing has one.
pub(crate) fn begin(shell: &Rc<Shell>, action: Action) {
    let session = shell.state.borrow().active_session().id;
    if shell.state.borrow().active_session().busy {
        return;
    }
    if action == Action::Connect && join_open(shell) {
        return;
    }
    let (pending, password) = {
        let page = shell.page.borrow();
        let saved = match page.selection {
            Selection::Saved(id) => Some(id),
            _ => None,
        };
        (
            Pending {
                session,
                action,
                conn: page.draft.clone(),
                ssh_secret: page.resolve_ssh_secret(),
                saved,
                after: After::Nothing,
            },
            page.resolve_password(),
        )
    };
    start(shell, pending, password);
}

fn start(shell: &Rc<Shell>, pending: Pending, password: Option<String>) {
    match password {
        Some(password) => run(shell, pending, password),
        None => show_dialog(shell, Dialog::Password(Box::new(pending))),
    }
}

/// Connects saved connection `id` from the sidebar, with no form involved: the stored password
/// (or the question for it), and a session of its own unless a restored tab's unconnected one
/// is waiting for exactly this. Whether a connect was started (not when one is already running).
pub(crate) fn connect_saved(shell: &Rc<Shell>, id: Uuid, after: After) -> bool {
    let prepared = {
        let page = shell.page.borrow();
        page.saved_by_id(&id).cloned().map(|conn| {
            let password = page.password_for(&conn, "");
            let ssh_secret = page.ssh_secret_for(&conn, "");
            (conn, password, ssh_secret)
        })
    };
    let Some((mut conn, password, ssh_secret)) = prepared else {
        return false;
    };
    let session = {
        let mut state = shell.state.borrow_mut();
        // A connect for this connection is already on its way.
        if state.sessions.iter().any(|s| s.saved == Some(id) && s.busy) {
            return false;
        }
        // Restored Object / Query tabs share one unconnected session; connecting it connects them.
        let waiting = state
            .sessions
            .iter()
            .filter(|s| s.saved == Some(id) && !s.is_open())
            .map(|s| s.id)
            .find(|sid| {
                let mut tabs = state.tabs.iter().filter(|t| t.session == *sid).peekable();
                tabs.peek().is_some() && tabs.all(|t| t.kind != TabKind::Form)
            });
        let session = waiting.unwrap_or_else(|| state.sessions.add());
        // A restored tab that was on another database of this connection dials that one.
        if let Some(db) = state
            .tabs
            .iter()
            .filter(|t| t.session == session)
            .find_map(|t| t.restore.as_ref()?.database.clone())
        {
            conn.database = db;
        }
        if let Some(s) = state.sessions.get_mut(session) {
            s.saved = Some(id);
            s.title = conn.title();
            s.color = store::color_index(&conn.color);
        }
        session
    };
    shell.side.clear_error(Some(id));
    let pending = Pending {
        session,
        action: Action::Connect,
        conn,
        ssh_secret,
        saved: Some(id),
        after,
    };
    start(shell, pending, password);
    true
}

fn run(shell: &Rc<Shell>, pending: Pending, password: String) {
    let Pending {
        session: tab,
        action,
        conn,
        ssh_secret,
        saved,
        after,
    } = pending;
    // A tunnel forwards to a server; the SSH section is not shown for a file, so whatever
    // is left in those fields must not turn a file open into a refused tunnel.
    let known_hosts = paths::known_hosts();
    let bastion = if conn.is_file() {
        None
    } else {
        match store::ssh_fields(&conn, &ssh_secret, &known_hosts) {
            None => None,
            Some(fields) => match dbengine::ssh::bastion(&fields) {
                Ok(config) => Some(config),
                Err(message) => {
                    fail(shell, tab, action, message, after);
                    return;
                }
            },
        }
    };
    // Never echoed: this string holds the password, and only the core's own errors, which
    // never contain it, reach the screen.
    let url = store::connection_url(&conn, &password);
    let timeout = u64::try_from(conn.timeout_seconds)
        .ok()
        .filter(|s| *s > 0)
        .map(Duration::from_secs);

    shell.update(|s| {
        if let Some(t) = s.sessions.get_mut(tab) {
            t.busy = true;
            t.notice = Notice::Progress(
                match action {
                    Action::Test => "Testing…",
                    Action::Connect => "Connecting…",
                }
                .into(),
            );
        }
    });
    if action == Action::Connect {
        shell
            .page
            .borrow_mut()
            .remember(&conn, &password, &ssh_secret);
    }

    let Some(ui) = shell.ui.upgrade() else { return };
    let title = conn.title();
    let color = store::color_index(&conn.color);
    let safety = Safety {
        read_only: conn.read_only,
        production: conn.production,
    };

    // Kept on the session so the navigator can open this connection again on another database.
    let dial = Dial {
        settings: conn.clone(),
        password: password.clone(),
        ssh_secret: ssh_secret.clone(),
    };
    let work = open_and_probe(
        ConnectRequest {
            url,
            bastion,
            timeout,
        },
        action,
    );
    bridge::spawn(
        &ui.as_weak(),
        work,
        move |_ui, result: Result<Outcome, String>| {
            with_shell(|shell| {
                finish(
                    shell, tab, action, result, title, color, safety, saved, dial, after,
                )
            });
        },
    );
}

/// Opens the connection `request` describes. Connect keeps it; Test asks the server what it
/// is and drops it, so a test leaves nothing open. Errors are the core's own sentences, which
/// never contain the URL.
async fn open_and_probe(request: ConnectRequest, action: Action) -> Result<Outcome, String> {
    let timeout = request.timeout;
    // A broker is not a database: it has its own connection object and its own pane.
    if kind_of(registry::scheme_of(&request.url)) == Kind::Broker {
        let broker = BrokerConnection::open(request)
            .await
            .map_err(|e| e.to_string())?;
        return match action {
            Action::Connect => Ok(Outcome::OpenedBroker(Arc::new(broker))),
            Action::Test => {
                let ask = broker.broker().server_info();
                let info = match timeout {
                    Some(limit) => tokio::time::timeout(limit, ask).await.map_err(|_| {
                        format!("the broker did not answer within {}s", limit.as_secs())
                    })?,
                    None => ask.await,
                }
                .map_err(|e| e.to_string())?;
                let _ = broker.broker().close().await;
                Ok(Outcome::Tested(
                    format!("{} {}", info.product, info.version)
                        .trim()
                        .to_owned(),
                ))
            }
        };
    }
    let connection = Connection::open(request).await.map_err(|e| e.to_string())?;
    match action {
        Action::Connect => Ok(Outcome::Opened(Arc::new(connection))),
        Action::Test => {
            let ask = connection.driver().server_info();
            let info = match timeout {
                Some(limit) => tokio::time::timeout(limit, ask).await.map_err(|_| {
                    format!("the database did not answer within {}s", limit.as_secs())
                })?,
                None => ask.await,
            }
            .map_err(|e| e.to_string())?;
            Ok(Outcome::Tested(
                format!("{} {}", info.product, info.version)
                    .trim()
                    .to_owned(),
            ))
        }
    }
}

pub(crate) fn fail(
    shell: &Rc<Shell>,
    tab: SessionId,
    action: Action,
    message: String,
    after: After,
) {
    // The picker's connect: the session made for it goes, the tab stays where it was and says why.
    if let After::Rebind(picker) = after {
        shell.update(|s| s.drop_session_if_unused(tab));
        crate::query_target::failed(shell, picker, message);
        return;
    }
    let text = match action {
        Action::Test => format!("Test failed: {message}"),
        Action::Connect => message,
    };
    // A connect from the tree has no tab to show the error in: it goes on the row, and the
    // session made for it goes away (the row stays collapsed).
    let (orphan, saved) = {
        let state = shell.state.borrow();
        (
            !state.tabs.iter().any(|t| t.session == tab),
            state.sessions.get(tab).and_then(|s| s.saved),
        )
    };
    if orphan {
        shell.side.set_error(saved, text);
        shell.update(|s| s.drop_session_if_unused(tab));
        return;
    }
    shell.update(|s| {
        if let Some(t) = s.sessions.get_mut(tab) {
            t.busy = false;
            t.link = Link::Failed;
            t.notice = Notice::Error(text);
        }
    });
}

/// The Form tab that dialled `session` is now a Query tab (or the broker's) on it.
fn become_query_tabs(state: &mut crate::state::AppState, session: SessionId) {
    let forms: Vec<TabId> = state
        .tabs
        .iter()
        .filter(|t| t.session == session && t.kind == crate::state::TabKind::Form)
        .map(|t| t.id)
        .collect();
    for id in forms {
        state.connected_tab(id);
    }
}

#[allow(clippy::too_many_arguments)]
fn finish(
    shell: &Rc<Shell>,
    tab: SessionId,
    action: Action,
    result: Result<Outcome, String>,
    title: String,
    color: usize,
    safety: Safety,
    saved: Option<Uuid>,
    dial: Dial,
    after: After,
) {
    match result {
        Err(message) => fail(shell, tab, action, message, after),
        Ok(Outcome::Tested(info)) => shell.update(|s| {
            if let Some(t) = s.sessions.get_mut(tab) {
                t.busy = false;
                if t.link == Link::Failed {
                    t.link = Link::Unasked;
                }
                t.notice = Notice::Success(format!("Connected: {info}"));
            }
        }),
        Ok(Outcome::Opened(connection)) => {
            shell.update(|s| {
                // A tab closed while connecting finds nothing here, and the connection is
                // dropped with `connection`.
                if let Some(t) = s.sessions.get_mut(tab) {
                    t.busy = false;
                    t.conn = Some(connection);
                    t.saved = saved;
                    t.safety = safety;
                    t.title = title;
                    t.color = color;
                    t.dial = Some(dial);
                    t.link = Link::Connected;
                    t.notice = Notice::None;
                }
                become_query_tabs(s, tab);
                if after == After::NewQuery && s.sessions.get(tab).is_some() {
                    s.new_query_tab(tab);
                }
                if let After::Rebind(picker) = after
                    && s.sessions.get(tab).is_some()
                {
                    s.rebind_query_tab(picker, tab);
                }
            });
            if let After::Rebind(picker) = after {
                crate::query_target::bound(shell, picker);
            }
            crate::navigator::connected(shell, tab);
        }
        Ok(Outcome::OpenedBroker(broker)) => {
            shell.update(|s| {
                if let Some(t) = s.sessions.get_mut(tab) {
                    t.busy = false;
                    t.conn = None;
                    t.broker = Some(broker);
                    t.saved = saved;
                    t.safety = safety;
                    t.title = title;
                    t.color = color;
                    t.dial = Some(dial);
                    t.link = Link::Connected;
                    t.notice = Notice::None;
                }
                for t in s.tabs.iter_mut().filter(|t| t.session == tab) {
                    t.restore = None;
                }
                become_query_tabs(s, tab);
                if after == After::Broker
                    && s.sessions.get(tab).is_some()
                    && s.tabs.find_broker(tab).is_none()
                {
                    s.tabs.add(tab, TabKind::Broker);
                }
            });
            // The broker pane is the tab's: each tab on the session gets its own state.
            let tabs: Vec<TabId> = shell
                .state
                .borrow()
                .tabs
                .iter()
                .filter(|t| t.session == tab)
                .map(|t| t.id)
                .collect();
            for id in tabs {
                crate::broker_ui::connected(shell, id);
            }
        }
    }
}

// ---- wiring ---------------------------------------------------------------------------------

pub fn wire(ui: &AppWindow, shell: &Rc<Shell>) {
    SHELL.with(|s| *s.borrow_mut() = Rc::downgrade(shell));
    let g = ui.global::<ConnectionsState>();

    let (labels, info) = kinds();
    g.set_kind_labels(slint::ModelRc::new(slint::VecModel::from(labels)));
    g.set_kinds(slint::ModelRc::new(slint::VecModel::from(info)));
    push_form(ui, &shell.page.borrow());

    g.on_form_edited({
        let shell = shell.clone();
        move || {
            let Some(ui) = shell.ui.upgrade() else { return };
            let form = ui.global::<ConnectionsState>().get_form();
            {
                let mut page = shell.page.borrow_mut();
                let conn = from_form(&form, &page.draft);
                page.edit(conn, form.password.to_string(), form.ssh_secret.to_string());
            }
            shell.render();
        }
    });
    g.on_choose_path({
        let shell = shell.clone();
        move || choose_file(&shell, |form, path| form.path = path.into())
    });
    g.on_choose_key({
        let shell = shell.clone();
        move || choose_file(&shell, |form, path| form.ssh_key_path = path.into())
    });
    g.on_test({
        let shell = shell.clone();
        move || begin(&shell, Action::Test)
    });
    g.on_connect({
        let shell = shell.clone();
        move || begin(&shell, Action::Connect)
    });
    g.on_save({
        let shell = shell.clone();
        move || {
            save(&shell);
        }
    });
    g.on_revert({
        let shell = shell.clone();
        move || {
            shell.page.borrow_mut().revert();
            if let Some(ui) = shell.ui.upgrade() {
                push_form(&ui, &shell.page.borrow());
            }
            set_notice(&shell, Notice::None);
        }
    });
    g.on_dialog_cancel({
        let shell = shell.clone();
        move || {
            let dialog = shell.dialog.replace(Dialog::None);
            show_dialog(&shell, Dialog::None);
            // A connect from the tree that was never answered leaves no session behind.
            if let Dialog::Password(p) = dialog {
                if let After::Rebind(picker) = p.after {
                    crate::query_target::done(&shell, picker);
                }
                shell.update(|s| s.drop_session_if_unused(p.session));
            }
        }
    });
    g.on_dialog_accept({
        let shell = shell.clone();
        move |secret| {
            let dialog = shell.dialog.replace(Dialog::None);
            show_dialog(&shell, Dialog::None);
            match dialog {
                Dialog::None => {}
                Dialog::Delete(id) => delete(&shell, id),
                Dialog::Password(p) => run(&shell, *p, secret.to_string()),
            }
        }
    });
}

/// Delete answered: a connection that is open is refused (its tabs and transaction would go with
/// it), on its row; otherwise it is removed.
fn delete(shell: &Rc<Shell>, id: Uuid) {
    let open = crate::sidebar::open_session(&shell.state.borrow(), id).is_some();
    let title = shell
        .page
        .borrow()
        .saved_by_id(&id)
        .map_or_else(String::new, |c| c.title());
    if open {
        shell.side.set_error(
            Some(id),
            format!("Disconnect “{title}” before deleting it."),
        );
    } else {
        let result = shell.page.borrow_mut().delete(id);
        match result {
            Ok(()) => shell.side.clear_error(Some(id)),
            Err(error) => shell.side.set_error(Some(id), error),
        }
        if let Some(ui) = shell.ui.upgrade() {
            push_form(&ui, &shell.page.borrow());
        }
    }
    shell.render();
}

/// Native file picker on the UI thread (the platform requires it there).
fn choose_file(shell: &Rc<Shell>, set: impl FnOnce(&mut ConnForm, String)) {
    let Some(ui) = shell.ui.upgrade() else { return };
    let Some(picked) = rfd::FileDialog::new().pick_file() else {
        return;
    };
    let g = ui.global::<ConnectionsState>();
    let mut form = g.get_form();
    set(&mut form, picked.to_string_lossy().into_owned());
    g.set_form(form);
    g.invoke_form_edited();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_form_round_trips_a_connection_without_changing_it() {
        let c = SavedConnection {
            name: "n".into(),
            color: "blue".into(),
            folder: "a/b".into(),
            scheme: "postgres".into(),
            host: "h".into(),
            port: "5432".into(),
            database: "d".into(),
            user: "u".into(),
            ssl_mode: "verify-ca".into(),
            ssl_root_cert: "/ca".into(),
            ssh_host: "bastion".into(),
            ssh_port: "2222".into(),
            ssh_user: "me".into(),
            ssh_key_path: "/k".into(),
            timeout_seconds: 25,
            keep_alive_seconds: Some(5),
            read_only: true,
            production: true,
            saves_password: false,
            server: "PostgreSQL 16".into(),
            ..SavedConnection::default()
        };
        let form = to_form(&c, "pw", "sshpw");
        assert_eq!(form.password.as_str(), "pw");
        assert_eq!(form.kind, 0, "postgres is the first catalogued kind");
        assert_eq!(form.ssl_mode, 3);
        assert_eq!(from_form(&form, &c), c);
    }

    #[test]
    fn a_bad_timeout_is_the_default_and_zero_is_kept() {
        let base = SavedConnection::draft();
        let mut form = to_form(&base, "", "");
        form.timeout = "abc".into();
        assert_eq!(from_form(&form, &base).timeout_seconds, 10);
        form.timeout = "".into();
        assert_eq!(from_form(&form, &base).timeout_seconds, 10);
        form.timeout = "-3".into();
        assert_eq!(from_form(&form, &base).timeout_seconds, 10);
        form.timeout = " 0 ".into();
        assert_eq!(from_form(&form, &base).timeout_seconds, 0);
    }

    #[test]
    fn an_unknown_scheme_survives_the_form() {
        let c = SavedConnection {
            scheme: "duckdb".into(),
            ..SavedConnection::default()
        };
        let form = to_form(&c, "", "");
        assert_eq!(form.kind, -1);
        assert_eq!(from_form(&form, &c).scheme, "duckdb");
    }

    fn sqlite_request(path: &std::path::Path) -> ConnectRequest {
        let conn = SavedConnection {
            scheme: "sqlite".into(),
            path: path.to_string_lossy().into_owned(),
            ..SavedConnection::default()
        };
        ConnectRequest {
            url: store::connection_url(&conn, ""),
            bastion: None,
            timeout: Some(Duration::from_secs(10)),
        }
    }

    #[test]
    fn test_reports_the_product_and_connect_keeps_the_connection() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("t.db");
        create_empty_db(&db);
        let rt = dbengine::runtime();
        match rt.block_on(open_and_probe(sqlite_request(&db), Action::Test)) {
            Ok(Outcome::Tested(info)) => assert!(info.starts_with("SQLite"), "{info}"),
            Ok(_) => panic!("a test must not keep the connection"),
            Err(e) => panic!("{e}"),
        }
        match rt.block_on(open_and_probe(sqlite_request(&db), Action::Connect)) {
            Ok(Outcome::Opened(conn)) => assert_eq!(conn.scheme(), "sqlite"),
            Ok(_) => panic!("connect must keep the connection"),
            Err(e) => panic!("{e}"),
        }
    }

    #[test]
    fn a_failed_open_says_why_without_the_url() {
        let dir = tempfile::tempdir().unwrap();
        // Port 1 on loopback: nothing listens, so this is refused, quickly.
        let conn = SavedConnection {
            scheme: "postgres".into(),
            host: "127.0.0.1".into(),
            port: "1".into(),
            user: "me".into(),
            database: "d".into(),
            ..SavedConnection::default()
        };
        let request = ConnectRequest {
            url: store::connection_url(&conn, "hunter2-secret"),
            bastion: None,
            timeout: Some(Duration::from_secs(5)),
        };
        let Err(message) = dbengine::runtime().block_on(open_and_probe(request, Action::Connect))
        else {
            panic!("nothing listens on port 1");
        };
        assert!(!message.is_empty());
        assert!(!message.contains("hunter2-secret"), "{message}");
        assert!(!message.contains("postgres://"), "{message}");
        drop(dir);
    }

    /// A SQLite file that is a database: the driver probes `schema_version` and refuses a
    /// path that is not one (an empty file is accepted by SQLite as a new database).
    fn create_empty_db(path: &std::path::Path) {
        std::fs::write(path, b"").unwrap();
    }

    #[test]
    fn kinds_follow_the_catalogue() {
        let (labels, info) = kinds();
        assert_eq!(labels.len(), CATALOG.len());
        let sqlite = CATALOG.iter().position(|d| d.scheme == "sqlite").unwrap();
        assert!(info[sqlite].is_file);
        let pg = CATALOG.iter().position(|d| d.scheme == "postgres").unwrap();
        assert!(info[pg].honours_ssl);
        assert_eq!(info[pg].default_port.as_str(), "5432");
        let es = CATALOG
            .iter()
            .position(|d| d.scheme == "elasticsearch")
            .unwrap();
        assert!(info[es].api_key && !info[pg].api_key);
        assert_eq!(info[es].default_port.as_str(), "9200");
    }
}
