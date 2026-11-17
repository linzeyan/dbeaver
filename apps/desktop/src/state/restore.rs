//! Session restore as plain data: what the tab strip becomes a [`Session`], and what a
//! session becomes a strip again. No Slint types and no server: a restored tab is *not
//! connected*, so everything here is a unit test. Object and Query tabs of one saved connection
//! come back sharing one (unconnected) session, as they were; the first of them to be shown
//! dials it.

use std::collections::HashMap;

use uuid::Uuid;

use super::AppState;
use super::navigator::SelectedObject;
use super::query::QueryState;
use super::sessions::Notice;
use super::tabs::{Restore, TabKind, ViewTab};
use crate::store::connections::{SavedConnection, color_index};
use crate::store::session::{BufferRecord, ObjectRecord, Session, TabRecord, plan_tab};
use dbconn::RelationKind;

/// What every restored tab says until its connection is dialled: nothing connects at launch.
pub const RESTORED_SENTENCE: &str = "Restored from your last session. Press Connect to reopen it.";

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

fn tab_kind_word(kind: TabKind) -> &'static str {
    match kind {
        TabKind::Form => "form",
        TabKind::Object => "object",
        TabKind::Query => "query",
        TabKind::Broker => "broker",
    }
}

fn tab_kind_from(word: &str) -> TabKind {
    match word {
        "object" => TabKind::Object,
        "query" => TabKind::Query,
        "broker" => TabKind::Broker,
        _ => TabKind::Form,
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
            routine_name: None,
            routine_signature: None,
        },
        SelectedObject::Routine {
            schema,
            id,
            name,
            signature,
        } => ObjectRecord {
            kind: "routine".into(),
            schema: schema.clone(),
            name: id.clone(),
            relation_kind: None,
            routine_name: Some(name.clone()),
            routine_signature: Some(signature.clone()),
        },
        SelectedObject::Sequence { schema, name } => ObjectRecord {
            kind: "sequence".into(),
            schema: schema.clone(),
            name: name.clone(),
            relation_kind: None,
            routine_name: None,
            routine_signature: None,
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
            // A file from before these were kept: the id is all there is to call it by.
            name: r.routine_name.clone().unwrap_or_else(|| r.name.clone()),
            signature: r.routine_signature.clone().unwrap_or_default(),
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
pub fn snapshot(state: &AppState, form: Option<ActiveForm>) -> Session {
    let tabs = &state.tabs;
    let active_id = tabs.active().id;
    let mut form = form;
    let records: Vec<TabRecord> = tabs
        .iter()
        .map(|t| {
            let s = state
                .sessions
                .get(t.session)
                .expect("every tab has a session");
            let connected = s.dial.is_some() && (s.conn.is_some() || s.broker.is_some());
            let (saved, draft) = if connected {
                (s.saved, s.dial.as_ref().map(|d| d.settings.clone()))
            } else if t.kind == TabKind::Form && t.id == active_id && form.is_some() {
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
            let mut record = TabRecord::new(
                s.title.clone(),
                tab_kind_word(t.kind),
                saved,
                draft.as_ref(),
                view_word(t.view),
                t.selected.as_ref().map(object_record),
                if t.kind == TabKind::Query {
                    let b = t.query.active();
                    vec![BufferRecord {
                        name: b.name.clone(),
                        text: b.text.clone(),
                    }]
                } else {
                    Vec::new()
                },
            );
            // A saved id cannot say which database the tab was rebound to, so it is kept apart.
            record.database = if t.kind == TabKind::Form {
                None
            } else if connected {
                s.dial.as_ref().map(|d| d.settings.database.clone())
            } else {
                t.restore.as_ref().and_then(|r| r.database.clone())
            }
            .filter(|d| !d.is_empty());
            record
        })
        .collect();
    let active = tabs.iter().position(|t| t.id == active_id).unwrap_or(0);
    Session::new(active, records)
}

/// Replaces the strip by the session's tabs, none of them connected. `saved_title` answers what
/// the saved connection with an id is called now (`None` when it no longer exists).
pub fn rebuild(
    state: &mut AppState,
    session: &Session,
    saved_title: impl Fn(&Uuid) -> Option<(String, usize)>,
) {
    state.sessions.clear();
    state.tabs.clear();
    // The empty state's stand-in lost its session with the others.
    let idle = state.sessions.add();
    state.tabs.set_idle_session(idle);
    // One session per saved connection for the tabs that work on it; a Form tab, and a tab
    // whose connection is not saved (or no longer is), keeps one of its own.
    // The database is part of the key: two Query tabs on one connection but different databases
    // were two sessions (D1) and must not come back as one.
    let mut shared: HashMap<(Uuid, Option<String>), super::SessionId> = HashMap::new();
    for record in &session.tabs {
        let plan = plan_tab(record, |u| saved_title(u).is_some());
        let mut kind = tab_kind_from(&record.kind);
        let object = record.selected.as_ref().and_then(object_from);
        if kind == TabKind::Object && object.is_none() {
            kind = TabKind::Form;
        }
        let share = kind != TabKind::Form;
        let database = record.database.clone().filter(|_| share);
        let existing = plan
            .saved
            .filter(|_| share)
            .and_then(|u| shared.get(&(u, database.clone())).copied());
        let sid = match existing {
            Some(sid) => sid,
            None => {
                let sid = state.sessions.add();
                if let (true, Some(u)) = (share, plan.saved) {
                    shared.insert((u, database.clone()), sid);
                }
                let s = state.sessions.get_mut(sid).expect("just added");
                let (title, color) = match plan.saved.and_then(|u| saved_title(&u)) {
                    Some((title, color)) => (title, color),
                    None => (
                        record.title.clone(),
                        plan.draft.as_ref().map_or(0, |d| color_index(&d.color)),
                    ),
                };
                s.title = title;
                s.color = color;
                s.saved = plan.saved;
                s.notice = Notice::Note(
                    plan.note
                        .clone()
                        .unwrap_or_else(|| RESTORED_SENTENCE.to_owned()),
                );
                sid
            }
        };
        let id = state.tabs.add(sid, kind);
        let Some(t) = state.tabs.get_mut(id) else {
            continue;
        };
        t.view = view_from(&record.view);
        match kind {
            TabKind::Object => t.selected = object,
            TabKind::Query => {
                let b = record.buffers.first();
                t.query = QueryState::named(
                    b.map_or("Query 1", |b| b.name.as_str()),
                    b.map_or("", |b| b.text.as_str()),
                );
                t.view = ViewTab::Query;
                let name = t.query.active().name.clone();
                if let Some(s) = state.sessions.get_mut(sid) {
                    s.saw_query_name(&name);
                }
            }
            _ => {}
        }
        t.restore = Some(Restore {
            saved: plan.saved,
            draft: plan.draft,
            database,
        });
    }
    state.tabs.set_active_index(session.active);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn titled<'a>(known: &'a [(Uuid, &'a str)]) -> impl Fn(&Uuid) -> Option<(String, usize)> + 'a {
        move |u| {
            known
                .iter()
                .find(|(k, _)| k == u)
                .map(|(_, t)| (t.to_string(), 0))
        }
    }

    fn table(name: &str) -> SelectedObject {
        SelectedObject::Relation {
            schema: "main".into(),
            name: name.into(),
            kind: RelationKind::Table,
        }
    }

    fn record(title: &str, kind: &str, saved: Uuid, view: &str) -> TabRecord {
        TabRecord::new(
            title.into(),
            kind,
            Some(saved),
            None,
            view,
            None,
            Vec::new(),
        )
    }

    /// A strip of every kind on two saved connections comes back with the same kinds, keys and
    /// buffer text, sharing sessions the way the tabs did, and nothing connected; and written
    /// out again (a second quit before connecting) it is the same file.
    #[test]
    fn every_tab_kind_survives_rebuild_and_snapshot_without_connecting() {
        let shop = Uuid::new_v4();
        let logs = Uuid::new_v4();
        let mut object = record("Shop", "object", shop, "structure");
        object.selected = Some(object_record(&table("customers")));
        let mut query1 = record("Shop", "query", shop, "query");
        query1.buffers = vec![BufferRecord {
            name: "Query 1".into(),
            text: "select 1".into(),
        }];
        let mut query2 = record("Shop", "query", shop, "query");
        query2.buffers = vec![BufferRecord {
            name: "migration".into(),
            text: String::new(),
        }];
        let session = Session::new(
            1,
            vec![
                query1,
                object,
                query2,
                record("Logs", "query", logs, "query"),
                record("Shop", "form", shop, "structure"),
            ],
        );

        let mut back = AppState::new();
        rebuild(
            &mut back,
            &session,
            titled(&[(shop, "Shop renamed"), (logs, "Logs")]),
        );
        let tabs: Vec<_> = back.tabs.iter().collect();
        let kinds: Vec<_> = tabs.iter().map(|t| t.kind).collect();
        assert_eq!(
            kinds,
            [
                TabKind::Query,
                TabKind::Object,
                TabKind::Query,
                TabKind::Query,
                TabKind::Form
            ]
        );
        assert_eq!(tabs[0].query.active().text, "select 1");
        assert_eq!(tabs[2].query.active().name, "migration");
        assert_eq!(tabs[1].selected, Some(table("customers")));
        assert_eq!(tabs[1].view, ViewTab::Structure, "the view comes back too");
        assert!(
            tabs[0].session == tabs[1].session && tabs[1].session == tabs[2].session,
            "tabs of one saved connection share a session again"
        );
        assert_ne!(tabs[0].session, tabs[3].session);
        assert_ne!(
            tabs[0].session, tabs[4].session,
            "a form keeps its own session"
        );
        assert!(tabs.iter().all(|t| {
            let s = back.sessions.get(t.session).unwrap();
            s.conn.is_none() && s.broker.is_none() && s.dial.is_none() && t.restore.is_some()
        }));
        assert_eq!(back.session_of(tabs[0].id).unwrap().title, "Shop renamed");
        assert_eq!(back.tabs.active().id, tabs[1].id, "active tab kept");
        // A new Query tab continues the numbering ("Query 1" is taken) instead of starting over.
        let (sid, object_tab) = (tabs[0].session, tabs[1].id);
        let next = back.new_query_tab(sid);
        assert_eq!(back.tabs.get(next).unwrap().query.active().name, "Query 2");
        back.close_tab(next);
        back.tabs.activate(object_tab);

        let again = snapshot(&back, None);
        let json = serde_json::to_string(&again).unwrap();
        assert!(
            !json.contains("password") && !json.contains("secret"),
            "{json}"
        );
        assert_eq!(
            again
                .tabs
                .iter()
                .map(|t| t.kind.as_str())
                .collect::<Vec<_>>(),
            ["query", "object", "query", "query", "form"]
        );
        assert_eq!(again.tabs[0].buffers, session.tabs[0].buffers);
        assert_eq!(again.tabs[1].selected, session.tabs[1].selected);
        assert_eq!(again.tabs[1].saved, session.tabs[1].saved);
        assert_eq!(again.active, 1);
    }

    #[test]
    fn a_saved_id_that_no_longer_exists_becomes_a_draft_tab_with_a_note() {
        let gone = Uuid::new_v4();
        let session = Session::new(
            0,
            vec![TabRecord::new(
                "Old prod".into(),
                "query",
                Some(gone),
                None,
                "query",
                None,
                vec![BufferRecord {
                    name: "q".into(),
                    text: "select 2".into(),
                }],
            )],
        );
        let mut state = AppState::new();
        rebuild(&mut state, &session, titled(&[]));
        let t = state.tabs.active();
        let s = state.active_session();
        assert_eq!(s.saved, None);
        assert_eq!(s.title, "Old prod");
        let r = t.restore.as_ref().unwrap();
        assert!(r.saved.is_none() && r.draft.is_some(), "a draft tab");
        assert!(!r.dialable(), "a blank draft is not dialled on its own");
        match &s.notice {
            Notice::Note(n) => assert!(n.contains("no longer exists"), "{n}"),
            other => panic!("expected a note, got {other:?}"),
        }
        assert_eq!(
            t.query.active().text,
            "select 2",
            "what was typed still comes back"
        );
    }

    /// An empty strip is a state of its own now (the empty state): a session with no tab comes back
    /// as none, with the stand-in on a session that survived the rebuild.
    #[test]
    fn a_session_with_no_tab_restores_to_the_empty_state() {
        let mut state = AppState::new();
        state.add_tab();
        rebuild(&mut state, &Session::new(0, Vec::new()), titled(&[]));
        assert!(state.tabs.is_empty());
        assert!(
            state.sessions.get(state.tabs.active().session).is_some(),
            "the stand-in's session is not dropped with the others"
        );
        assert_eq!(snapshot(&state, None).tabs.len(), 0);
    }

    #[test]
    fn an_object_tab_without_its_object_comes_back_as_a_form() {
        let session = Session::new(
            0,
            vec![TabRecord::new(
                "x".into(),
                "object",
                None,
                None,
                "content",
                None,
                Vec::new(),
            )],
        );
        let mut state = AppState::new();
        rebuild(&mut state, &session, titled(&[]));
        assert_eq!(state.tabs.active().kind, TabKind::Form);
    }

    #[test]
    fn the_active_unconnected_form_tab_records_the_connection_page() {
        let id = Uuid::new_v4();
        let mut state = AppState::new();
        state.add_tab();
        let s = snapshot(
            &state,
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
        state.add_tab();
        let s = snapshot(
            &state,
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

    /// L2c: a Query tab rebound to another database of its connection comes back on that database
    /// (and not sharing a session with the tab that stayed), and an unbound tab comes back unbound.
    #[test]
    fn a_rebound_and_an_unbound_query_tab_survive_a_round_trip() {
        let shop = Uuid::new_v4();
        let buffer = |text: &str| {
            vec![BufferRecord {
                name: "Query 1".into(),
                text: text.into(),
            }]
        };
        let mut stayed = record("Shop", "query", shop, "query");
        stayed.buffers = buffer("select 1");
        let mut rebound = record("Shop", "query", shop, "query");
        rebound.buffers = buffer("select 2");
        rebound.database = Some("archive".into());
        let unbound = TabRecord::new(
            String::new(),
            "query",
            None,
            None,
            "query",
            None,
            buffer("select 3"),
        );
        let file = Session::new(0, vec![stayed, rebound, unbound]);
        let mut back = AppState::new();
        rebuild(&mut back, &file, titled(&[(shop, "Shop")]));
        let tabs: Vec<_> = back.tabs.iter().collect();
        assert_eq!(tabs.len(), 3);
        assert_ne!(
            tabs[0].session, tabs[1].session,
            "one connection, two databases: two sessions"
        );
        assert_eq!(
            tabs[1].restore.as_ref().unwrap().database.as_deref(),
            Some("archive")
        );
        let s = back.session_of(tabs[2].id).unwrap();
        assert!(
            s.title.is_empty() && s.saved.is_none(),
            "comes back unbound"
        );
        assert_eq!(tabs[2].query.active().text, "select 3");
        assert!(!tabs[2].restore.as_ref().unwrap().dialable());

        // Written again before anything connects, the database is still there.
        let again = snapshot(&back, None);
        assert_eq!(again.tabs[1].database.as_deref(), Some("archive"));
        assert_eq!(again.tabs[0].database, None);
        assert_eq!(again.tabs[2].saved, None);
        assert_eq!(again.tabs[2].title, "");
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
                id: "16389".into(),
                name: "f".into(),
                signature: "f(int)".into(),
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
