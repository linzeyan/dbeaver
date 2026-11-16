//! Session restore at the window: reopen the last tabs (not connected) at launch, write them at
//! quit, and point the connection page at a restored tab when it is shown.

use std::cell::Cell;
use std::rc::Rc;

use slint::ComponentHandle;

use crate::app::Shell;
use crate::page::Selection;
use crate::state::TabId;
use crate::state::restore::{ActiveForm, rebuild, snapshot};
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

/// When the active tab is a restored one that has not connected, puts its connection (the saved
/// row, or the draft without a password) on the connection page. Once per activation. An Object,
/// Query or Broker tab then dials it too, asking for the password the way Connect does: its
/// content cannot be shown otherwise.
pub(crate) fn show_restored_form(shell: &Rc<Shell>) {
    let (id, plan, dial) = {
        let state = shell.state.borrow();
        let t = state.tabs.active();
        let s = state.active_session();
        let plan = match (&t.restore, s.conn.is_some() || s.broker.is_some()) {
            (Some(r), false) => Some((r.saved, r.draft.clone())),
            _ => None,
        };
        let dial = t.kind != crate::state::TabKind::Form
            && !s.busy
            && t.restore.as_ref().is_some_and(|r| r.dialable());
        (t.id, plan, dial)
    };
    if shell.session.shown.replace(Some(id)) == Some(id) {
        return;
    }
    let Some((saved, draft)) = plan else { return };
    {
        let mut page = shell.page.borrow_mut();
        match (saved, draft) {
            (Some(id), _) => page.go(crate::page::Target::Saved(id)),
            (None, Some(draft)) => page.show_draft(draft),
            (None, None) => return,
        }
    }
    if let Some(ui) = shell.ui.upgrade() {
        crate::connect_ui::push_form(&ui, &shell.page.borrow());
    }
    if dial {
        // After this render: Connect renders again, and may open the password question.
        let shell = shell.clone();
        slint::Timer::single_shot(std::time::Duration::ZERO, move || {
            crate::connect_ui::begin(&shell, crate::connect_ui::Action::Connect)
        });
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

pub fn wire(_ui: &crate::app::AppWindow, _shell: &Rc<Shell>) {}
