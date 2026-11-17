//! `<config dir>/dbclient/session-slint.json`: the tabs of the last run, so that the next launch can
//! put them back — not connected.
//!
//! No password is ever written, and there is no field to put one in: a tab opened from a saved
//! connection records only its id (so edits made to the saved entry later apply), and a tab
//! dialled by hand records the draft's fields, which never include the secret.
//!
//! The Swift app keeps its own `session.json` beside it; this file is neither read nor written
//! by that app, and that one is never touched here (a different shape, and the two front ends
//! must not destroy each other's tabs). A file with a higher `version` than this build writes is
//! ignored on load and never overwritten. An older file of ours (version 1: one connection per
//! tab, no tab kinds) is ignored too, and replaced at the next quit: no migration.

use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::connections::SavedConnection;
use super::{set_aside, write_atomic};

/// Version 3 had no per-tab database, so a
/// Query tab on a second database of a saved connection came back on the connection's default.
pub const VERSION: u32 = 4;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BufferRecord {
    pub name: String,
    pub text: String,
}

/// The object a tab had selected in the tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjectRecord {
    /// `relation`, `routine` or `sequence`.
    pub kind: String,
    pub schema: String,
    /// A relation's or sequence's name, a routine's id.
    pub name: String,
    /// For a relation: `table`, `view`, … (`None` for the others).
    pub relation_kind: Option<String>,
    /// For a routine: its own name and its signature. `name` above is the opaque id, which is not
    /// something to put on a tab (PostgreSQL's is an oid). Absent from a file the Swift app wrote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routine_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routine_signature: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TabRecord {
    pub title: String,
    /// `form`, `object`, `query` or `broker`.
    pub kind: String,
    /// Set only for a tab opened from a saved connection.
    pub saved: Option<String>,
    /// Set only for a tab opened by hand: the draft's fields, never its password.
    pub draft: Option<SavedConnection>,
    /// The database the tab's session was on, when that is not just the connection's own default
    /// (a saved id alone cannot say it). `None` for a tab that was never connected.
    pub database: Option<String>,
    /// `structure`, `content` or `query`.
    pub view: String,
    /// An Object tab's object.
    pub selected: Option<ObjectRecord>,
    /// A Query tab's buffer (exactly one).
    pub buffers: Vec<BufferRecord>,
}

impl TabRecord {
    /// Builds the record of a tab. The `draft` has its unknown keys dropped so that nothing
    /// that is not a known, non-secret connection field can ride along.
    pub fn new(
        title: String,
        kind: &str,
        saved: Option<Uuid>,
        draft: Option<&SavedConnection>,
        view: &str,
        selected: Option<ObjectRecord>,
        buffers: Vec<BufferRecord>,
    ) -> TabRecord {
        let draft = match saved {
            Some(_) => None,
            None => draft.cloned().map(|mut d| {
                d.other.clear();
                d
            }),
        };
        TabRecord {
            title,
            kind: kind.to_owned(),
            saved: saved.map(|id| id.hyphenated().to_string()),
            draft,
            database: None,
            view: view.to_owned(),
            selected,
            buffers,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Session {
    pub version: u32,
    pub active: usize,
    pub tabs: Vec<TabRecord>,
}

impl Session {
    pub fn new(active: usize, tabs: Vec<TabRecord>) -> Session {
        Session {
            version: VERSION,
            active,
            tabs,
        }
    }
}

/// What to put on a restored tab, once the saved list has been asked about its id.
#[derive(Debug, Clone, PartialEq)]
pub struct TabPlan {
    /// The saved connection that still exists.
    pub saved: Option<Uuid>,
    /// The fields to show when there is no saved connection to show.
    pub draft: Option<SavedConnection>,
    /// A sentence for the tab's page: what could not be restored.
    pub note: Option<String>,
}

/// Decides what a record becomes. A saved id that names nothing becomes a draft tab with a
/// note: a connection somebody deleted must not come back from the session file.
pub fn plan_tab(record: &TabRecord, exists: impl Fn(&Uuid) -> bool) -> TabPlan {
    let id = record
        .saved
        .as_deref()
        .and_then(|s| Uuid::parse_str(s.trim()).ok());
    match (&record.saved, id) {
        (Some(_), Some(id)) if exists(&id) => TabPlan {
            saved: Some(id),
            draft: None,
            note: None,
        },
        (Some(_), _) => TabPlan {
            saved: None,
            draft: Some(SavedConnection::draft()),
            note: Some(format!(
                "The saved connection “{}” no longer exists. This is a new draft.",
                record.title
            )),
        },
        (None, _) => TabPlan {
            saved: None,
            draft: record.draft.clone(),
            note: None,
        },
    }
}

pub fn file_path(dir: &Path) -> PathBuf {
    dir.join("dbclient").join("session-slint.json")
}

/// The `version` of the file on disk, if there is a readable JSON object with one.
fn version_on_disk(path: &Path) -> Option<u64> {
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_slice::<serde_json::Value>(&bytes)
        .ok()?
        .get("version")?
        .as_u64()
}

/// A file that is not ours to replace: from a newer build.
fn is_foreign(path: &Path) -> bool {
    version_on_disk(path).is_some_and(|v| v > u64::from(VERSION))
}

/// Reads the last session. No file, a foreign or older one, or an empty one is `None`; an unreadable one
/// is set aside (`session-slint.json.corrupt`) and also `None`.
pub fn load(dir: &Path) -> Option<Session> {
    let path = file_path(dir);
    let bytes = std::fs::read(&path).ok()?;
    // Foreign, or one of our own older shapes: ignored, and left where it is until we write.
    if is_foreign(&path) || version_on_disk(&path).is_some_and(|v| v != u64::from(VERSION)) {
        return None;
    }
    match serde_json::from_slice::<Session>(&bytes) {
        Ok(s) if s.version == VERSION && !s.tabs.is_empty() => Some(s),
        Ok(_) => None,
        Err(_) => {
            set_aside(&path);
            None
        }
    }
}

/// Writes the session, unless the file there is foreign: that one is left alone.
pub fn save(dir: &Path, session: &Session) -> io::Result<()> {
    let path = file_path(dir);
    if is_foreign(&path) {
        return Err(io::Error::other(
            "session-slint.json is from a newer version and is left as it is",
        ));
    }
    let mut bytes = serde_json::to_vec_pretty(session).map_err(io::Error::other)?;
    bytes.push(b'\n');
    write_atomic(&path, &bytes)
}

/// Forgets the last session (Reopen Tabs turned off), except one from a newer build.
pub fn clear(dir: &Path) {
    let path = file_path(dir);
    if path.exists() && !is_foreign(&path) {
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(saved: Option<Uuid>, draft: Option<&SavedConnection>) -> TabRecord {
        TabRecord::new(
            "Prod".into(),
            "query",
            saved,
            draft,
            "query",
            Some(ObjectRecord {
                kind: "relation".into(),
                schema: "public".into(),
                name: "users".into(),
                relation_kind: Some("table".into()),
                routine_name: None,
                routine_signature: None,
            }),
            vec![BufferRecord {
                name: "migration".into(),
                text: "select 1;".into(),
            }],
        )
    }

    #[test]
    fn a_session_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let id = Uuid::new_v4();
        let draft = SavedConnection {
            scheme: "sqlite".into(),
            path: "/tmp/x.db".into(),
            ..SavedConnection::default()
        };
        let s = Session::new(1, vec![tab(Some(id), None), tab(None, Some(&draft))]);
        save(dir.path(), &s).unwrap();
        assert_eq!(load(dir.path()), Some(s));
    }

    #[test]
    fn a_saved_tab_records_its_id_and_not_its_fields() {
        let draft = SavedConnection {
            host: "db.internal".into(),
            ..SavedConnection::default()
        };
        let r = tab(Some(Uuid::new_v4()), Some(&draft));
        assert!(r.saved.is_some());
        assert!(
            r.draft.is_none(),
            "edits to the saved entry must apply later"
        );
    }

    #[test]
    fn no_password_is_ever_serialised() {
        // The draft's password lives beside it, in the form; but even a secret that arrived
        // as an unknown key of the draft must not reach the file.
        let mut draft = SavedConnection {
            scheme: "postgres".into(),
            host: "db".into(),
            user: "me".into(),
            ..SavedConnection::default()
        };
        draft
            .other
            .insert("password".into(), "hunter2-secret".into());
        let session = Session::new(0, vec![tab(None, Some(&draft))]);
        let dir = tempfile::tempdir().unwrap();
        save(dir.path(), &session).unwrap();
        let text = std::fs::read_to_string(file_path(dir.path())).unwrap();
        assert!(!text.contains("hunter2-secret"), "{text}");
        // `savesPassword` is a flag, not a secret; no key may be the password itself.
        fn keys(v: &serde_json::Value, out: &mut Vec<String>) {
            match v {
                serde_json::Value::Object(m) => {
                    for (k, v) in m {
                        out.push(k.to_lowercase());
                        keys(v, out);
                    }
                }
                serde_json::Value::Array(a) => a.iter().for_each(|v| keys(v, out)),
                _ => {}
            }
        }
        let mut names = Vec::new();
        keys(&serde_json::from_str(&text).unwrap(), &mut names);
        assert!(!names.iter().any(|k| k == "password"), "{names:?}");
        assert!(
            text.contains("\"host\": \"db\""),
            "the fields themselves are kept"
        );
    }

    #[test]
    fn a_missing_saved_id_becomes_a_draft_with_a_note() {
        let gone = Uuid::new_v4();
        let r = tab(Some(gone), None);
        let plan = plan_tab(&r, |_| false);
        assert_eq!(plan.saved, None);
        assert!(plan.draft.is_some());
        assert!(plan.note.unwrap().contains("Prod"), "names the connection");
        let kept = plan_tab(&r, |id| *id == gone);
        assert_eq!(kept.saved, Some(gone));
        assert!(kept.note.is_none());
        let unparsable = TabRecord {
            saved: Some("not-a-uuid".into()),
            ..r
        };
        assert!(plan_tab(&unparsable, |_| true).note.is_some());
    }

    #[test]
    fn a_newer_file_is_ignored_and_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = file_path(dir.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let theirs = r#"{"version": 99, "windows": []}"#;
        std::fs::write(&path, theirs).unwrap();
        assert_eq!(load(dir.path()), None);
        assert!(save(dir.path(), &Session::new(0, vec![tab(None, None)])).is_err());
        clear(dir.path());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), theirs);
    }

    #[test]
    fn an_older_file_of_ours_is_ignored_without_being_set_aside() {
        let dir = tempfile::tempdir().unwrap();
        let path = file_path(dir.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        // Version 1 had no tab kinds: it must neither be read as this shape nor reported corrupt.
        std::fs::write(
            &path,
            r#"{"version": 1, "active": 0, "tabs": [{"title": "x"}]}"#,
        )
        .unwrap();
        assert_eq!(load(dir.path()), None);
        // Version 3 lacks the database field: ignored rather than read with a wrong default.
        std::fs::write(
            &path,
            r#"{"version": 3, "active": 0, "tabs": [{"title": "x", "kind": "query", "saved": null, "draft": null, "view": "query", "selected": null, "buffers": []}]}"#,
        )
        .unwrap();
        assert_eq!(load(dir.path()), None);
        assert!(path.exists());
        assert!(!path.with_file_name("session-slint.json.corrupt").exists());
        save(dir.path(), &Session::new(0, vec![tab(None, None)])).unwrap();
        assert!(load(dir.path()).is_some(), "the next quit replaces it");
    }

    #[test]
    fn an_unreadable_file_is_set_aside() {
        let dir = tempfile::tempdir().unwrap();
        let path = file_path(dir.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "{ nope").unwrap();
        assert_eq!(load(dir.path()), None);
        assert!(path.with_file_name("session-slint.json.corrupt").exists());
    }

    #[test]
    fn clear_removes_our_own_file() {
        let dir = tempfile::tempdir().unwrap();
        save(dir.path(), &Session::new(0, vec![tab(None, None)])).unwrap();
        clear(dir.path());
        assert!(!file_path(dir.path()).exists());
    }
}
