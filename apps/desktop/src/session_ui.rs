//! Session restore at the window: reopen the last tabs (not connected) at launch, write them at
//! quit, and point the connection page at a restored tab when it is shown.

use std::cell::Cell;
use std::rc::Rc;

use slint::ComponentHandle;

use crate::app::Shell;
use crate::page::Selection;
use crate::state::TabId;
use crate::state::restore::{ActiveForm, RESTORED_SENTENCE, rebuild, snapshot};
use crate::store::connections::color_index;
use crate::store::session;

#[derive(Default)]
pub struct Controller {
    /// The tab whose form was last put on the connection page (so a re-render does not undo
    /// what somebody typed).
    shown: Cell<Option<TabId>>,
}

/// Rebuilds the tabs of the last session, none of them connected. Returns how many.
pub(crate) fn restore(shell: &Rc<Shell>) -> usize {
    if !shell.settings.borrow().reopen_tabs {
        return 0;
    }
    let Some(last) = session::load(&shell.config_dir) else {
        return 0;
    };
    let page = shell.page.borrow();
    let mut state = shell.state.borrow_mut();
    rebuild(&mut state, &last, |id| {
        page.saved_by_id(id)
            .map(|c| (c.title(), color_index(&c.color)))
    });
    last.tabs.len()
}

/// Keeps the connection form in step with the tab in front. Called first on every render.
///
/// The form's fields live in the one shared page, so a Form tab that is not in front keeps what
/// it was showing in its own `restore` (saved id and draft, never a password), and the one that
/// comes to the front puts its back. A restored Object, Query or Broker tab never dials by being
/// shown: its Connect button does ([`connect_restored`]).
pub(crate) fn sync_form(shell: &Rc<Shell>) {
    use crate::state::TabKind;
    use crate::state::tabs::Restore;

    let (id, is_form, plan) = {
        let state = shell.state.borrow();
        if state.tabs.is_empty() {
            // The empty state shows no form; the page keeps what the last Form tab left on it.
            let id = state.tabs.active().id;
            drop(state);
            if let Some(prev) = shell.session.shown.replace(Some(id))
                && prev != id
            {
                stash(shell, prev);
            }
            return;
        }
        let t = state.tabs.active();
        let s = state.active_session();
        let plan = match (&t.restore, s.is_open()) {
            (Some(r), false) => Some((r.saved, r.draft.clone())),
            _ => None,
        };
        (t.id, t.kind == TabKind::Form, plan)
    };
    let prev = shell.session.shown.replace(Some(id));
    if prev == Some(id) {
        if is_form {
            follow_page(shell, id);
        }
        return;
    }
    if let Some(prev) = prev {
        stash(shell, prev);
    }
    if is_form {
        {
            let mut page = shell.page.borrow_mut();
            let (saved, draft) = plan.unwrap_or((None, None));
            match (saved.filter(|id| page.saved_by_id(id).is_some()), draft) {
                (Some(id), draft) => {
                    page.go(crate::page::Target::Saved(id));
                    if let Some(d) = draft.filter(|d| *d != page.draft) {
                        page.edit(d, String::new(), String::new());
                    }
                }
                (None, Some(draft)) => page.show_draft(draft),
                (None, None) => page.go(crate::page::Target::Quick),
            }
        }
        if let Some(ui) = shell.ui.upgrade() {
            crate::connect_ui::push_form(&ui, &shell.page.borrow());
        }
        follow_page(shell, id);
    }

    /// What a Form tab keeps while it is behind another tab.
    fn stash(shell: &Rc<Shell>, tab: TabId) {
        let record = {
            let page = shell.page.borrow();
            Restore {
                saved: match page.selection {
                    Selection::Saved(id) => Some(id),
                    _ => None,
                },
                draft: Some(page.draft.clone()),
                database: None,
            }
        };
        let mut state = shell.state.borrow_mut();
        if let Some(t) = state.tabs.get_mut(tab)
            && t.kind == TabKind::Form
        {
            t.restore = Some(record);
        }
    }
}

/// The Connect button of a restored tab that has not connected. Connect reads the connection page,
/// so the tab's connection goes there first; it then dials the way the form's Connect does (the
/// saved password, or the question for it), and joins a session already open on that database.
fn connect_restored(shell: &Rc<Shell>) {
    let plan = {
        let state = shell.state.borrow();
        let t = state.tabs.active();
        if t.kind == crate::state::TabKind::Form {
            return;
        }
        t.restore
            .as_ref()
            .map(|r| (r.saved, r.draft.clone(), r.database.clone()))
    };
    let Some((saved, draft, database)) = plan else {
        return;
    };
    {
        let mut page = shell.page.borrow_mut();
        match (saved, draft) {
            (Some(id), _) => {
                page.go(crate::page::Target::Saved(id));
                // The tab was on another database of this connection (L2c): Connect reads the
                // page, so it dials that one.
                if let Some(db) = database.filter(|d| *d != page.draft.database) {
                    let mut conn = page.draft.clone();
                    conn.database = db;
                    let (password, ssh) = (page.password.clone(), page.ssh_secret.clone());
                    page.edit(conn, password, ssh);
                }
            }
            (None, Some(draft)) => page.show_draft(draft),
            (None, None) => return,
        }
    }
    if let Some(ui) = shell.ui.upgrade() {
        crate::connect_ui::push_form(&ui, &shell.page.borrow());
    }
    crate::connect_ui::begin(shell, crate::connect_ui::Action::Connect);
}

/// What the restored tab in front says, and whether Connect is offered.
pub(crate) fn push(shell: &Shell, ui: &crate::app::AppWindow) {
    use crate::state::TabKind;
    use crate::state::sessions::Notice;

    let state = shell.state.borrow();
    let t = state.tabs.active();
    let s = state.active_session();
    // A tab with nothing to dial (an unbound Query tab) has no connection to wait for: it shows its
    // own panes.
    let waiting = !state.tabs.is_empty()
        && t.kind != TabKind::Form
        && t.restore.as_ref().is_some_and(|r| r.dialable())
        && !s.is_open();
    ui.set_show_restored(waiting);
    if !waiting {
        return;
    }
    let (text, is_error) = match &s.notice {
        Notice::Error(e) => (e.clone(), true),
        Notice::Progress(p) | Notice::Note(p) => (p.clone(), false),
        _ => (RESTORED_SENTENCE.to_owned(), false),
    };
    let g = ui.global::<crate::app::RestoredUi>();
    g.set_text(text.into());
    g.set_is_error(is_error);
    g.set_can_connect(!s.busy);
}

/// The Form tab in front takes its identity from the page: which saved connection it edits (so
/// Edit finds it) and its title, which is the connection's name once it has one.
fn follow_page(shell: &Rc<Shell>, tab: TabId) {
    let (saved, title) = {
        let page = shell.page.borrow();
        let saved = match page.selection {
            Selection::Saved(id) => Some(id),
            _ => None,
        };
        let name = page.draft.name.trim();
        let title = if !name.is_empty() {
            name.to_owned()
        } else if saved.is_some() {
            page.draft.title()
        } else {
            "New Connection".to_owned()
        };
        (saved, title)
    };
    let mut state = shell.state.borrow_mut();
    let Some((t, s)) = state.tab_and_session_mut(tab) else {
        return;
    };
    if s.title != title {
        s.title = title;
    }
    let restore = t.restore.get_or_insert_with(Default::default);
    if restore.saved != saved {
        restore.saved = saved;
    }
}

/// Writes the session (or forgets it when Reopen Tabs is off). Called only once the window is
/// really going away, which is after any unsaved-work question has been answered: a cancelled
/// quit never gets here. `--smoke` and the screenshot mode never write.
pub(crate) fn write(shell: &Rc<Shell>) {
    if !shell.persist_session {
        return;
    }
    if !shell.settings.borrow().reopen_tabs {
        session::clear(&shell.config_dir);
        return;
    }
    let form = {
        let page = shell.page.borrow();
        ActiveForm {
            saved: match page.selection {
                Selection::Saved(id) => Some(id),
                _ => None,
            },
            draft: page.draft.clone(),
        }
    };
    let snap = snapshot(&shell.state.borrow(), Some(form));
    if let Err(e) = session::save(&shell.config_dir, &snap) {
        eprintln!("dbclient: could not save the session: {e}");
    }
}

/// Closes the main window and the Settings window, which ends the event loop; `run` writes the
/// session after the loop. Only called once nothing is left to ask about.
pub(crate) fn hide_windows(shell: &Rc<Shell>) {
    if let Some(w) = shell.settings_window.borrow().as_ref() {
        let _ = w.hide();
    }
    if let Some(ui) = shell.ui.upgrade() {
        let _ = ui.hide();
    }
}

// ---- the backend: window activation, and ⌘Q ---------------------------------------------------

use slint::winit_030::{CustomApplicationHandler, EventResult, winit};

/// Hears winit's window events before Slint does. Only one matters: the window gaining focus
/// again pings every connected tab (a laptop that slept has dead sockets).
struct Activation;

impl CustomApplicationHandler for Activation {
    fn window_event(
        &mut self,
        _event_loop: &winit::event_loop::ActiveEventLoop,
        _window_id: winit::window::WindowId,
        _winit_window: Option<&winit::window::Window>,
        _slint_window: Option<&slint::Window>,
        event: &winit::event::WindowEvent,
    ) -> EventResult {
        if matches!(event, winit::event::WindowEvent::Focused(true)) {
            crate::connect_ui::with_shell(crate::health::ping_all);
        }
        EventResult::Propagate
    }
}

/// Selects the winit backend with the [`Activation`] handler. Before the first window.
pub fn install_backend() -> Result<(), Box<dyn std::error::Error>> {
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .with_winit_custom_application_handler(Activation)
        .select()?;
    #[cfg(target_os = "macos")]
    quit::intercept_terminate();
    Ok(())
}

/// ⌘Q on a Mac.
///
/// winit's macOS application delegate implements `applicationDidFinishLaunching:` and
/// `applicationWillTerminate:` and nothing that can say no: the App menu's Quit sends
/// `terminate:`, which closes the windows *without* asking them and exits, so the window's
/// `on_close_requested` never hears about it. This adds `applicationShouldTerminate:` to winit's
/// delegate class, answering through the same question the close button asks.
#[cfg(target_os = "macos")]
mod quit {
    use objc2::ffi::class_addMethod;
    use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
    use objc2::sel;

    const TERMINATE_CANCEL: usize = 0;
    const TERMINATE_NOW: usize = 1;

    extern "C-unwind" fn should_terminate(
        _this: *mut AnyObject,
        _cmd: Sel,
        _sender: *mut AnyObject,
    ) -> usize {
        let mut answer = TERMINATE_NOW;
        crate::connect_ui::with_shell(|shell| {
            if crate::editing::request_quit(shell) {
                // Nothing is at stake: the process is about to end without returning to `run`.
                crate::session_ui::write(shell);
            } else {
                answer = TERMINATE_CANCEL;
            }
        });
        answer
    }

    pub fn intercept_terminate() {
        let Some(class) = AnyClass::get(c"WinitApplicationDelegate") else {
            eprintln!("dbclient: no application delegate to ask before ⌘Q; File ▸ Quit still asks");
            return;
        };
        // `Q@:@`: returns NSUInteger; takes self, _cmd and the sender.
        let imp: Imp = unsafe {
            std::mem::transmute::<
                extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> usize,
                Imp,
            >(should_terminate)
        };
        let added = unsafe {
            class_addMethod(
                class as *const AnyClass as *mut AnyClass,
                sel!(applicationShouldTerminate:),
                imp,
                c"Q@:@".as_ptr(),
            )
        };
        if !added.as_bool() {
            eprintln!("dbclient: could not hook ⌘Q; File ▸ Quit still asks");
        }
    }
}

pub fn wire(ui: &crate::app::AppWindow, shell: &Rc<Shell>) {
    ui.global::<crate::app::RestoredUi>().on_connect({
        let shell = shell.clone();
        move || connect_restored(&shell)
    });
}
