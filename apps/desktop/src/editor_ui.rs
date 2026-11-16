//! The Query editor's behaviour on the UI thread: completion, Format, the history and favorites
//! panel, and what the Plan view shows. The rules that need no window are in `editor`,
//! `state::plan` and `store::{history, favorites}` and are tested there.
//!
//! Completion in one paragraph: typing (or ⌃Space) restarts a 120 ms timer; when it fires the
//! caret is read and `ops::complete::offers` runs on the tokio runtime (it takes no lane: `Names`
//! has its own locks). The answer carries a generation and the text it was asked about, and is
//! dropped if either is stale. Accepting replaces `Completion::span` (characters) through
//! [`EditorHandle::replace`].

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use dbengine::Connection;
use dbengine::ops::complete::{self, Kind};
use dbsql::Span;
use slint::{ComponentHandle, Model, ModelRc, Timer, TimerMode, VecModel};
use uuid::Uuid;

use crate::app::{AppWindow, FavRow, HistRow, PlanRow, QueryUi, Shell, SuggestRow};
use crate::connect_ui::with_shell;
use crate::content::Generation;
use crate::editor::{EditorHandle, UiEditor};
use crate::query::{Key, active};
use crate::state::plan::PlanLine;
use crate::state::query::{quote_statement, slice_chars, statement_to_run};
use crate::state::{SessionId, TabId, TabKind, ViewTab};
use crate::store::{favorites, history};

/// How long typing must pause before the catalog is asked.
pub const DEBOUNCE: Duration = Duration::from_millis(120);

/// Most history rows put into the panel's model (the file keeps its own cap).
const PANEL_ROWS: usize = 500;

struct Offer {
    /// What the editor held when the question was asked.
    text: String,
    /// Characters the accepted suggestion replaces.
    span: Span,
    inserts: Vec<String>,
}

#[derive(Default)]
pub struct Controller {
    suggestions: Rc<VecModel<SuggestRow>>,
    offer: RefCell<Option<Offer>>,
    generation: Generation,
    timer: Timer,
    forced: Cell<bool>,
    hist_rows: Rc<VecModel<HistRow>>,
    fav_rows: Rc<VecModel<FavRow>>,
    plan_rows: Rc<VecModel<PlanRow>>,
    hist_filter: RefCell<String>,
    /// What "Save as Favorite…" will save, fixed when the name field opens.
    fav_pending: RefCell<String>,
    /// The server product per session, asked once per connection (`ServerInfo.product`).
    products: RefCell<HashMap<SessionId, (Arc<Connection>, String)>>,
    plans: RefCell<HashMap<Key, Vec<PlanLine>>>,
}

impl Controller {
    pub(crate) fn set_plan(&self, key: Key, lines: Vec<PlanLine>) {
        self.plans.borrow_mut().insert(key, lines);
    }

    /// The Query tab was bound to another connection: a suggestion still being worked out was
    /// asked of the old one.
    pub(crate) fn rebound(&self) {
        self.generation.bump();
        *self.offer.borrow_mut() = None;
    }

    pub(crate) fn clear_plan(&self, key: Key) {
        self.plans.borrow_mut().remove(&key);
    }

    pub(crate) fn cached_product(
        &self,
        session: SessionId,
        conn: &Arc<Connection>,
    ) -> Option<String> {
        self.products
            .borrow()
            .get(&session)
            .filter(|(c, _)| Arc::ptr_eq(c, conn))
            .map(|(_, p)| p.clone())
    }

    pub(crate) fn cache_product(&self, session: SessionId, conn: Arc<Connection>, product: String) {
        self.products.borrow_mut().insert(session, (conn, product));
    }
}

fn kind_label(kind: Kind) -> &'static str {
    match kind {
        Kind::Keyword => "keyword",
        Kind::Schema => "schema",
        Kind::Relation => "relation",
        Kind::Column => "column",
        Kind::Local => "local",
    }
}

fn editor(shell: &Rc<Shell>) -> UiEditor {
    UiEditor {
        ui: shell.ui.clone(),
    }
}

/// The character before `caret`, if any.
fn char_before(text: &str, caret: u32) -> Option<char> {
    caret
        .checked_sub(1)
        .and_then(|i| text.chars().nth(i as usize))
}

// ---- completion -------------------------------------------------------------------------------

fn close_popup(shell: &Rc<Shell>) {
    let ctl = &shell.editor;
    ctl.generation.bump();
    ctl.timer.stop();
    *ctl.offer.borrow_mut() = None;
    if let Some(ui) = shell.ui.upgrade() {
        let g = ui.global::<QueryUi>();
        if g.get_suggest_open() {
            g.set_suggest_open(false);
        }
    }
}

/// Typing happened (or ⌃Space was pressed): ask after the debounce.
fn schedule(shell: &Rc<Shell>, forced: bool) {
    let (_, conn, view) = active(shell);
    let usable = view == ViewTab::Query && conn.is_some_and(|c| c.dialect().is_some());
    if !usable {
        return;
    }
    let ctl = &shell.editor;
    if forced {
        ctl.forced.set(true);
    }
    let shell = shell.clone();
    ctl.timer.start(TimerMode::SingleShot, DEBOUNCE, move || {
        let forced = shell.editor.forced.replace(false);
        request(&shell, forced);
    });
}

fn request(shell: &Rc<Shell>, forced: bool) {
    let (key, conn, view) = active(shell);
    let Some(conn) = conn else { return };
    if view != ViewTab::Query || conn.dialect().is_none() {
        return;
    }
    let ed = editor(shell);
    let (text, caret) = (ed.text(), ed.caret());
    let open = shell.editor.offer.borrow().is_some();
    // Typed, not asked for: only a `.` starts it, and only a name being typed keeps it going.
    if !forced && !open && char_before(&text, caret) != Some('.') {
        return;
    }
    let number = shell.editor.generation.bump();
    let ui = shell.ui.clone();
    dbengine::runtime().spawn(async move {
        let answer = complete::offers(&conn, &text, caret).await;
        let _ = ui.upgrade_in_event_loop(move |_| {
            with_shell(|shell| arrived(shell, key, number, text, caret, forced, answer))
        });
    });
}

fn arrived(
    shell: &Rc<Shell>,
    key: Key,
    number: u64,
    asked_text: String,
    asked_caret: u32,
    forced: bool,
    answer: complete::Offers,
) {
    if !shell.editor.generation.is_current(number) {
        return;
    }
    let (now_key, _, view) = active(shell);
    let ed = editor(shell);
    if now_key != key
        || view != ViewTab::Query
        || ed.text() != asked_text
        || ed.caret() != asked_caret
    {
        return;
    }
    let after_dot = char_before(&asked_text, asked_caret) == Some('.');
    let typing_a_name = answer.span.start != answer.span.end;
    if answer.suggestions.is_empty() || (!forced && !after_dot && !typing_a_name) {
        close_popup(shell);
        return;
    }
    let rows: Vec<SuggestRow> = answer
        .suggestions
        .iter()
        .map(|s| SuggestRow {
            label: s.label.as_str().into(),
            detail: s.detail.as_str().into(),
            kind: kind_label(s.kind).into(),
        })
        .collect();
    shell.editor.suggestions.set_vec(rows);
    *shell.editor.offer.borrow_mut() = Some(Offer {
        text: asked_text,
        span: answer.span,
        inserts: answer.suggestions.into_iter().map(|s| s.insert).collect(),
    });
    if let Some(ui) = shell.ui.upgrade() {
        let g = ui.global::<QueryUi>();
        g.set_suggest_index(0);
        g.set_suggest_open(true);
    }
}

fn accept_suggestion(shell: &Rc<Shell>, index: i32) {
    let offer = shell.editor.offer.borrow_mut().take();
    close_popup(shell);
    let Some(offer) = offer else { return };
    let ed = editor(shell);
    // The text moved on while the answer was on screen: the span no longer means anything.
    if ed.text() != offer.text {
        return;
    }
    let Some(insert) = usize::try_from(index)
        .ok()
        .and_then(|i| offer.inserts.get(i))
    else {
        return;
    };
    crate::editor::accept(&ed, offer.span, insert);
}

// ---- format -----------------------------------------------------------------------------------

/// The statement ⌘R would run, as a character span, for the active connection.
pub(crate) fn target_span(shell: &Rc<Shell>) -> Option<(String, Span)> {
    let (_, conn, _) = active(shell);
    let conn = conn?;
    let ed = editor(shell);
    let text = ed.text();
    let (start, end) = ed.selection();
    let span = statement_to_run(
        &text,
        Some(start..end),
        dbsql::for_scheme(conn.scheme()),
        conn.dialect().is_some(),
    )?;
    Some((text, span))
}

fn format_target(shell: &Rc<Shell>) {
    let (_, conn, view) = active(shell);
    if view != ViewTab::Query || !conn.is_some_and(|c| c.dialect().is_some()) {
        return;
    }
    let Some((text, span)) = target_span(shell) else {
        return;
    };
    let formatted = dbsql::format(slice_chars(&text, &span));
    if formatted != slice_chars(&text, &span) {
        close_popup(shell);
        editor(shell).replace((span.start, span.end), &formatted);
    }
}

// ---- history ----------------------------------------------------------------------------------

/// Records one statement. `tab` says whose scheme and label it carries.
#[allow(clippy::too_many_arguments)]
pub(crate) fn record(
    shell: &Rc<Shell>,
    tab: TabId,
    statement: &str,
    origin: history::Origin,
    ms: u64,
    rows: Option<u64>,
    error: Option<String>,
) {
    let (scheme, label, connection) = {
        let state = shell.state.borrow();
        match state.session_of(tab) {
            Some(t) => (
                t.conn
                    .as_ref()
                    .map(|c| c.scheme().to_owned())
                    .unwrap_or_default(),
                t.title.clone(),
                t.saved.map(|id| id.to_string()),
            ),
            None => return,
        }
    };
    let now = history::now();
    let mut h = shell.history.borrow_mut();
    h.record(history::Entry {
        statement: statement.to_owned(),
        origin,
        scheme,
        connection_label: label,
        connection,
        started_at: now.saturating_sub(ms / 1000),
        ms,
        rows,
        error,
    });
    if let Err(e) = history::save(&shell.config_dir, &h) {
        eprintln!("dbclient: could not save the history: {e}");
    }
}

fn history_meta(e: &history::Entry, now: u64) -> String {
    let mut parts = vec![history::age(e.started_at, now), e.connection_label.clone()];
    parts.push(format!("{} ms", e.ms));
    if let Some(rows) = e.rows {
        parts.push(format!("{rows} row{}", if rows == 1 { "" } else { "s" }));
    }
    if let Some(error) = &e.error {
        parts.push(error.lines().next().unwrap_or("").to_owned());
    }
    parts.join(" · ")
}

/// Tab and Shift+Tab in the editor, by the Editor settings.
fn indent(shell: &Rc<Shell>, outdent: bool) {
    let (width, spaces) = {
        let s = shell.settings.borrow();
        (usize::from(s.tab_width), s.indent_with_spaces)
    };
    let ed = editor(shell);
    let text = ed.text();
    let edit = crate::editor::indent_edit(&text, ed.selection(), outdent, width, spaces);
    if edit.with.is_empty() && edit.span.0 == edit.span.1 {
        return;
    }
    ed.replace(edit.span, &edit.with);
    ed.set_selection(edit.selection.0, edit.selection.1);
    // A typed change: completion and the buffer hear about it as they do for a keystroke.
    schedule(shell, false);
}

pub(crate) fn insert_at_caret(shell: &Rc<Shell>, text: &str) {
    let ed = editor(shell);
    let caret = ed.caret();
    ed.replace((caret, caret), text);
}

/// Where a library entry's SQL goes when the tab in front is not a Query tab.
enum Home {
    /// The active tab's connection (a favorite has only a scheme to go by).
    Active,
    /// The connection a history entry ran on: a tab on it while it still exists, else a tab with
    /// no connection (L2c), whose picker binds one.
    Connection(Option<Uuid>),
}

/// The library is shared by every tab, so inserting cannot assume an editor is on screen: the
/// active Query tab takes the SQL at its caret, any other tab gets a new Query tab holding it.
fn insert_sql(shell: &Rc<Shell>, sql: &str, home: Home) {
    let in_query = {
        let state = shell.state.borrow();
        !state.tabs.is_empty() && state.tabs.active().kind == TabKind::Query
    };
    if in_query {
        insert_at_caret(shell, sql);
        return;
    }
    // A connection that is already open takes the tab directly, so the tab is numbered as the
    // connection's next one; one that is not goes through the picker's path below.
    let open = match home {
        Home::Connection(Some(id)) => {
            let default = shell
                .page
                .borrow()
                .saved_by_id(&id)
                .map(|c| c.database.clone());
            default.and_then(|db| shell.state.borrow().sessions.find_open(Some(id), &db))
        }
        _ => None,
    };
    let tab = {
        let mut state = shell.state.borrow_mut();
        let tab = match (&home, open) {
            (_, Some(session)) => state.new_query_tab(session),
            (Home::Active, None) => state.new_query_tab_on_active(),
            (Home::Connection(_), None) => state.new_unbound_query_tab(),
        };
        if let Some(t) = state.tabs.get_mut(tab) {
            t.query.active_mut().text = sql.to_owned();
        }
        tab
    };
    shell.render();
    // Binding goes through the Query tab's own picker path, which connects (and asks for the
    // password), so the SQL is already in the tab when that settles.
    if let (Home::Connection(Some(id)), None) = (home, open)
        && shell.page.borrow().saved_by_id(&id).is_some()
    {
        crate::query_target::choose(shell, tab, crate::query_target::Target::Connection(id));
    }
}

/// Stores the panel's open state and width, which the window changes by itself (the toolbar
/// button, the close icon, dragging the edge).
fn persist_library(shell: &Rc<Shell>) {
    let Some(ui) = shell.ui.upgrade() else { return };
    let g = ui.global::<QueryUi>();
    let (open, width) = (g.get_history_open(), g.get_library_width().round() as u32);
    let mut settings = shell.settings.borrow_mut();
    let width = width.clamp(
        *crate::store::settings::LIBRARY_WIDTH_RANGE.start(),
        *crate::store::settings::LIBRARY_WIDTH_RANGE.end(),
    );
    if settings.sql_library_open == open && settings.sql_library_width == width {
        return;
    }
    settings.sql_library_open = open;
    settings.sql_library_width = width;
    if let Err(e) = crate::store::settings::save(&shell.config_dir, &settings) {
        eprintln!("dbclient: could not save the settings: {e}");
    }
}

// ---- projection -------------------------------------------------------------------------------

fn same<T: Clone + PartialEq + 'static>(model: &VecModel<T>, rows: Vec<T>) {
    let equal = model.row_count() == rows.len()
        && rows
            .iter()
            .enumerate()
            .all(|(i, r)| model.row_data(i).as_ref() == Some(r));
    if !equal {
        model.set_vec(rows);
    }
}

/// Everything the editor's neighbours show: what the toolbar may do, the panel, the plan.
pub(crate) fn push(shell: &Rc<Shell>) {
    let Some(ui) = shell.ui.upgrade() else { return };
    let g = ui.global::<QueryUi>();
    let ctl = &shell.editor;
    let (key, conn, view) = active(shell);
    let dialect = conn.as_ref().and_then(|c| c.dialect());
    g.set_can_format(dialect.is_some());
    g.set_can_explain(dialect.is_some_and(|d| d.explain_prefix.is_some()));

    // A popup belongs to the buffer it was asked in.
    if g.get_suggest_open() && (view != ViewTab::Query || ctl.offer.borrow().is_none()) {
        close_popup(shell);
    }

    let plan = ctl.plans.borrow().get(&key).cloned();
    g.set_has_plan(plan.is_some());
    if plan.is_none() {
        g.set_showing_plan(false);
    }
    same(
        &ctl.plan_rows,
        plan.unwrap_or_default()
            .into_iter()
            .map(|l| PlanRow {
                indent: l.indent as i32,
                label: l.label.as_str().into(),
                detail: l.detail.as_str().into(),
                figures: l.figures.as_str().into(),
            })
            .collect(),
    );
    g.set_plan_rows(ModelRc::from(ctl.plan_rows.clone()));
    g.set_suggestions(ModelRc::from(ctl.suggestions.clone()));

    if !g.get_history_open() {
        return;
    }
    let now = history::now();
    let needle = ctl.hist_filter.borrow().clone();
    {
        let h = shell.history.borrow();
        same(
            &ctl.hist_rows,
            h.filter(&needle)
                .into_iter()
                .take(PANEL_ROWS)
                .map(|(index, e)| HistRow {
                    index: index as i32,
                    text: quote_statement(&e.statement).as_str().into(),
                    meta: history_meta(e, now).as_str().into(),
                    failed: e.error.is_some(),
                })
                .collect(),
        );
    }
    g.set_hist_rows(ModelRc::from(ctl.hist_rows.clone()));
    let scheme = conn.as_ref().map(|c| c.scheme()).unwrap_or("").to_owned();
    g.set_fav_scheme(scheme.as_str().into());
    {
        let f = shell.favorites.borrow();
        let needle = needle.trim().to_lowercase();
        same(
            &ctl.fav_rows,
            f.for_scheme(&scheme)
                .into_iter()
                .filter(|f| {
                    needle.is_empty()
                        || f.name.to_lowercase().contains(&needle)
                        || f.text.to_lowercase().contains(&needle)
                })
                .map(|f| FavRow {
                    id: f.id.as_str().into(),
                    name: f.name.as_str().into(),
                    text: quote_statement(&f.text).as_str().into(),
                })
                .collect(),
        );
    }
    g.set_fav_rows(ModelRc::from(ctl.fav_rows.clone()));
}

// ---- wiring -----------------------------------------------------------------------------------

fn save_favorites(shell: &Rc<Shell>) {
    if let Err(e) = favorites::save(&shell.config_dir, &shell.favorites.borrow()) {
        eprintln!("dbclient: could not save the favorites: {e}");
    }
}

pub fn wire(ui: &AppWindow, shell: &Rc<Shell>) {
    let g = ui.global::<QueryUi>();
    g.set_suggestions(ModelRc::from(shell.editor.suggestions.clone()));
    g.set_plan_rows(ModelRc::from(shell.editor.plan_rows.clone()));
    g.set_hist_rows(ModelRc::from(shell.editor.hist_rows.clone()));
    g.set_fav_rows(ModelRc::from(shell.editor.fav_rows.clone()));
    {
        let s = shell.settings.borrow();
        g.set_history_open(s.sql_library_open);
        g.set_library_width(s.sql_library_width as f32);
    }

    g.on_indent({
        let shell = shell.clone();
        move |outdent| indent(&shell, outdent)
    });
    g.on_typed({
        let shell = shell.clone();
        move || schedule(&shell, false)
    });
    g.on_complete_request({
        let shell = shell.clone();
        move || schedule(&shell, true)
    });
    ui.on_complete_query({
        let shell = shell.clone();
        move || schedule(&shell, true)
    });
    g.on_suggest_accept({
        let shell = shell.clone();
        move |i| accept_suggestion(&shell, i)
    });
    g.on_suggest_close({
        let shell = shell.clone();
        move || close_popup(&shell)
    });
    // The caret left the name being completed without typing: the popup would otherwise keep
    // Return for itself.
    g.on_caret_moved({
        let shell = shell.clone();
        move || {
            let inside = {
                let offer = shell.editor.offer.borrow();
                let Some(offer) = offer.as_ref() else { return };
                let ed = editor(&shell);
                if ed.text() != offer.text {
                    return;
                }
                let caret = ed.caret();
                caret >= offer.span.start && caret <= offer.span.end
            };
            if !inside {
                close_popup(&shell);
            }
        }
    });

    g.on_format({
        let shell = shell.clone();
        move || format_target(&shell)
    });
    ui.on_format_query({
        let shell = shell.clone();
        move || format_target(&shell)
    });
    g.on_explain({
        let shell = shell.clone();
        move || crate::query::explain(&shell)
    });
    ui.on_explain_query({
        let shell = shell.clone();
        move || crate::query::explain(&shell)
    });

    g.on_danger_confirm({
        let shell = shell.clone();
        move || crate::query::danger_answer(&shell, true)
    });
    g.on_danger_cancel({
        let shell = shell.clone();
        move || crate::query::danger_answer(&shell, false)
    });

    let toggle = {
        let shell = shell.clone();
        move || {
            if let Some(ui) = shell.ui.upgrade() {
                let g = ui.global::<QueryUi>();
                g.set_history_open(!g.get_history_open());
            }
            persist_library(&shell);
            push(&shell);
        }
    };
    ui.on_toggle_history(toggle);
    // Opened, closed or resized by the panel itself.
    g.on_panel_toggled({
        let shell = shell.clone();
        move || {
            persist_library(&shell);
            push(&shell);
        }
    });
    g.on_hist_filter_changed({
        let shell = shell.clone();
        move |text| {
            *shell.editor.hist_filter.borrow_mut() = text.to_string();
            push(&shell);
        }
    });
    g.on_hist_insert({
        let shell = shell.clone();
        move |index| {
            let entry = usize::try_from(index)
                .ok()
                .and_then(|i| shell.history.borrow().entries().get(i).cloned());
            if let Some(e) = entry {
                let id = e
                    .connection
                    .as_deref()
                    .and_then(|s| Uuid::parse_str(s).ok());
                insert_sql(&shell, &e.statement, Home::Connection(id));
            }
        }
    });
    g.on_fav_insert({
        let shell = shell.clone();
        move |id| {
            let text = shell
                .favorites
                .borrow()
                .all()
                .iter()
                .find(|f| f.id == id.as_str())
                .map(|f| f.text.clone());
            if let Some(text) = text {
                insert_sql(&shell, &text, Home::Active);
            }
        }
    });
    g.on_fav_begin_save({
        let shell = shell.clone();
        move || {
            let Some((text, span)) = target_span(&shell) else {
                return;
            };
            let statement = slice_chars(&text, &span).to_owned();
            let name: String = statement
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(40)
                .collect();
            *shell.editor.fav_pending.borrow_mut() = statement;
            if let Some(ui) = shell.ui.upgrade() {
                let g = ui.global::<QueryUi>();
                g.set_fav_default_name(name.as_str().into());
                g.set_fav_mode(1);
            }
        }
    });
    g.on_fav_begin_rename({
        let shell = shell.clone();
        move |id| {
            let name = shell
                .favorites
                .borrow()
                .all()
                .iter()
                .find(|f| f.id == id.as_str())
                .map(|f| f.name.clone());
            if let (Some(name), Some(ui)) = (name, shell.ui.upgrade()) {
                let g = ui.global::<QueryUi>();
                g.set_fav_default_name(name.as_str().into());
                g.set_fav_edit_id(id);
                g.set_fav_mode(2);
            }
        }
    });
    g.on_fav_commit({
        let shell = shell.clone();
        move |name| {
            let Some(ui) = shell.ui.upgrade() else {
                return true;
            };
            let g = ui.global::<QueryUi>();
            let ok = match g.get_fav_mode() {
                1 => {
                    let (_, conn, _) = active(&shell);
                    let scheme = conn.map(|c| c.scheme().to_owned()).unwrap_or_default();
                    let text = shell.editor.fav_pending.borrow().clone();
                    shell
                        .favorites
                        .borrow_mut()
                        .add(name.as_str(), &scheme, &text)
                        .is_some()
                }
                2 => shell
                    .favorites
                    .borrow_mut()
                    .rename(g.get_fav_edit_id().as_str(), name.as_str()),
                _ => true,
            };
            if ok {
                save_favorites(&shell);
                // Not now: this runs inside the name field, and the redraw replaces that field.
                let shell = shell.clone();
                Timer::single_shot(Duration::ZERO, move || push(&shell));
            }
            ok
        }
    });
    g.on_fav_delete({
        let shell = shell.clone();
        move |id| {
            if shell.favorites.borrow_mut().delete(id.as_str()) {
                save_favorites(&shell);
                push(&shell);
            }
        }
    });
}
