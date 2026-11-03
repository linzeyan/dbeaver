//! Database ▸ Server Processes…: the server's own list of what is running, with Cancel Query
//! and Terminate where the driver allows them (`capabilities().server_processes`).
//!
//! Neither the list nor `end_process` takes `Connection::lane()`. The usual reason to open this
//! sheet is a statement that is holding the lane; waiting for it would defeat the purpose, in
//! the way `cancel` must not wait either.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use dbconn::{EndProcess, ProcessInfo};
use dbengine::Connection;
use slint::{ComponentHandle, ModelRc, Timer, TimerMode, VecModel};

use crate::app::{AppWindow, ProcRow, ProcessesUi, Shell};
use crate::bridge;
use crate::connect_ui::with_shell;

#[derive(Default)]
pub(crate) struct Controller {
    conn: RefCell<Option<Arc<Connection>>>,
    rows: RefCell<Vec<ProcessInfo>>,
    /// The id of this session, where the driver can say it (PostgreSQL, MySQL).
    mine: RefCell<Option<String>>,
    /// The selection is the process id, not the row index: a refresh may reorder the rows.
    selected: RefCell<Option<String>>,
    busy: Cell<bool>,
    auto: Cell<bool>,
    confirm: Cell<i32>,
    failure: RefCell<String>,
    notice: RefCell<String>,
    timer: Timer,
}

/// What the menu and the buttons may do, from the connection's capabilities.
pub(crate) fn push_menu(shell: &Shell, ui: &AppWindow) {
    let can = shell
        .state
        .borrow()
        .tabs
        .active()
        .conn
        .as_ref()
        .is_some_and(|c| c.driver().capabilities().server_processes.are_reported());
    ui.global::<ProcessesUi>().set_can_open(can);
}

fn own_id_sql(scheme: &str) -> Option<&'static str> {
    match scheme {
        "postgres" | "postgresql" => Some("SELECT pg_backend_pid()"),
        "mysql" => Some("SELECT CONNECTION_ID()"),
        _ => None,
    }
}

async fn read(conn: Arc<Connection>) -> Result<(Vec<ProcessInfo>, Option<String>), String> {
    let list = conn.driver().processes().await.map_err(|e| e.to_string())?;
    // A driver may hold a pool, so this is the session that answered this one question; the
    // sheet says "this connection" for it and no more than that.
    let mine = match own_id_sql(conn.scheme()) {
        Some(sql) => dbconn::scalar_text(conn.driver().as_ref(), sql).await.ok(),
        None => None,
    };
    Ok((list, mine))
}

fn project(shell: &Shell) {
    let Some(ui) = shell.ui.upgrade() else { return };
    let c = &shell.processes;
    let g = ui.global::<ProcessesUi>();
    let rows = c.rows.borrow();
    let mine = c.mine.borrow();
    let selected = c.selected.borrow();
    let caps = c
        .conn
        .borrow()
        .as_ref()
        .map(|c| c.driver().capabilities().server_processes);
    g.set_rows(ModelRc::new(VecModel::from(
        rows.iter()
            .map(|p| ProcRow {
                id: p.id.as_str().into(),
                user: p.user.as_str().into(),
                database: p.database.as_str().into(),
                state: p.state.as_str().into(),
                duration: p.duration.as_str().into(),
                statement: if mine.as_deref() == Some(p.id.as_str()) {
                    format!("this connection · {}", p.statement.replace('\n', " "))
                } else {
                    p.statement.replace('\n', " ")
                }
                .into(),
            })
            .collect::<Vec<_>>(),
    )));
    g.set_selected(
        selected
            .as_ref()
            .and_then(|id| rows.iter().position(|p| &p.id == id))
            .map_or(-1, |i| i as i32),
    );
    g.set_busy(c.busy.get());
    g.set_auto_refresh(c.auto.get());
    g.set_failure(c.failure.borrow().as_str().into());
    g.set_notice(c.notice.borrow().as_str().into());
    g.set_can_cancel(caps.is_some_and(|s| s.ends(EndProcess::Statement)));
    g.set_can_terminate(caps.is_some_and(|s| s.ends(EndProcess::Session)));
    g.set_confirm(c.confirm.get());
    let target = selected
        .as_ref()
        .and_then(|id| rows.iter().find(|p| &p.id == id));
    g.set_confirm_text(
        match (c.confirm.get(), target) {
            (1, Some(p)) => format!(
                "Cancel the statement running on {} ({})? The connection stays open.{}",
                p.id,
                who(p),
                own(&mine, p)
            ),
            (2, Some(p)) => format!(
                "Terminate connection {} ({})? Its open transaction and session state are lost.{}",
                p.id,
                who(p),
                own(&mine, p)
            ),
            _ => String::new(),
        }
        .into(),
    );
}

fn who(p: &ProcessInfo) -> String {
    if p.user.is_empty() {
        "no user".into()
    } else {
        p.user.clone()
    }
}

fn own(mine: &Option<String>, p: &ProcessInfo) -> &'static str {
    if mine.as_deref() == Some(p.id.as_str()) {
        " This is this tab's own connection."
    } else {
        ""
    }
}

fn open(shell: &Rc<Shell>) {
    let Some((_, conn)) = shell.active_conn() else {
        return;
    };
    if !conn.driver().capabilities().server_processes.are_reported() {
        return;
    }
    let title = shell.state.borrow().tabs.active().title.clone();
    let c = &shell.processes;
    *c.conn.borrow_mut() = Some(conn);
    c.rows.borrow_mut().clear();
    *c.mine.borrow_mut() = None;
    *c.selected.borrow_mut() = None;
    c.confirm.set(0);
    c.auto.set(false);
    c.failure.borrow_mut().clear();
    c.notice.borrow_mut().clear();
    if let Some(ui) = shell.ui.upgrade() {
        let g = ui.global::<ProcessesUi>();
        g.set_title(format!("Server Processes — {title}").into());
        g.set_open(true);
    }
    project(shell);
    refresh(shell);
}

fn close(shell: &Rc<Shell>) {
    let c = &shell.processes;
    c.timer.stop();
    c.auto.set(false);
    *c.conn.borrow_mut() = None;
    if let Some(ui) = shell.ui.upgrade() {
        ui.global::<ProcessesUi>().set_open(false);
    }
}

fn refresh(shell: &Rc<Shell>) {
    let c = &shell.processes;
    let Some(conn) = c.conn.borrow().clone() else {
        return;
    };
    if c.busy.get() {
        return;
    }
    c.busy.set(true);
    project(shell);
    let Some(ui) = shell.ui.upgrade() else { return };
    let asked = conn.clone();
    bridge::spawn(&ui.as_weak(), read(conn), move |_ui, result| {
        with_shell(|shell| {
            let c = &shell.processes;
            c.busy.set(false);
            // Closed, or reopened on another tab, while the server was answering.
            let current = c
                .conn
                .borrow()
                .as_ref()
                .is_some_and(|k| Arc::ptr_eq(k, &asked));
            if !current {
                return;
            }
            match result {
                Ok((list, mine)) => {
                    *c.rows.borrow_mut() = list;
                    *c.mine.borrow_mut() = mine;
                    c.failure.borrow_mut().clear();
                    // A process that has ended since cannot be the target of a pending question.
                    let gone = {
                        let sel = c.selected.borrow();
                        sel.as_ref()
                            .is_some_and(|id| !c.rows.borrow().iter().any(|p| &p.id == id))
                    };
                    if gone {
                        *c.selected.borrow_mut() = None;
                        c.confirm.set(0);
                    }
                }
                Err(message) => *c.failure.borrow_mut() = message,
            }
            project(shell);
        });
    });
}

fn set_auto(shell: &Rc<Shell>, on: bool) {
    let c = &shell.processes;
    c.auto.set(on);
    if on {
        let weak = Rc::downgrade(shell);
        c.timer
            .start(TimerMode::Repeated, Duration::from_secs(5), move || {
                if let Some(shell) = weak.upgrade() {
                    // Not while a question is up: the row under it must not move.
                    if shell.processes.confirm.get() == 0 {
                        refresh(&shell);
                    }
                }
            });
    } else {
        c.timer.stop();
    }
    project(shell);
}

fn answer(shell: &Rc<Shell>, how: EndProcess) {
    let c = &shell.processes;
    let (Some(conn), Some(id)) = (c.conn.borrow().clone(), c.selected.borrow().clone()) else {
        return;
    };
    c.confirm.set(0);
    c.notice.borrow_mut().clear();
    c.failure.borrow_mut().clear();
    let Some(ui) = shell.ui.upgrade() else { return };
    let target = id.clone();
    bridge::spawn(
        &ui.as_weak(),
        async move {
            conn.driver()
                .end_process(&target, how)
                .await
                .map_err(|e| e.to_string())
        },
        move |_ui, result| {
            with_shell(|shell| {
                let c = &shell.processes;
                match result {
                    Ok(true) => {
                        *c.notice.borrow_mut() = format!(
                            "Asked the server to {} {id}.",
                            match how {
                                EndProcess::Statement => "cancel the statement on",
                                EndProcess::Session => "terminate",
                            }
                        )
                    }
                    Ok(false) => {
                        *c.notice.borrow_mut() = format!(
                            "The server did nothing for {id}: it had already ended, or this login may not signal it."
                        )
                    }
                    Err(message) => *c.failure.borrow_mut() = message,
                }
                project(shell);
                refresh(shell);
            });
        },
    );
    project(shell);
}

pub fn wire(ui: &AppWindow, shell: &Rc<Shell>) {
    let g = ui.global::<ProcessesUi>();
    g.on_show({
        let shell = shell.clone();
        move || open(&shell)
    });
    g.on_refresh({
        let shell = shell.clone();
        move || refresh(&shell)
    });
    g.on_close({
        let shell = shell.clone();
        move || close(&shell)
    });
    g.on_set_auto({
        let shell = shell.clone();
        move |on| set_auto(&shell, on)
    });
    g.on_select({
        let shell = shell.clone();
        move |i| {
            let id = usize::try_from(i)
                .ok()
                .and_then(|i| shell.processes.rows.borrow().get(i).map(|p| p.id.clone()));
            *shell.processes.selected.borrow_mut() = id;
            shell.processes.confirm.set(0);
            project(&shell);
        }
    });
    g.on_cancel_query({
        let shell = shell.clone();
        move || {
            shell.processes.confirm.set(1);
            project(&shell);
        }
    });
    g.on_terminate({
        let shell = shell.clone();
        move || {
            shell.processes.confirm.set(2);
            project(&shell);
        }
    });
    g.on_confirm_no({
        let shell = shell.clone();
        move || {
            shell.processes.confirm.set(0);
            project(&shell);
        }
    });
    g.on_confirm_yes({
        let shell = shell.clone();
        move || match shell.processes.confirm.get() {
            1 => answer(&shell, EndProcess::Statement),
            2 => answer(&shell, EndProcess::Session),
            _ => {}
        }
    });
}
