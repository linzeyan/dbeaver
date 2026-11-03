//! Session restore as plain data: what a [`Tabs`] strip becomes a [`Session`], and what a
//! session becomes a strip again. No Slint types and no server: a restored tab is *not
//! connected*, so everything here is a unit test.

use uuid::Uuid;

use super::navigator::SelectedObject;
use super::query::QueryState;
use super::tabs::{Notice, Restore, Tabs, ViewTab};
use crate::store::connections::{SavedConnection, color_index};
use crate::store::session::{BufferRecord, ObjectRecord, Session, TabRecord, plan_tab};
use dbconn::RelationKind;

fn view_word(view: ViewTab) -> &'static str {
    match view {
        ViewTab::Structure => "structure",
        ViewTab::Content => "content",
        ViewTab::Query => "query",
    }
}

fn view_from(word: &str) -> ViewTab {
    match word {
        "content" => ViewTab::Content,
        "query" => ViewTab::Query,
        _ => ViewTab::Structure,
    }
}

fn kind_word(kind: RelationKind) -> &'static str {
    match kind {
        RelationKind::Table => "table",
        RelationKind::View => "view",
        RelationKind::MaterializedView => "materialized_view",
        RelationKind::ForeignTable => "foreign_table",
        RelationKind::PartitionedTable => "partitioned_table",
        RelationKind::Virtual => "virtual",
        RelationKind::Unknown => "unknown",
    }
}

fn kind_from(word: &str) -> RelationKind {
    match word {
        "table" => RelationKind::Table,
        "view" => RelationKind::View,
        "materialized_view" => RelationKind::MaterializedView,
        "foreign_table" => RelationKind::ForeignTable,
        "partitioned_table" => RelationKind::PartitionedTable,
        "virtual" => RelationKind::Virtual,
        _ => RelationKind::Unknown,
    }
}

pub fn object_record(o: &SelectedObject) -> ObjectRecord {
    match o {
        SelectedObject::Relation { schema, name, kind } => ObjectRecord {
            kind: "relation".into(),
            schema: schema.clone(),
            name: name.clone(),
            relation_kind: Some(kind_word(*kind).into()),
        },
        SelectedObject::Routine { schema, id } => ObjectRecord {
            kind: "routine".into(),
            schema: schema.clone(),
            name: id.clone(),
            relation_kind: None,
        },
        SelectedObject::Sequence { schema, name } => ObjectRecord {
            kind: "sequence".into(),
            schema: schema.clone(),
            name: name.clone(),
            relation_kind: None,
        },
    }
}

pub fn object_from(r: &ObjectRecord) -> Option<SelectedObject> {
    match r.kind.as_str() {
        "relation" => Some(SelectedObject::Relation {
            schema: r.schema.clone(),
            name: r.name.clone(),
            kind: kind_from(r.relation_kind.as_deref().unwrap_or("")),
        }),
        "routine" => Some(SelectedObject::Routine {
            schema: r.schema.clone(),
            id: r.name.clone(),
        }),
        "sequence" => Some(SelectedObject::Sequence {
            schema: r.schema.clone(),
            name: r.name.clone(),
        }),
        _ => None,
    }
}

/// What the connection page shows for the active tab while it has no connection: the row it
/// points at (when that row exists) or the draft in its form. Never a password.
pub struct ActiveForm {
    pub saved: Option<Uuid>,
    pub draft: SavedConnection,
}

/// The session as it stands. `form` describes the connection page for the active tab when it is
/// not connected.
pub fn snapshot(tabs: &Tabs, form: Option<ActiveForm>) -> Session {
    let active_id = tabs.active().id;
    let mut form = form;
    let records: Vec<TabRecord> = tabs
        .iter()
        .map(|t| {
            let connected = t.dial.is_some() && (t.conn.is_some() || t.broker.is_some());
            let (saved, draft) = if connected {
                (t.saved, t.dial.as_ref().map(|d| d.settings.clone()))
            } else if t.id == active_id && form.is_some() {
                // What is on the connection page now, edits and all.
                match form.take() {
                    Some(f) => (f.saved, Some(f.draft)),
                    None => (None, None),
                }
            } else if let Some(r) = &t.restore {
                (r.saved, r.draft.clone())
            } else {
                (None, None)
            };
            let selected = if connected {
                t.selected.as_ref().map(object_record)
            } else {
                t.restore
                    .as_ref()
                    .and_then(|r| r.selected.as_ref())
                    .map(object_record)
            };
            TabRecord::new(
                t.title.clone(),
                saved,
                draft.as_ref(),
                view_word(t.view),
                selected,
                t.query
                    .buffers
                    .iter()
                    .map(|b| BufferRecord {
                        name: b.name.clone(),
                        text: b.text.clone(),
                    })
                    .collect(),
                t.query.active,
            )
        })
        .collect();
    let active = tabs.iter().position(|t| t.id == active_id).unwrap_or(0);
    Session::new(active, records)
}

/// Replaces the strip by the session's tabs, none of them connected. `saved_title` answers what
/// the saved connection with an id is called now (`None` when it no longer exists).
pub fn rebuild(
    tabs: &mut Tabs,
    session: &Session,
    saved_title: impl Fn(&Uuid) -> Option<(String, usize)>,
) {
    let ids = tabs.reset_to(session.tabs.len(), session.active);
    for (id, record) in ids.into_iter().zip(&session.tabs) {
        let plan = plan_tab(record, |u| saved_title(u).is_some());
        let Some(t) = tabs.get_mut(id) else { continue };
        let (title, color) = match plan.saved.and_then(|u| saved_title(&u)) {
            Some((title, color)) => (title, color),
            None => (
                record.title.clone(),
                plan.draft.as_ref().map_or(0, |d| color_index(&d.color)),
            ),
        };
        t.title = title;
        t.color = color;
        t.view = view_from(&record.view);
        t.saved = plan.saved;
        t.query = QueryState::from_buffers(
            record
                .buffers
                .iter()
                .map(|b| (b.name.clone(), b.text.clone()))
                .collect(),
            record.active_buffer,
        );
        t.notice = Notice::Note(plan.note.clone().unwrap_or_else(|| {
            "Restored from your last session. Press Connect to reopen it.".to_owned()
        }));
        t.restore = Some(Restore {
            saved: plan.saved,
            draft: plan.draft,
            selected: record.selected.as_ref().and_then(object_from),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::tabs::Dial;

    fn titled<'a>(known: &'a [(Uuid, &'a str)]) -> impl Fn(&Uuid) -> Option<(String, usize)> + 'a {
        move |u| {
            known
                .iter()
                .find(|(k, _)| k == u)
                .map(|(_, t)| (t.to_string(), 0))
        }
    }

    #[test]
    fn a_strip_survives_snapshot_and_rebuild_without_connecting() {
        let saved = Uuid::new_v4();
        let mut tabs = Tabs::new();
        {
            let t = tabs.active_mut();
            t.title = "Prod".into();
            t.saved = Some(saved);
            t.dial = Some(Dial {
                settings: SavedConnection {
                    id: saved,
                    scheme: "postgres".into(),
                    host: "db".into(),
                    ..SavedConnection::default()
                },
                password: "hunter2-secret".into(),
                ssh_secret: "ssh-secret".into(),
            });
            t.view = ViewTab::Query;
            t.query = QueryState::from_buffers(
                vec![
                    ("migration".into(), "select 1".into()),
                    ("Query 2".into(), "".into()),
                ],
                1,
            );
        }
        tabs.add();
        let session = snapshot(&tabs, None);
        // A tab with a dial but no live connection is not "connected": nothing to record but
        // what the strip says. Give it a restore plan instead, as a restored tab would have.
        let json = serde_json::to_string(&session).unwrap();
        assert!(
            !json.contains("hunter2-secret") && !json.contains("ssh-secret"),
            "{json}"
        );

        let mut back = Tabs::new();
        rebuild(&mut back, &session, titled(&[(saved, "Prod renamed")]));
        assert_eq!(back.len(), 2);
        assert_eq!(back.iter().next().unwrap().view, ViewTab::Query);
        assert_eq!(back.iter().next().unwrap().query.buffers.len(), 2);
        assert_eq!(back.iter().next().unwrap().query.active, 1);
        assert!(
            back.iter()
                .all(|t| t.conn.is_none() && t.broker.is_none() && t.dial.is_none())
        );
        assert!(
            back.iter().all(|t| t.restore.is_some()),
            "each tab remembers what to show"
        );
        assert_eq!(
            back.active().id,
            back.iter().nth(1).unwrap().id,
            "active index kept"
        );
    }

    #[test]
    fn a_saved_id_that_no_longer_exists_becomes_a_draft_tab_with_a_note() {
        let gone = Uuid::new_v4();
        let session = Session::new(
            0,
            vec![TabRecord::new(
                "Old prod".into(),
                Some(gone),
                None,
                "content",
                None,
                vec![BufferRecord {
                    name: "q".into(),
                    text: "select 2".into(),
                }],
                0,
            )],
        );
        let mut tabs = Tabs::new();
        rebuild(&mut tabs, &session, titled(&[]));
        let t = tabs.active();
        assert_eq!(t.saved, None);
        assert_eq!(t.title, "Old prod");
        let r = t.restore.as_ref().unwrap();
        assert!(r.saved.is_none() && r.draft.is_some(), "a draft tab");
        match &t.notice {
            Notice::Note(n) => assert!(n.contains("no longer exists"), "{n}"),
            other => panic!("expected a note, got {other:?}"),
        }
        assert_eq!(
            t.query.active().text,
            "select 2",
            "what was typed still comes back"
        );
    }

    #[test]
    fn the_active_unconnected_tab_records_the_connection_page() {
        let id = Uuid::new_v4();
        let mut tabs = Tabs::new();
        let s = snapshot(
            &tabs,
            Some(ActiveForm {
                saved: Some(id),
                draft: SavedConnection::default(),
            }),
        );
        assert_eq!(
            s.tabs[0].saved.as_deref(),
            Some(id.hyphenated().to_string().as_str())
        );
        assert!(
            s.tabs[0].draft.is_none(),
            "a saved row is recorded by id only"
        );
        tabs.add();
        let s = snapshot(
            &tabs,
            Some(ActiveForm {
                saved: None,
                draft: SavedConnection {
                    host: "h".into(),
                    ..SavedConnection::default()
                },
            }),
        );
        assert_eq!(
            s.tabs[0].draft, None,
            "the form belongs to the active tab only"
        );
        assert_eq!(s.tabs[1].draft.as_ref().unwrap().host, "h");
        assert_eq!(s.active, 1);
    }

    #[test]
    fn selected_objects_round_trip() {
        for o in [
            SelectedObject::Relation {
                schema: "s".into(),
                name: "t".into(),
                kind: RelationKind::MaterializedView,
            },
            SelectedObject::Routine {
                schema: "s".into(),
                id: "f(int)".into(),
            },
            SelectedObject::Sequence {
                schema: "s".into(),
                name: "q".into(),
            },
        ] {
            assert_eq!(object_from(&object_record(&o)), Some(o));
        }
    }
}
