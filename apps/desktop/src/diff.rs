//! Database ▸ Compare Schemas…: this tab's schema against any open tab's (itself included).
//! Reports what differs; it writes no migration SQL.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use dbengine::Connection;
use dbengine::ops::diff::{Kind, Report, Verdict};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use crate::app::{AppWindow, DiffRow, DiffUi, Shell};
use crate::bridge;
use crate::connect_ui::with_shell;

struct Side {
    conn: Arc<Connection>,
    schema: String,
}

#[derive(Default)]
pub(crate) struct Controller {
    left: RefCell<Vec<Side>>,
    right: RefCell<Vec<Side>>,
    /// Bumped by every Compare and every close: an older answer is dropped.
    run: std::cell::Cell<u64>,
}

pub(crate) fn push_menu(shell: &Shell, ui: &AppWindow) {
    let can = shell.state.borrow().active_session().conn.is_some();
    ui.global::<DiffUi>().set_can_open(can);
}

/// A report as the sheet's rows: marker, relation, object, kind, and each side's description.
pub fn rows(report: &Report) -> Vec<(&'static str, String, String, &'static str, String, String)> {
    report
        .differences
        .iter()
        .map(|d| {
            (
                match d.verdict {
                    Verdict::OnlyLeft => "<",
                    Verdict::OnlyRight => ">",
                    Verdict::Changed => "≠",
                },
                d.table.clone(),
                d.object.clone(),
                match d.kind {
                    Kind::Relation => "relation",
                    Kind::Column => "column",
                    Kind::Index => "index",
                    Kind::Constraint => "constraint",
                    Kind::ForeignKey => "foreign key",
                },
                d.left.clone(),
                d.right.clone(),
            )
        })
        .collect()
}

pub fn summary(report: &Report) -> String {
    if report.left_relations == 0 && report.right_relations == 0 {
        return "Nothing was read from either schema: no relations are visible to this login."
            .into();
    }
    let n = report.differences.len();
    format!(
        "{} · left {} relations, right {}",
        if n == 0 {
            "No differences".to_string()
        } else {
            format!("{n} difference{}", if n == 1 { "" } else { "s" })
        },
        report.left_relations,
        report.right_relations
    )
}

fn open(shell: &Rc<Shell>) {
    let Some(ui) = shell.ui.upgrade() else { return };
    let show_system = shell.state.borrow().show_system;
    let (left, right, left_pick, right_pick, left_names, right_names) = {
        let state = shell.state.borrow();
        let active = state.active_session();
        let Some(conn) = active.conn.clone() else {
            return;
        };
        let mut left = Vec::new();
        let mut left_names = Vec::new();
        for s in active.nav.visible_schema_names(show_system) {
            // Named like the right side, so two connections that both have a `main` are told apart.
            left_names.push(format!("{} · {}", active.title, s));
            left.push(Side {
                conn: conn.clone(),
                schema: s,
            });
        }
        let mut right = Vec::new();
        let mut right_names = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for (_, t) in state.tabs_with_sessions() {
            if !seen.insert(t.id) {
                continue;
            }
            let Some(c) = t.conn.clone() else { continue };
            for s in t.nav.visible_schema_names(show_system) {
                right_names.push(format!("{} · {}", t.title, s));
                right.push(Side {
                    conn: c.clone(),
                    schema: s,
                });
            }
        }
        // Left: the schema this tab has selected. Right: the first schema that is not that same
        // one, so the first Compare is not a comparison of a schema with itself.
        let left_pick = match &state.tabs.active().selected {
            Some(crate::state::navigator::SelectedObject::Relation { schema, .. })
            | Some(crate::state::navigator::SelectedObject::Routine { schema, .. })
            | Some(crate::state::navigator::SelectedObject::Sequence { schema, .. }) => {
                left.iter().position(|s| &s.schema == schema).unwrap_or(0)
            }
            None => 0,
        };
        let right_pick = left
            .get(left_pick)
            .and_then(|l| {
                right
                    .iter()
                    .position(|r| !(Arc::ptr_eq(&r.conn, &l.conn) && r.schema == l.schema))
            })
            .unwrap_or(0);
        (left, right, left_pick, right_pick, left_names, right_names)
    };
    let c = &shell.diff;
    c.run.set(c.run.get() + 1);
    *c.left.borrow_mut() = left;
    *c.right.borrow_mut() = right;
    let strings = |v: Vec<String>| {
        ModelRc::new(VecModel::from(
            v.into_iter().map(SharedString::from).collect::<Vec<_>>(),
        ))
    };
    let g = ui.global::<DiffUi>();
    g.set_left_choices(strings(left_names));
    g.set_left_picked(left_pick as i32);
    g.set_right_choices(strings(right_names));
    g.set_right_picked(right_pick as i32);
    g.set_rows(ModelRc::new(VecModel::<DiffRow>::default()));
    g.set_summary("".into());
    g.set_legend("".into());
    g.set_failure(
        if c.left.borrow().is_empty() {
            "This tab has no schema loaded yet."
        } else {
            ""
        }
        .into(),
    );
    g.set_busy(false);
    g.set_open(true);
}

fn compare(shell: &Rc<Shell>) {
    let Some(ui) = shell.ui.upgrade() else { return };
    let g = ui.global::<DiffUi>();
    let c = &shell.diff;
    let (l, r) = (g.get_left_picked(), g.get_right_picked());
    let pick = |sides: &RefCell<Vec<Side>>, i: i32| {
        usize::try_from(i).ok().and_then(|i| {
            sides
                .borrow()
                .get(i)
                .map(|s| (s.conn.clone(), s.schema.clone()))
        })
    };
    let (Some((lc, ls)), Some((rc, rs))) = (pick(&c.left, l), pick(&c.right, r)) else {
        g.set_failure("Pick a schema on each side.".into());
        return;
    };
    c.run.set(c.run.get() + 1);
    let run = c.run.get();
    g.set_busy(true);
    g.set_failure("".into());
    g.set_summary("".into());
    g.set_legend("".into());
    // Named now, not when the result lands: the pickers may move while the compare runs, and the
    // legend must say which connections these rows came from.
    let side = |choices: ModelRc<SharedString>, i: i32| {
        usize::try_from(i)
            .ok()
            .and_then(|i| choices.row_data(i))
            .unwrap_or_default()
    };
    let legend = format!(
        "<  only in Left ({})     >  only in Right ({})     \u{2260}  in both, but different",
        side(g.get_left_choices(), l),
        side(g.get_right_choices(), r),
    );
    bridge::spawn(
        &ui.as_weak(),
        async move {
            dbengine::ops::diff::compare(&lc, &ls, &rc, &rs)
                .await
                .map_err(|e| e.to_string())
        },
        move |ui, result| {
            with_shell(|shell| {
                if shell.diff.run.get() != run {
                    return;
                }
                let g = ui.global::<DiffUi>();
                g.set_busy(false);
                match result {
                    Ok(report) => {
                        g.set_summary(summary(&report).into());
                        g.set_legend(legend.into());
                        g.set_rows(ModelRc::new(VecModel::from(
                            rows(&report)
                                .into_iter()
                                .map(|(m, t, o, k, l, r)| DiffRow {
                                    marker: m.into(),
                                    table: t.into(),
                                    object: o.into(),
                                    kind: k.into(),
                                    left: l.into(),
                                    right: r.into(),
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
    let g = ui.global::<DiffUi>();
    g.on_show({
        let shell = shell.clone();
        move || open(&shell)
    });
    g.on_compare({
        let shell = shell.clone();
        move || compare(&shell)
    });
    g.on_close({
        let shell = shell.clone();
        move || {
            shell.diff.run.set(shell.diff.run.get() + 1);
            shell.diff.left.borrow_mut().clear();
            shell.diff.right.borrow_mut().clear();
            if let Some(ui) = shell.ui.upgrade() {
                ui.global::<DiffUi>().set_open(false);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbengine::ops::diff::Difference;

    fn d(verdict: Verdict, kind: Kind) -> Difference {
        Difference {
            table: "t".into(),
            object: "o".into(),
            kind,
            verdict,
            left: "l".into(),
            right: "r".into(),
        }
    }

    #[test]
    fn markers_follow_the_verdict() {
        let report = Report {
            left_relations: 2,
            right_relations: 1,
            differences: vec![
                d(Verdict::OnlyLeft, Kind::Relation),
                d(Verdict::OnlyRight, Kind::Index),
                d(Verdict::Changed, Kind::Column),
            ],
        };
        let marks: Vec<_> = rows(&report).iter().map(|r| (r.0, r.3)).collect();
        assert_eq!(marks, [("<", "relation"), (">", "index"), ("≠", "column")]);
        assert_eq!(
            summary(&report),
            "3 differences · left 2 relations, right 1"
        );
    }

    #[test]
    fn an_empty_report_says_which_kind_of_empty() {
        let none = Report {
            left_relations: 0,
            right_relations: 0,
            differences: vec![],
        };
        assert!(summary(&none).starts_with("Nothing was read"));
        let same = Report {
            left_relations: 3,
            right_relations: 3,
            differences: vec![],
        };
        assert!(summary(&same).starts_with("No differences"));
    }
}
