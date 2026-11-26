//! The Settings window (⌘,) and what each setting does to the running app.
//!
//! Rust owns the values ([`Settings`], `settings.json`). The window is a view of them: a change
//! comes in through `set-bool` / `set-int` with the setting's key, is clamped, saved, applied at
//! once (no restart) and pushed back, so the control always shows what is really in force.

use std::rc::Rc;
use std::sync::Arc;

use dbengine::Connection;
use slint::ComponentHandle;

use crate::app::{AppWindow, QueryUi, SettingsWindow, Shell, Theme};
use crate::store::history;
use crate::store::settings::{self, Appearance, PAGE_SIZES, Settings};

fn appearance_index(a: Appearance) -> i32 {
    match a {
        Appearance::System => 0,
        Appearance::Light => 1,
        Appearance::Dark => 2,
    }
}

fn appearance_from(index: i32) -> Appearance {
    match index {
        1 => Appearance::Light,
        2 => Appearance::Dark,
        _ => Appearance::System,
    }
}

/// One change to a setting, by the key `settings.json` uses. Returns whether the key is known.
pub fn change_bool(s: &mut Settings, key: &str, value: bool) -> bool {
    match key {
        "reopen_tabs" => s.reopen_tabs = value,
        "confirm_deletions" => s.confirm_deletions = value,
        "indent_with_spaces" => s.indent_with_spaces = value,
        "show_system_schemas" => s.show_system_schemas = value,
        "mcp_enabled" => s.mcp_enabled = value,
        _ => return false,
    }
    true
}

pub fn change_int(s: &mut Settings, key: &str, value: i32) -> bool {
    let unsigned = u32::try_from(value.max(0)).unwrap_or(0);
    match key {
        "history_limit" => s.history_limit = unsigned,
        "appearance" => s.appearance = appearance_from(value),
        "keep_alive_seconds" => s.keep_alive_seconds = unsigned.min(3600),
        "font_size" => {
            s.font_size = u8::try_from(unsigned.min(255)).unwrap_or(13);
        }
        // The window offers 4 and 8 as list positions.
        "tab_width" => s.tab_width = if value == 1 { 8 } else { 4 },
        // And the page sizes as list positions too.
        "content_page_size" => {
            let Some(size) = usize::try_from(value).ok().and_then(|i| PAGE_SIZES.get(i)) else {
                return false;
            };
            s.content_page_size = *size;
        }
        "mcp_port" => s.mcp_port = u16::try_from(unsigned.min(65535)).unwrap_or(8765),
        "mcp_row_cap" => s.mcp_row_cap = unsigned.max(1),
        _ => return false,
    }
    s.clamp();
    true
}

/// The Settings window has its own `Theme` and `Palette`, so it cannot learn "dark" from the
/// system itself (a fresh window reads light). It copies what the main window resolved instead:
/// the appearance (which `--appearance` may have set, bypassing the stored setting) and what the
/// system said when the main window started, so `System` lands on the same side in both.
fn follow_main_theme(window: &SettingsWindow, ui: &AppWindow) {
    let main = ui.global::<Theme>();
    let theirs = window.global::<Theme>();
    theirs.set_appearance(main.get_appearance());
    theirs.set_system_dark(main.get_system_dark());
}

/// Applies one run of the settings to the main window and to what it drives.
pub(crate) fn apply(shell: &Rc<Shell>, ui: &AppWindow, appearance_too: bool) {
    let s = shell.settings.borrow().clone();
    if appearance_too {
        ui.global::<Theme>()
            .set_appearance(appearance_index(s.appearance));
    }
    if let Some(window) = shell.settings_window.borrow().as_ref() {
        follow_main_theme(window, ui);
    }
    ui.global::<QueryUi>()
        .set_editor_font_size(f32::from(s.font_size));
    shell.history.borrow_mut().set_cap(s.history_limit as usize);
}

/// The sidebar flag: kept on [`crate::state::AppState`] (the navigator reads it there) and told
/// to every open connection's completion cache, which keeps its own copy.
pub(crate) fn apply_show_system(shell: &Rc<Shell>) {
    let (show, conns): (bool, Vec<Arc<Connection>>) = {
        let mut state = shell.state.borrow_mut();
        state.show_system = shell.settings.borrow().show_system_schemas;
        let conns = state
            .sessions
            .iter()
            .filter_map(|s| s.conn.clone())
            .collect();
        (state.show_system, conns)
    };
    for conn in conns {
        dbengine::runtime().spawn(async move { conn.names().set_include_system(show).await });
    }
}

fn persist(shell: &Rc<Shell>) {
    if let Err(e) = settings::save(&shell.config_dir, &shell.settings.borrow()) {
        eprintln!("dbclient: could not save the settings: {e}");
    }
}

/// Sets `show_system_schemas` from outside the window (View ▸ Show System Schemas).
pub(crate) fn set_show_system(shell: &Rc<Shell>, show: bool) {
    change_bool(
        &mut shell.settings.borrow_mut(),
        "show_system_schemas",
        show,
    );
    persist(shell);
    apply_show_system(shell);
    push_window(shell);
    shell.render();
}

/// Sets `content_page_size` from outside the window (the Content footer's page-size menu).
pub(crate) fn set_content_page_size(shell: &Rc<Shell>, size: u32) {
    {
        let mut s = shell.settings.borrow_mut();
        s.content_page_size = size;
        s.clamp();
    }
    persist(shell);
    push_window(shell);
    shell.render();
}

/// Writes the settings into the Settings window's controls.
pub(crate) fn push_window(shell: &Rc<Shell>) {
    let slot = shell.settings_window.borrow();
    let Some(w) = slot.as_ref() else { return };
    let s = shell.settings.borrow();
    w.set_reopen_tabs(s.reopen_tabs);
    w.set_history_limit(i32::try_from(s.history_limit).unwrap_or(i32::MAX));
    w.set_appearance_choice(appearance_index(s.appearance));
    w.set_keep_alive_seconds(i32::try_from(s.keep_alive_seconds).unwrap_or(0));
    w.set_confirm_deletions(s.confirm_deletions);
    w.set_page_size_index(
        PAGE_SIZES
            .iter()
            .position(|size| *size == s.content_page_size)
            .unwrap_or(0) as i32,
    );
    w.set_font_size(i32::from(s.font_size));
    w.set_tab_width_index(if s.tab_width == 8 { 1 } else { 0 });
    w.set_indent_with_spaces(s.indent_with_spaces);
    w.set_show_system_schemas(s.show_system_schemas);
    w.set_mcp_enabled(s.mcp_enabled);
    w.set_mcp_port(i32::from(s.mcp_port));
    w.set_mcp_row_cap(i32::try_from(s.mcp_row_cap).unwrap_or(i32::MAX));
    let running = shell.mcp.borrow();
    match running.as_ref() {
        Some(h) => {
            w.set_mcp_endpoint(format!("http://127.0.0.1:{}/mcp", h.port).into());
            w.set_mcp_token(h.token.clone().into());
        }
        None => {
            w.set_mcp_endpoint("".into());
            w.set_mcp_token("".into());
        }
    }
    w.set_mcp_status(shell.mcp_status.borrow().clone().into());
}

/// Makes the MCP server match the settings: stopped when off, restarted (with a new token)
/// whenever it is on and something it was started with may have changed. A failed start (the
/// port is taken) leaves it stopped and says so in the window.
pub(crate) fn sync_mcp(shell: &Rc<Shell>) {
    // Stop first, so a port change can rebind and a toggle really closes the old socket.
    if let Some(running) = shell.mcp.borrow_mut().take() {
        running.stop();
    }
    let s = shell.settings.borrow().clone();
    let status = if !s.mcp_enabled {
        "The MCP server is off.".to_owned()
    } else {
        match crate::mcp::start_from_settings(&shell.config_dir, &s) {
            Ok(handle) => {
                *shell.mcp.borrow_mut() = Some(handle);
                "Running. Only connections marked as exposed are visible, read-only.".to_owned()
            }
            Err(e) => format!("The server did not start: {e}"),
        }
    };
    *shell.mcp_status.borrow_mut() = status;
    push_window(shell);
}

fn changed(shell: &Rc<Shell>, key: &str) {
    persist(shell);
    let Some(ui) = shell.ui.upgrade() else { return };
    apply(shell, &ui, key == "appearance");
    match key {
        "show_system_schemas" => apply_show_system(shell),
        "keep_alive_seconds" => crate::health::sync(shell),
        // Only an app that runs the server (not `--smoke` and friends) acts on these.
        "mcp_enabled" | "mcp_port" | "mcp_row_cap" if shell.persist_session => sync_mcp(shell),
        // The history file is trimmed now, not at the next statement.
        "history_limit" => {
            if let Err(e) = history::save(&shell.config_dir, &shell.history.borrow()) {
                eprintln!("dbclient: could not save the history: {e}");
            }
        }
        // Reopen off forgets the last session now; on, it is written when the app quits.
        "reopen_tabs" if !shell.settings.borrow().reopen_tabs => {
            crate::store::session::clear(&shell.config_dir);
        }
        _ => {}
    }
    push_window(shell);
    shell.render();
}

fn open_window(shell: &Rc<Shell>) {
    if shell.settings_window.borrow().is_none() {
        let Ok(window) = SettingsWindow::new() else {
            eprintln!("dbclient: could not build the Settings window");
            return;
        };
        if let Some(ui) = shell.ui.upgrade() {
            follow_main_theme(&window, &ui);
        }
        window.on_set_bool({
            let shell = shell.clone();
            move |key, value| {
                if change_bool(&mut shell.settings.borrow_mut(), key.as_str(), value) {
                    changed(&shell, key.as_str());
                }
            }
        });
        window.on_set_int({
            let shell = shell.clone();
            move |key, value| {
                if change_int(&mut shell.settings.borrow_mut(), key.as_str(), value) {
                    changed(&shell, key.as_str());
                }
            }
        });
        window.on_copy_text(|text| {
            if let Err(e) = arboard::Clipboard::new().and_then(|mut c| c.set_text(text.to_string()))
            {
                eprintln!("dbclient: could not copy: {e}");
            }
        });
        *shell.settings_window.borrow_mut() = Some(window);
    }
    push_window(shell);
    if let Some(window) = shell.settings_window.borrow().as_ref() {
        let _ = window.show();
    }
}

pub fn wire(ui: &AppWindow, shell: &Rc<Shell>) {
    ui.on_show_settings({
        let shell = shell.clone();
        move || open_window(&shell)
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_is_clamped_into_what_the_window_offers() {
        let mut s = Settings::default();
        assert!(change_int(&mut s, "font_size", 99));
        assert_eq!(s.font_size, 18);
        assert!(change_int(&mut s, "font_size", 2));
        assert_eq!(s.font_size, 10);
        assert!(change_int(&mut s, "tab_width", 1));
        assert_eq!(s.tab_width, 8);
        assert!(change_int(&mut s, "tab_width", 0));
        assert_eq!(s.tab_width, 4);
        assert!(change_int(&mut s, "keep_alive_seconds", 0));
        assert_eq!(s.keep_alive_seconds, 0, "0 is how keep-alive is turned off");
        assert!(change_int(&mut s, "history_limit", 0));
        assert_eq!(s.history_limit, 0, "0 keeps everything");
        assert!(change_int(&mut s, "appearance", 2));
        assert_eq!(s.appearance, Appearance::Dark);
        assert!(change_int(&mut s, "mcp_row_cap", 0));
        assert_eq!(s.mcp_row_cap, 1);
        assert!(change_int(&mut s, "content_page_size", 3));
        assert_eq!(s.content_page_size, 1000, "the list's last position");
        assert!(
            !change_int(&mut s, "content_page_size", 4),
            "not a position"
        );
        assert_eq!(s.content_page_size, 1000);
    }

    #[test]
    fn an_unknown_key_changes_nothing() {
        let mut s = Settings::default();
        assert!(!change_bool(&mut s, "nope", true));
        assert!(!change_int(&mut s, "nope", 1));
        assert_eq!(s, Settings::default());
    }

    #[test]
    fn bool_keys_land_on_their_fields() {
        let mut s = Settings::default();
        for key in [
            "reopen_tabs",
            "confirm_deletions",
            "indent_with_spaces",
            "show_system_schemas",
            "mcp_enabled",
        ] {
            let before = s.clone();
            assert!(
                change_bool(
                    &mut s,
                    key,
                    !matches!(key, "show_system_schemas" | "mcp_enabled") ^ true
                ),
                "{key}"
            );
            assert_ne!(s, before, "{key} changed something");
        }
    }
}
