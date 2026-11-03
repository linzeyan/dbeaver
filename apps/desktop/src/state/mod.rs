//! Application state. Plain Rust: the `.slint` side only ever sees a projection of it.

pub mod broker;
pub mod clipboard_fmt;
pub mod ddl;
pub mod edits;
pub mod find;
pub mod history_nav;
pub mod navigator;
pub mod plan;
pub mod query;
pub mod quickopen;
pub mod restore;
pub mod safety;
pub mod structure;
pub mod tabs;
pub mod transfer;

pub use tabs::{TabId, Tabs, ViewTab};

#[derive(Debug, Default)]
pub struct AppState {
    pub tabs: Tabs,
    /// Whether the navigator draws the engine's own schemas. View ▸ Show System Schemas.
    pub show_system: bool,
}

impl AppState {
    pub fn new() -> Self {
        AppState {
            tabs: Tabs::new(),
            show_system: false,
        }
    }

    /// Whether "Close Tab" can do anything: the last tab is never closed.
    pub fn can_close_tab(&self) -> bool {
        self.tabs.len() > 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_tab_is_unavailable_on_the_last_tab_only() {
        let mut state = AppState::new();
        assert!(!state.can_close_tab());
        state.tabs.add();
        assert!(state.can_close_tab());
    }
}
