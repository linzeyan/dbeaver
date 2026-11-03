//! `<config dir>/dbclient/session.json`: the tabs of the last run, so that the next launch can
//! put them back — not connected.
//!
//! No password is ever written, and there is no field to put one in: a tab opened from a saved
//! connection records only its id (so edits made to the saved entry later apply), and a tab
//! dialled by hand records the draft's fields, which never include the secret.
//!
//! A file with a higher `version` than this build writes — including the Swift app's own
//! `session.json`, which is version 2 and a different shape — is ignored on load and never
//! overwritten, so the two front ends do not destroy each other's file.

use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::connections::SavedConnection;
use super::{set_aside, write_atomic};

pub const VERSION: u32 = 1;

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
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TabRecord {
    pub title: String,
    /// Set only for a tab opened from a saved connection.
    pub saved: Option<String>,
    /// Set only for a tab opened by hand: the draft's fields, never its password.
    pub draft: Option<SavedConnection>,
    /// `structure`, `content` or `query`.
    pub view: String,
    pub selected: Option<ObjectRecord>,
    pub buffers: Vec<BufferRecord>,
    pub active_buffer: usize,
}

impl TabRecord {
    /// Builds the record of a tab. The `draft` has its unknown keys dropped so that nothing
    /// that is not a known, non-secret connection field can ride along.
    pub fn new(
        title: String,
        saved: Option<Uuid>,
        draft: Option<&SavedConnection>,
        view: &str,
        selected: Option<ObjectRecord>,
        buffers: Vec<BufferRecord>,
        active_buffer: usize,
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
            saved: saved.map(|id| id.hyphenated().to_string()),
            draft,
            view: view.to_owned(),
            selected,
            buffers,
            active_buffer,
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
    dir.join("dbclient").join("session.json")
}

/// The `version` of the file on disk, if there is a readable JSON object with one.
fn version_on_disk(path: &Path) -> Option<u64> {
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_slice::<serde_json::Value>(&bytes)
        .ok()?
        .get("version")?
        .as_u64()
}

fn is_newer(path: &Path) -> bool {
    version_on_disk(path).is_some_and(|v| v > u64::from(VERSION))
}

/// Reads the last session. No file, a newer one, or an empty one is `None`; an unreadable one
/// is set aside (`session.json.corrupt`) and also `None`.
pub fn load(dir: &Path) -> Option<Session> {
    let path = file_path(dir);
    let bytes = std::fs::read(&path).ok()?;
    if is_newer(&path) {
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

/// Writes the session, unless the file there is from a newer build: that one is left alone.
pub fn save(dir: &Path, session: &Session) -> io::Result<()> {
    let path = file_path(dir);
    if is_newer(&path) {
        return Err(io::Error::other(
            "session.json is from a newer version and is left as it is",
        ));
    }
    let mut bytes = serde_json::to_vec_pretty(session).map_err(io::Error::other)?;
    bytes.push(b'\n');
    write_atomic(&path, &bytes)
}

/// Forgets the last session (Reopen Tabs turned off), except a file from a newer build.
pub fn clear(dir: &Path) {
    let path = file_path(dir);
    if path.exists() && !is_newer(&path) {
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(saved: Option<Uuid>, draft: Option<&SavedConnection>) -> TabRecord {
        TabRecord::new(
            "Prod".into(),
            saved,
            draft,
            "query",
            Some(ObjectRecord {
                kind: "relation".into(),
                schema: "public".into(),
                name: "users".into(),
                relation_kind: Some("table".into()),
            }),
            vec![
                BufferRecord {
                    name: "migration".into(),
                    text: "select 1;".into(),
                },
                BufferRecord {
                    name: "Query 2".into(),
                    text: String::new(),
                },
            ],
            1,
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
        let theirs = r#"{"version": 2, "windows": []}"#;
        std::fs::write(&path, theirs).unwrap();
        assert_eq!(load(dir.path()), None);
        assert!(save(dir.path(), &Session::new(0, vec![tab(None, None)])).is_err());
        clear(dir.path());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), theirs);
    }

    #[test]
    fn an_unreadable_file_is_set_aside() {
        let dir = tempfile::tempdir().unwrap();
        let path = file_path(dir.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "{ nope").unwrap();
        assert_eq!(load(dir.path()), None);
        assert!(path.with_file_name("session.json.corrupt").exists());
    }

    #[test]
    fn clear_removes_our_own_file() {
        let dir = tempfile::tempdir().unwrap();
        save(dir.path(), &Session::new(0, vec![tab(None, None)])).unwrap();
        clear(dir.path());
        assert!(!file_path(dir.path()).exists());
    }
}
