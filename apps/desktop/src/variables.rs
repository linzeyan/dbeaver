//! Database ▸ Server Variables…: every setting the server runs with, read-only, with a filter.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use dbconn::{VariableInfo, VariableScope};
use dbengine::Connection;
use slint::{ComponentHandle, ModelRc, VecModel};

use crate::app::{AppWindow, Shell, VarRow, VariablesUi};
use crate::bridge;
use crate::connect_ui::with_shell;

#[derive(Default)]
pub(crate) struct Controller {
    conn: RefCell<Option<Arc<Connection>>>,
    all: RefCell<Vec<VariableInfo>>,
    filter: RefCell<String>,
    busy: Cell<bool>,
    failure: RefCell<String>,
}

pub(crate) fn push_menu(shell: &Shell, ui: &AppWindow) {
    let can = shell
        .state
        .borrow()
        .tabs
        .active()
        .conn
        .as_ref()
        .is_some_and(|c| c.driver().capabilities().reports_variables);
    ui.global::<VariablesUi>().set_can_open(can);
}

/// The variables whose name or value contains `filter`, case-insensitively.
pub fn matching<'a>(all: &'a [VariableInfo], filter: &str) -> Vec<&'a VariableInfo> {
    let f = filter.trim().to_lowercase();
    all.iter()
        .filter(|v| {
            f.is_empty()
                || v.name.to_lowercase().contains(&f)
                || v.value.to_lowercase().contains(&f)
        })
        .collect()
}

fn project(shell: &Shell) {
    let Some(ui) = shell.ui.upgrade() else { return };
    let c = &shell.variables;
    let g = ui.global::<VariablesUi>();
    let all = c.all.borrow();
    let shown = matching(&all, &c.filter.borrow());
    g.set_count(format!("{} of {} variables", shown.len(), all.len()).into());
    g.set_rows(ModelRc::new(VecModel::from(
        shown
            .into_iter()
            .map(|v| VarRow {
                name: v.name.as_str().into(),
                value: v.value.as_str().into(),
                scope: match v.scope {
                    VariableScope::Server => "Server",
                    VariableScope::Session => "Session",
                }
                .into(),
            })
            .collect::<Vec<_>>(),
    )));
    g.set_busy(c.busy.get());
    g.set_failure(c.failure.borrow().as_str().into());
}

fn open(shell: &Rc<Shell>) {
    let Some((_, conn)) = shell.active_conn() else {
        return;
    };
    if !conn.driver().capabilities().reports_variables {
        return;
    }
    let title = shell.state.borrow().tabs.active().title.clone();
    let c = &shell.variables;
    *c.conn.borrow_mut() = Some(conn.clone());
    c.all.borrow_mut().clear();
    c.filter.borrow_mut().clear();
    c.failure.borrow_mut().clear();
    c.busy.set(true);
    let Some(ui) = shell.ui.upgrade() else { return };
    let g = ui.global::<VariablesUi>();
    g.set_title(format!("Server Variables — {title}").into());
    g.set_open(true);
    project(shell);
    let asked = conn.clone();
    bridge::spawn(
        &ui.as_weak(),
        async move {
            let _lane = conn.lane().await;
            conn.driver().variables().await.map_err(|e| e.to_string())
        },
        move |_ui, result| {
            with_shell(|shell| {
                let c = &shell.variables;
                if !c
                    .conn
                    .borrow()
                    .as_ref()
                    .is_some_and(|k| Arc::ptr_eq(k, &asked))
                {
                    return;
                }
                c.busy.set(false);
                match result {
                    Ok(list) => *c.all.borrow_mut() = list,
                    Err(message) => *c.failure.borrow_mut() = message,
                }
                project(shell);
            });
        },
    );
}

pub fn wire(ui: &AppWindow, shell: &Rc<Shell>) {
    let g = ui.global::<VariablesUi>();
    g.on_show({
        let shell = shell.clone();
        move || open(&shell)
    });
    g.on_filter_edited({
        let shell = shell.clone();
        move |t| {
            *shell.variables.filter.borrow_mut() = t.to_string();
            project(&shell);
        }
    });
    g.on_close({
        let shell = shell.clone();
        move || {
            *shell.variables.conn.borrow_mut() = None;
            if let Some(ui) = shell.ui.upgrade() {
                ui.global::<VariablesUi>().set_open(false);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(name: &str, value: &str) -> VariableInfo {
        VariableInfo {
            name: name.into(),
            value: value.into(),
            scope: VariableScope::Server,
        }
    }

    #[test]
    fn the_filter_matches_name_or_value_without_case() {
        let all = [v("max_connections", "100"), v("TimeZone", "UTC")];
        assert_eq!(matching(&all, "").len(), 2);
        assert_eq!(matching(&all, "MAX")[0].name, "max_connections");
        assert_eq!(matching(&all, "utc")[0].name, "TimeZone");
        assert!(matching(&all, "nothing").is_empty());
    }
}
