//! Foreign-key navigation from a cell: "Go to Row in <table>" (outbound) and "Rows in <table>
//! Referencing This" (inbound). The links come from `driver().foreign_keys` and `referenced_by`
//! once per opened relation; the cell context menu is projected from them per grid column.
//!
//! Following one is a browse of the other relation with an equality filter on the other side's
//! columns (`content::jump`), recorded in Back/Forward like any visit.

use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use dbconn::RelationshipInfo;
use dbedit::FilterOp;
use dbengine::Connection;
use slint::{ComponentHandle, ModelRc, VecModel};

use crate::app::{AppWindow, FkItem, FkSub, Shell, ViewUi};
use crate::bridge;
use crate::connect_ui::with_shell;
use crate::content::TabContent;
use crate::state::TabId;
use crate::state::history_nav::NamedRule;

/// One foreign key seen from the relation on screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub schema: String,
    pub table: String,
    /// Columns of the relation on screen.
    pub mine: Vec<String>,
    /// Columns of `table` they line up with, pairwise.
    pub theirs: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FkData {
    pub outbound: Vec<Link>,
    pub inbound: Vec<Link>,
}

pub fn links_of(rels: &[RelationshipInfo]) -> Vec<Link> {
    rels.iter()
        .filter(|r| !r.local_columns.is_empty() && r.local_columns.len() == r.other_columns.len())
        .map(|r| Link {
            schema: r.other_schema.clone(),
            table: r.other_table.clone(),
            mine: r.local_columns.clone(),
            theirs: r.other_columns.clone(),
        })
        .collect()
}

/// A menu entry that stands alone: `id` indexes the direction's links.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub title: String,
    pub id: usize,
    pub outbound: bool,
}

/// Several keys on one column: a submenu, one entry per key, labelled by the column(s) on the
/// side that holds the key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sub {
    pub title: String,
    pub entries: Vec<(String, usize)>,
    pub outbound: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ColumnEntries {
    pub items: Vec<Item>,
    pub subs: Vec<Sub>,
}

fn table_label(link: &Link, home_schema: &str) -> String {
    if link.schema == home_schema || link.schema.is_empty() {
        link.table.clone()
    } else {
        format!("{}.{}", link.schema, link.table)
    }
}

fn group(links: &[Link], column: &str, outbound: bool, home_schema: &str, out: &mut ColumnEntries) {
    let hits: Vec<(usize, &Link)> = links
        .iter()
        .enumerate()
        .filter(|(_, l)| l.mine.iter().any(|c| c == column))
        .collect();
    let single = |l: &Link| {
        if outbound {
            format!("Go to Row in {}", table_label(l, home_schema))
        } else {
            format!("Rows in {} Referencing This", table_label(l, home_schema))
        }
    };
    match hits.as_slice() {
        [] => {}
        [(id, l)] => out.items.push(Item {
            title: single(l),
            id: *id,
            outbound,
        }),
        many => out.subs.push(Sub {
            title: if outbound {
                "Go to Row in…".into()
            } else {
                "Rows Referencing This…".into()
            },
            entries: many
                .iter()
                .map(|(id, l)| {
                    let holder = if outbound { &l.mine } else { &l.theirs };
                    (
                        format!("{} ({})", table_label(l, home_schema), holder.join(", ")),
                        *id,
                    )
                })
                .collect(),
            outbound,
        }),
    }
}

/// What the context menu of a cell in `column` offers: outbound first, then inbound.
pub fn entries_for(data: &FkData, column: &str, home_schema: &str) -> ColumnEntries {
    let mut out = ColumnEntries::default();
    group(&data.outbound, column, true, home_schema, &mut out);
    group(&data.inbound, column, false, home_schema, &mut out);
    out
}

/// The equality rules that select the rows `link` points at from a row with these values
/// (`values[i]` is the cell of `link.mine[i]`). A NULL part references nothing, so it is an
/// answer, not an `IS NULL` filter.
pub fn rules_for(link: &Link, values: &[Option<String>]) -> Result<Vec<NamedRule>, String> {
    link.theirs
        .iter()
        .zip(values)
        .zip(&link.mine)
        .map(|((theirs, value), mine)| match value {
            Some(v) => Ok(NamedRule {
                column: theirs.clone(),
                op: FilterOp::Equals,
                value: v.clone(),
                second: String::new(),
            }),
            None => Err(format!(
                "{mine} is NULL in this row, so it points at nothing"
            )),
        })
        .collect()
}

// ---- loading and projection -------------------------------------------------------------------

static REVISION: AtomicU64 = AtomicU64::new(1);

/// The links of one relation and a number that changes whenever they are replaced.
pub struct Loaded {
    pub data: FkData,
    pub revision: u64,
}

impl Loaded {
    pub fn new(data: FkData) -> Self {
        Loaded {
            data,
            revision: REVISION.fetch_add(1, Ordering::Relaxed),
        }
    }
}

async fn load(conn: Arc<Connection>, schema: String, relation: String) -> FkData {
    let _lane = conn.lane().await;
    let driver = conn.driver();
    // A failure is a menu without the entries: the Structure tab is where the error is shown.
    let outbound = driver
        .foreign_keys(&schema, &relation)
        .await
        .map(|r| links_of(&r))
        .unwrap_or_default();
    let inbound = driver
        .referenced_by(&schema, &relation)
        .await
        .map(|r| links_of(&r))
        .unwrap_or_default();
    FkData { outbound, inbound }
}

/// Asks for the links of the relation `tc` shows, once. Only where there is a dialect.
pub(crate) fn request(shell: &Rc<Shell>, tab: TabId, tc: &Rc<TabContent>) {
    let Some((conn, schema, relation)) = tc.fk_wanted() else {
        return;
    };
    bridge::spawn(
        &shell.ui,
        load(conn, schema.clone(), relation.clone()),
        move |_ui: AppWindow, data| {
            with_shell(|shell| {
                let Some(tc) = shell.content.get(tab) else {
                    return;
                };
                // The tab may have moved to another relation while this was asking.
                if tc.target() == Some((schema, relation)) {
                    tc.set_fk(Loaded::new(data));
                    crate::content::push(shell);
                }
            })
        },
    );
}

/// Projects the active Content tab's links into the cell context menu, per grid column.
pub(crate) fn push(shell: &Rc<Shell>, ui: &AppWindow) {
    let v = ui.global::<ViewUi>();
    let (tab, relation_view) = {
        let state = shell.state.borrow();
        let t = state.tabs.active();
        (t.id, t.view == crate::state::ViewTab::Content)
    };
    let tc = shell.content.get(tab).filter(|_| relation_view);
    let key = tc.as_ref().and_then(|tc| tc.fk_key());
    if shell.viewing.fk_shown.get() == Some((tab, key)) {
        return;
    }
    shell.viewing.fk_shown.set(Some((tab, key)));
    let (mut items, mut subs): (Vec<ModelRc<FkItem>>, Vec<ModelRc<FkSub>>) = (vec![], vec![]);
    if let Some(tc) = &tc
        && let Some((schema, data, columns)) = tc.fk_view()
    {
        for name in &columns {
            let e = entries_for(&data, name, &schema);
            items.push(ModelRc::from(Rc::new(VecModel::from(
                e.items
                    .into_iter()
                    .map(|i| FkItem {
                        title: i.title.into(),
                        id: i.id as i32,
                        outbound: i.outbound,
                    })
                    .collect::<Vec<_>>(),
            ))));
            subs.push(ModelRc::from(Rc::new(VecModel::from(
                e.subs
                    .into_iter()
                    .map(|s| FkSub {
                        title: s.title.into(),
                        labels: ModelRc::from(Rc::new(VecModel::from(
                            s.entries
                                .iter()
                                .map(|(l, _)| l.as_str().into())
                                .collect::<Vec<slint::SharedString>>(),
                        ))),
                        ids: ModelRc::from(Rc::new(VecModel::from(
                            s.entries.iter().map(|(_, i)| *i as i32).collect::<Vec<_>>(),
                        ))),
                        outbound: s.outbound,
                    })
                    .collect::<Vec<_>>(),
            ))));
        }
    }
    v.set_fk_items(ModelRc::from(Rc::new(VecModel::from(items))));
    v.set_fk_subs(ModelRc::from(Rc::new(VecModel::from(subs))));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rel(local: &[&str], table: &str, other: &[&str]) -> RelationshipInfo {
        RelationshipInfo {
            name: "fk".into(),
            local_columns: local.iter().map(|s| s.to_string()).collect(),
            other_schema: "public".into(),
            other_table: table.into(),
            other_columns: other.iter().map(|s| s.to_string()).collect(),
            on_update: String::new(),
            on_delete: String::new(),
        }
    }

    fn data() -> FkData {
        FkData {
            outbound: links_of(&[
                rel(&["customer_id"], "customers", &["id"]),
                rel(&["billing_id"], "addresses", &["id"]),
                rel(&["shipping_id"], "addresses", &["id"]),
                rel(&["a", "b"], "pairs", &["x", "y"]),
            ]),
            inbound: links_of(&[
                rel(&["id"], "order_items", &["order_id"]),
                rel(&["id"], "refunds", &["order_id"]),
            ]),
        }
    }

    #[test]
    fn one_key_on_a_column_is_one_titled_entry() {
        let e = entries_for(&data(), "customer_id", "public");
        assert_eq!(
            e.items,
            [Item {
                title: "Go to Row in customers".into(),
                id: 0,
                outbound: true
            }]
        );
        assert!(e.subs.is_empty());
    }

    #[test]
    fn a_column_in_no_key_gets_nothing_and_a_composite_key_answers_for_each_column() {
        assert_eq!(
            entries_for(&data(), "total", "public"),
            ColumnEntries::default()
        );
        for c in ["a", "b"] {
            let e = entries_for(&data(), c, "public");
            assert_eq!(e.items.len(), 1, "{c}");
            assert_eq!(e.items[0].id, 3);
        }
    }

    #[test]
    fn several_keys_become_a_submenu_labelled_by_the_holder_columns() {
        let e = entries_for(&data(), "id", "public");
        assert!(e.items.is_empty());
        assert_eq!(e.subs.len(), 1);
        assert_eq!(e.subs[0].title, "Rows Referencing This…");
        assert!(!e.subs[0].outbound);
        // The holder is the other table: its columns label the entries.
        assert_eq!(
            e.subs[0].entries,
            [
                ("order_items (order_id)".to_string(), 0),
                ("refunds (order_id)".to_string(), 1)
            ]
        );
    }

    #[test]
    fn outbound_submenu_is_labelled_by_this_side() {
        let d = FkData {
            outbound: links_of(&[
                rel(&["owner"], "users", &["id"]),
                rel(&["owner"], "teams", &["id"]),
            ]),
            inbound: vec![],
        };
        let e = entries_for(&d, "owner", "public");
        assert_eq!(e.subs[0].title, "Go to Row in…");
        assert_eq!(e.subs[0].entries[0].0, "users (owner)");
        assert_eq!(e.subs[0].entries[1].0, "teams (owner)");
    }

    #[test]
    fn another_schema_is_named_in_the_title() {
        let mut r = rel(&["c"], "t", &["id"]);
        r.other_schema = "audit".into();
        let d = FkData {
            outbound: links_of(&[r]),
            inbound: vec![],
        };
        assert_eq!(
            entries_for(&d, "c", "public").items[0].title,
            "Go to Row in audit.t"
        );
    }

    #[test]
    fn rules_pair_the_columns_and_refuse_a_null_part() {
        let d = data();
        let link = &d.outbound[3];
        let rules = rules_for(link, &[Some("1".into()), Some("o'x".into())]).unwrap();
        assert_eq!(rules.len(), 2);
        assert_eq!(
            (
                rules[0].column.as_str(),
                rules[0].op,
                rules[0].value.as_str()
            ),
            ("x", FilterOp::Equals, "1")
        );
        assert_eq!(rules[1].column, "y");
        assert_eq!(rules[1].value, "o'x");
        let err = rules_for(link, &[Some("1".into()), None]).unwrap_err();
        assert!(err.contains("b is NULL"), "{err}");
    }

    #[test]
    fn links_that_do_not_line_up_are_dropped() {
        assert!(links_of(&[rel(&["a"], "t", &[])]).is_empty());
        assert!(links_of(&[rel(&[], "t", &[])]).is_empty());
    }
}
