//! Database ▸ Connection Privileges…: who this login is and what it may do, as label/value
//! rows. The answer for this login only; there is nothing to edit and no user list.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use dbengine::Connection;
use slint::{ComponentHandle, ModelRc, VecModel};

use crate::app::{AppWindow, InfoRow, PrivilegesUi, Shell};
use crate::bridge;
use crate::connect_ui::with_shell;

#[derive(Default)]
pub(crate) struct Controller {
    conn: RefCell<Option<Arc<Connection>>>,
    busy: Cell<bool>,
}

pub(crate) fn push_menu(shell: &Shell, ui: &AppWindow) {
    let can = shell.state.borrow().active_session().conn.is_some();
    ui.global::<PrivilegesUi>().set_can_open(can);
}

fn open(shell: &Rc<Shell>) {
    let Some((_, conn)) = shell.active_conn() else {
        return;
    };
    let title = shell.state.borrow().active_session().title.clone();
    *shell.privileges.conn.borrow_mut() = Some(conn.clone());
    shell.privileges.busy.set(true);
    let Some(ui) = shell.ui.upgrade() else { return };
    let g = ui.global::<PrivilegesUi>();
    g.set_title(format!("Connection Privileges — {title}").into());
    g.set_rows(ModelRc::new(VecModel::<InfoRow>::default()));
    g.set_failure("".into());
    g.set_empty("".into());
    g.set_busy(true);
    g.set_open(true);
    let asked = conn.clone();
    bridge::spawn(
        &ui.as_weak(),
        async move {
            let _lane = conn.lane().await;
            conn.driver().login_info().await.map_err(|e| e.to_string())
        },
        move |ui, result| {
            with_shell(|shell| {
                let c = &shell.privileges;
                if !c
                    .conn
                    .borrow()
                    .as_ref()
                    .is_some_and(|k| Arc::ptr_eq(k, &asked))
                {
                    return;
                }
                c.busy.set(false);
                let g = ui.global::<PrivilegesUi>();
                g.set_busy(false);
                match result {
                    Ok(fields) => {
                        if fields.is_empty() {
                            g.set_empty(
                                "This database has no accounts to report: nothing identifies a login here."
                                    .into(),
                            );
                        }
                        g.set_rows(ModelRc::new(VecModel::from(
                            fields
                                .into_iter()
                                .map(|f| InfoRow {
                                    label: f.label.into(),
                                    value: f.value.into(),
                                })
                                .collect::<Vec<_>>(),
                        )));
                    }
                    Err(message) => g.set_failure(message.into()),
                }
            });
        },
    );
}

pub fn wire(ui: &AppWindow, shell: &Rc<Shell>) {
    let g = ui.global::<PrivilegesUi>();
    g.on_show({
        let shell = shell.clone();
        move || open(&shell)
    });
    g.on_close({
        let shell = shell.clone();
        move || {
            *shell.privileges.conn.borrow_mut() = None;
            if let Some(ui) = shell.ui.upgrade() {
                ui.global::<PrivilegesUi>().set_open(false);
            }
        }
    });
}
