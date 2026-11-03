//! The connection page as plain data: the saved list, which row is selected, the form being
//! edited and whether it has unsaved changes. No Slint types, and no direct Keychain access
//! (a [`Vault`] is passed in), so every rule here is a unit test.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;

use dbengine::registry::CATALOG;
use uuid::Uuid;

use crate::store::connections::{self as store, ConnectionFile, SavedConnection};
use crate::store::secrets::Vault;

/// Which row of the list the form is showing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Selection {
    /// The "Quick connect" row: its own draft, never in the file until saved.
    Quick,
    /// A draft started with `+`, not in the file until saved.
    New,
    Saved(Uuid),
}

/// Where a click on the list wants to go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Quick,
    New,
    Saved(Uuid),
}

/// One line of the list, before it becomes a Slint row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowData {
    /// 0 folder header, 1 quick connect, 2 connection.
    pub kind: i32,
    pub id: String,
    pub title: String,
    pub badge: String,
    pub color: i32,
    pub read_only: bool,
    pub production: bool,
    pub selected: bool,
    pub expanded: bool,
    pub count: i32,
}

/// The two-letter family label: PG, My, MS, SL, Mo, Rd.
pub fn badge(scheme: &str) -> String {
    match scheme {
        "postgres" | "postgresql" => "PG".into(),
        "mysql" => "My".into(),
        "sqlserver" => "MS".into(),
        "sqlite" => "SL".into(),
        "mongodb" | "mongodb+srv" => "Mo".into(),
        "redis" => "Rd".into(),
        "singlestore" => "SS".into(),
        "elasticsearch" | "elasticsearchs" => "ES".into(),
        "etcd" | "etcds" => "Ed".into(),
        "mqtt" | "mqtts" => "Mq".into(),
        "kafka" => "Kf".into(),
        "nats" => "NT".into(),
        other => {
            let mut letters = other.chars().filter(|c| c.is_alphanumeric());
            let first = letters.next().map(|c| c.to_ascii_uppercase());
            let second = letters.next().map(|c| c.to_ascii_lowercase());
            [first, second].into_iter().flatten().collect()
        }
    }
}

pub struct Page {
    dir: PathBuf,
    file: ConnectionFile,
    /// Why the file could not be read. While set, nothing is written over it.
    load_error: Option<String>,
    vault: Box<dyn Vault>,

    pub selection: Selection,
    /// The form's current values, as a connection.
    pub draft: SavedConnection,
    /// Typed in the form, never in the file.
    pub password: String,
    pub ssh_secret: String,

    baseline: SavedConnection,
    baseline_password: String,
    baseline_ssh_secret: String,

    pub filter: String,
    collapsed: HashSet<String>,
    /// Secrets for connections that declined the Keychain, held until the app quits.
    session: HashMap<Uuid, (String, String)>,
}

impl Page {
    pub fn load(dir: PathBuf, vault: Box<dyn Vault>) -> Page {
        let (file, load_error) = match store::load(&dir) {
            Ok(file) => (file, None),
            Err(error) => (ConnectionFile::default(), Some(error.to_string())),
        };
        let blank = SavedConnection::draft();
        Page {
            dir,
            file,
            load_error,
            vault,
            selection: Selection::Quick,
            draft: blank.clone(),
            password: String::new(),
            ssh_secret: String::new(),
            baseline: blank,
            baseline_password: String::new(),
            baseline_ssh_secret: String::new(),
            filter: String::new(),
            collapsed: HashSet::new(),
            session: HashMap::new(),
        }
    }

    /// A sentence for the top of the list when the file cannot be used, else `None`.
    pub fn banner(&self) -> Option<String> {
        if let Some(error) = &self.load_error {
            return Some(format!(
                "The saved connections could not be read, and the file is left as it is: {error}"
            ));
        }
        if self.file.version > store::CURRENT_VERSION {
            return Some(format!(
                "connections.json is version {}, newer than this build understands. It is not read and will not be overwritten.",
                self.file.version
            ));
        }
        None
    }

    pub fn saved_by_id(&self, id: &Uuid) -> Option<&SavedConnection> {
        self.file.connections.iter().find(|c| c.id == *id)
    }

    // ---- editing ---------------------------------------------------------------------

    /// The form changed: take its values.
    pub fn edit(&mut self, conn: SavedConnection, password: String, ssh_secret: String) {
        self.draft = conn;
        self.password = password;
        self.ssh_secret = ssh_secret;
    }

    pub fn dirty(&self) -> bool {
        self.draft != self.baseline
            || self.password != self.baseline_password
            || self.ssh_secret != self.baseline_ssh_secret
    }

    pub fn revert(&mut self) {
        self.draft = self.baseline.clone();
        self.password = self.baseline_password.clone();
        self.ssh_secret = self.baseline_ssh_secret.clone();
    }

    fn open(&mut self, conn: SavedConnection, password: String, ssh_secret: String) {
        self.baseline = conn.clone();
        self.baseline_password = password.clone();
        self.baseline_ssh_secret = ssh_secret.clone();
        self.draft = conn;
        self.password = password;
        self.ssh_secret = ssh_secret;
    }

    /// Session restore: shows `conn` as a new draft (nothing in the file, not dirty). Its
    /// password is empty: no secret ever comes back from the session file.
    pub fn show_draft(&mut self, conn: SavedConnection) {
        self.selection = Selection::New;
        self.open(conn, String::new(), String::new());
    }

    fn selection_of(target: Target) -> Selection {
        match target {
            Target::Quick => Selection::Quick,
            Target::New => Selection::New,
            Target::Saved(id) => Selection::Saved(id),
        }
    }

    /// Whether going to `target` would be a change of row at all. Clicking the row that is
    /// already showing does nothing, and `+` always starts a fresh draft.
    pub fn is_move(&self, target: Target) -> bool {
        match target {
            Target::Quick => self.selection != Selection::Quick,
            Target::New => true,
            Target::Saved(id) => self.selection != Selection::Saved(id),
        }
    }

    /// Goes to `target`, dropping whatever was being edited. The caller has already asked
    /// about unsaved changes ([`Page::dirty`]). A saved row that has vanished is ignored.
    pub fn go(&mut self, target: Target) {
        match target {
            Target::Quick | Target::New => {
                self.selection = Self::selection_of(target);
                self.open(SavedConnection::draft(), String::new(), String::new());
            }
            Target::Saved(id) => {
                let Some(conn) = self.saved_by_id(&id).cloned() else {
                    return;
                };
                self.selection = Selection::Saved(id);
                // A connection that declined the Keychain is answered from memory, so the
                // field shows what this run already knows. Otherwise nothing is read here:
                // clicking a row is looking, not connecting, and must not raise a Keychain
                // prompt.
                let (password, ssh) = if conn.saves_password {
                    (String::new(), String::new())
                } else {
                    self.session.get(&id).cloned().unwrap_or_default()
                };
                self.open(conn, password, ssh);
            }
        }
    }

    /// Writes the draft to the file, adding it when it is a new one, and its secrets to the
    /// vault. `Ok(Some(warning))` means the file was written but a secret could not be.
    pub fn save(&mut self) -> Result<Option<String>, String> {
        if let Some(banner) = self.banner() {
            return Err(banner);
        }
        let mut conn = self.draft.clone();
        conn.folder = conn.folder_path();
        let mut file = self.file.clone();
        match file.connections.iter_mut().find(|c| c.id == conn.id) {
            Some(slot) => *slot = conn.clone(),
            None => file.connections.push(conn.clone()),
        }
        store::save(&self.dir, &file)
            .map_err(|e| format!("Could not save the connections file: {e}"))?;
        self.file = file;

        let mut warning = None;
        let id = conn.id;
        if conn.saves_password {
            // Empty fields are left alone: writing "" over a stored password would delete it
            // because somebody saved a change to the port.
            if !self.password.is_empty()
                && let Err(e) = self.vault.set_password(&id, &self.password)
            {
                warning = Some(format!("Saved, but the password was not stored: {e}"));
            }
            if !self.ssh_secret.is_empty()
                && !conn.ssh_host.trim().is_empty()
                && let Err(e) = self.vault.set_ssh_secret(&id, &self.ssh_secret)
            {
                warning = Some(format!("Saved, but the SSH secret was not stored: {e}"));
            }
            self.session.remove(&id);
        } else {
            // Off means off for what is already stored, not only for what is typed now.
            self.vault.forget(&id);
            self.session
                .insert(id, (self.password.clone(), self.ssh_secret.clone()));
        }

        self.selection = Selection::Saved(id);
        self.baseline = conn.clone();
        self.draft = conn;
        self.baseline_password = self.password.clone();
        self.baseline_ssh_secret = self.ssh_secret.clone();
        Ok(warning)
    }

    /// Removes the selected saved connection and its secrets, then shows a blank quick
    /// connect. `Err` when it is not a saved row or the file could not be written.
    pub fn delete_selected(&mut self) -> Result<(), String> {
        let Selection::Saved(id) = self.selection else {
            return Err("Only a saved connection can be deleted.".into());
        };
        if let Some(banner) = self.banner() {
            return Err(banner);
        }
        let mut file = self.file.clone();
        file.connections.retain(|c| c.id != id);
        store::save(&self.dir, &file)
            .map_err(|e| format!("Could not save the connections file: {e}"))?;
        self.file = file;
        self.vault.forget(&id);
        self.session.remove(&id);
        self.go(Target::Quick);
        Ok(())
    }

    // ---- secrets at connect time -------------------------------------------------------

    /// The password to connect with, or `None` when it has to be asked for. A file database
    /// has none. Typed beats remembered; a connection that declined the Keychain is answered
    /// from this run's memory; otherwise the Keychain is read now, which is the moment a
    /// prompt is expected.
    pub fn resolve_password(&self) -> Option<String> {
        if self.draft.is_file() {
            return Some(String::new());
        }
        if !self.password.is_empty() {
            return Some(self.password.clone());
        }
        if !self.draft.saves_password {
            return self.session.get(&self.draft.id).map(|s| s.0.clone());
        }
        self.vault.password(&self.draft.id)
    }

    /// The bastion's secret. Empty is a real answer (the ssh-agent), so this never asks.
    pub fn resolve_ssh_secret(&self) -> String {
        if self.draft.ssh_host.trim().is_empty() {
            return String::new();
        }
        if !self.ssh_secret.is_empty() {
            return self.ssh_secret.clone();
        }
        if !self.draft.saves_password {
            return self
                .session
                .get(&self.draft.id)
                .map(|s| s.1.clone())
                .unwrap_or_default();
        }
        self.vault.ssh_secret(&self.draft.id).unwrap_or_default()
    }

    /// Holds what was typed for a connection that declined the Keychain.
    pub fn remember_for_session(&mut self, password: &str) {
        if !self.draft.saves_password {
            let ssh = self.ssh_secret.clone();
            self.session
                .insert(self.draft.id, (password.to_owned(), ssh));
        }
    }

    // ---- list -----------------------------------------------------------------------

    pub fn toggle_folder(&mut self, folder: &str) {
        if !self.collapsed.remove(folder) {
            self.collapsed.insert(folder.to_owned());
        }
    }

    fn matches(&self, c: &SavedConnection) -> bool {
        let needle = self.filter.trim().to_lowercase();
        if needle.is_empty() {
            return true;
        }
        let label = c.driver().map_or("", |d| d.label);
        [c.title(), c.address(), c.folder_path(), label.to_owned()]
            .iter()
            .any(|field| field.to_lowercase().contains(&needle))
    }

    fn row_of(&self, c: &SavedConnection, selected: bool) -> RowData {
        RowData {
            kind: 2,
            id: c.id.to_string(),
            title: c.title(),
            badge: badge(&c.scheme),
            color: store::color_index(&c.color) as i32,
            read_only: c.read_only,
            production: c.production,
            selected,
            expanded: false,
            count: 0,
        }
    }

    pub fn rows(&self) -> Vec<RowData> {
        let mut rows = Vec::new();
        let quick_scheme = if self.selection == Selection::Quick {
            self.draft.scheme.as_str()
        } else {
            CATALOG.first().map_or("", |d| d.scheme)
        };
        rows.push(RowData {
            kind: 1,
            id: String::new(),
            title: "Quick connect".into(),
            badge: badge(quick_scheme),
            color: 0,
            read_only: false,
            production: false,
            selected: self.selection == Selection::Quick,
            expanded: false,
            count: 0,
        });
        if self.selection == Selection::New {
            let mut row = self.row_of(&self.draft, true);
            row.title = if self.draft.title() == "Untitled" {
                "New connection".into()
            } else {
                self.draft.title()
            };
            rows.push(row);
        }

        let filtering = !self.filter.trim().is_empty();
        let mut top: Vec<&SavedConnection> = Vec::new();
        let mut folders: BTreeMap<String, Vec<&SavedConnection>> = BTreeMap::new();
        for c in self.file.connections.iter().filter(|c| self.matches(c)) {
            match c.folder_path() {
                f if f.is_empty() => top.push(c),
                f => folders.entry(f).or_default().push(c),
            }
        }
        let selected = |c: &SavedConnection| self.selection == Selection::Saved(c.id);
        for c in top {
            rows.push(self.row_of(c, selected(c)));
        }
        for (folder, members) in folders {
            // A search opens every folder that has a match: a hit inside a collapsed one
            // would be a result nobody can see.
            let expanded = filtering || !self.collapsed.contains(&folder);
            rows.push(RowData {
                kind: 0,
                id: folder.clone(),
                title: folder,
                badge: String::new(),
                color: 0,
                read_only: false,
                production: false,
                selected: false,
                expanded,
                count: members.len() as i32,
            });
            if expanded {
                for c in members {
                    rows.push(self.row_of(c, selected(c)));
                }
            }
        }
        rows
    }

    pub fn count_text(&self) -> String {
        let total = self.file.connections.len();
        let shown = self
            .file
            .connections
            .iter()
            .filter(|c| self.matches(c))
            .count();
        let noun = if total == 1 {
            "connection"
        } else {
            "connections"
        };
        if shown == total {
            format!("{total} {noun}")
        } else {
            format!("{shown} of {total} {noun}")
        }
    }

    /// The form's heading.
    pub fn heading(&self) -> String {
        match self.selection {
            Selection::Quick => "Quick connect".into(),
            Selection::New => "New connection".into(),
            Selection::Saved(_) => self.draft.title(),
        }
    }

    pub fn can_delete(&self) -> bool {
        matches!(self.selection, Selection::Saved(_))
    }

    pub fn is_saved(&self) -> bool {
        matches!(self.selection, Selection::Saved(_))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    /// A credential store in memory, with a log of what was written to it.
    #[derive(Default, Clone)]
    struct MemoryVault(Rc<RefCell<HashMap<String, String>>>);

    impl Vault for MemoryVault {
        fn password(&self, id: &Uuid) -> Option<String> {
            self.0.borrow().get(&id.to_string()).cloned()
        }
        fn set_password(&self, id: &Uuid, secret: &str) -> Result<(), String> {
            self.0.borrow_mut().insert(id.to_string(), secret.into());
            Ok(())
        }
        fn ssh_secret(&self, id: &Uuid) -> Option<String> {
            self.0.borrow().get(&format!("{id}/ssh")).cloned()
        }
        fn set_ssh_secret(&self, id: &Uuid, secret: &str) -> Result<(), String> {
            self.0
                .borrow_mut()
                .insert(format!("{id}/ssh"), secret.into());
            Ok(())
        }
        fn forget(&self, id: &Uuid) {
            let mut map = self.0.borrow_mut();
            map.remove(&id.to_string());
            map.remove(&format!("{id}/ssh"));
        }
    }

    fn page(dir: &std::path::Path) -> (Page, MemoryVault) {
        let vault = MemoryVault::default();
        (
            Page::load(dir.to_path_buf(), Box::new(vault.clone())),
            vault,
        )
    }

    fn server(name: &str, folder: &str) -> SavedConnection {
        SavedConnection {
            name: name.into(),
            folder: folder.into(),
            scheme: "postgres".into(),
            host: "h.local".into(),
            user: "me".into(),
            ..SavedConnection::default()
        }
    }

    fn seed(dir: &std::path::Path, connections: Vec<SavedConnection>) {
        store::save(
            dir,
            &ConnectionFile {
                version: 1,
                connections,
            },
        )
        .unwrap();
    }

    #[test]
    fn an_empty_config_shows_only_quick_connect() {
        let dir = tempfile::tempdir().unwrap();
        let (page, _) = page(dir.path());
        let rows = page.rows();
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].kind, rows[0].title.as_str()), (1, "Quick connect"));
        assert!(rows[0].selected);
        assert_eq!(page.count_text(), "0 connections");
        assert!(page.banner().is_none());
        assert!(!page.dirty());
    }

    #[test]
    fn rows_group_by_folder_and_collapse() {
        let dir = tempfile::tempdir().unwrap();
        seed(
            dir.path(),
            vec![
                server("loose", ""),
                server("a", "clients/acme"),
                server("b", " clients//acme "),
                server("c", "home"),
            ],
        );
        let (mut page, _) = page(dir.path());
        let titles = |p: &Page| {
            p.rows()
                .iter()
                .map(|r| format!("{}:{}", r.kind, r.title))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            titles(&page),
            [
                "1:Quick connect",
                "2:loose",
                "0:clients/acme",
                "2:a",
                "2:b",
                "0:home",
                "2:c"
            ]
        );
        assert_eq!(page.rows()[2].count, 2);

        page.toggle_folder("clients/acme");
        assert_eq!(
            titles(&page),
            [
                "1:Quick connect",
                "2:loose",
                "0:clients/acme",
                "0:home",
                "2:c"
            ]
        );
        // A filter opens a collapsed folder that has a match, and hides the rest.
        page.filter = "B".into();
        assert_eq!(titles(&page), ["1:Quick connect", "0:clients/acme", "2:b"]);
        assert_eq!(page.count_text(), "1 of 4 connections");
    }

    #[test]
    fn editing_marks_the_form_dirty_and_revert_clears_it() {
        let dir = tempfile::tempdir().unwrap();
        let conn = server("one", "");
        let id = conn.id;
        seed(dir.path(), vec![conn]);
        let (mut page, _) = page(dir.path());
        page.go(Target::Saved(id));
        assert!(!page.dirty());
        assert_eq!(page.selection, Selection::Saved(id));

        let mut edited = page.draft.clone();
        edited.host = "other".into();
        page.edit(edited, String::new(), String::new());
        assert!(page.dirty());
        page.revert();
        assert!(!page.dirty());
        assert_eq!(page.draft.host, "h.local");

        // A typed password is an unsaved change too.
        let same = page.draft.clone();
        page.edit(same, "x".into(), String::new());
        assert!(page.dirty());
    }

    #[test]
    fn saving_a_new_draft_adds_it_and_stores_its_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let (mut page, vault) = page(dir.path());
        page.go(Target::New);
        assert!(
            page.rows()
                .iter()
                .any(|r| r.title == "New connection" && r.selected)
        );

        let mut conn = server("fresh", "");
        conn.id = page.draft.id;
        conn.ssh_host = "bastion".into();
        page.edit(conn.clone(), "pw".into(), "sshpw".into());
        assert!(page.dirty());
        assert_eq!(page.save().unwrap(), None);

        assert!(!page.dirty());
        assert_eq!(page.selection, Selection::Saved(conn.id));
        assert_eq!(vault.password(&conn.id).as_deref(), Some("pw"));
        assert_eq!(vault.ssh_secret(&conn.id).as_deref(), Some("sshpw"));
        // The file on disk has it, and no secret.
        let text = std::fs::read_to_string(store::file_path(dir.path())).unwrap();
        assert!(text.contains("\"fresh\""));
        assert!(!text.contains("pw"));
        assert_eq!(store::load(dir.path()).unwrap().connections.len(), 1);
    }

    #[test]
    fn saving_with_an_empty_password_field_keeps_the_stored_one() {
        let dir = tempfile::tempdir().unwrap();
        let conn = server("one", "");
        let id = conn.id;
        seed(dir.path(), vec![conn]);
        let (mut page, vault) = page(dir.path());
        vault.set_password(&id, "stored").unwrap();
        page.go(Target::Saved(id));
        let mut edited = page.draft.clone();
        edited.port = "6543".into();
        page.edit(edited, String::new(), String::new());
        page.save().unwrap();
        assert_eq!(vault.password(&id).as_deref(), Some("stored"));
        assert_eq!(page.saved_by_id(&id).unwrap().port, "6543");
    }

    #[test]
    fn declining_the_keychain_deletes_what_is_stored_and_holds_it_for_the_session() {
        let dir = tempfile::tempdir().unwrap();
        let conn = server("one", "");
        let id = conn.id;
        seed(dir.path(), vec![conn]);
        let (mut page, vault) = page(dir.path());
        vault.set_password(&id, "stored").unwrap();
        page.go(Target::Saved(id));
        let mut edited = page.draft.clone();
        edited.saves_password = false;
        page.edit(edited, "typed".into(), String::new());
        page.save().unwrap();
        assert_eq!(vault.password(&id), None);
        assert_eq!(page.resolve_password().as_deref(), Some("typed"));
        // Selecting another row and coming back refills the field from memory.
        page.go(Target::Quick);
        page.go(Target::Saved(id));
        assert_eq!(page.password, "typed");
    }

    #[test]
    fn connect_asks_for_a_password_only_when_nothing_has_one() {
        let dir = tempfile::tempdir().unwrap();
        let conn = server("one", "");
        let id = conn.id;
        seed(dir.path(), vec![conn]);
        let (mut page, vault) = page(dir.path());
        page.go(Target::Saved(id));
        assert_eq!(page.resolve_password(), None, "nothing stored: ask");
        vault.set_password(&id, "kc").unwrap();
        assert_eq!(page.resolve_password().as_deref(), Some("kc"));
        let same = page.draft.clone();
        page.edit(same, "typed".into(), String::new());
        assert_eq!(
            page.resolve_password().as_deref(),
            Some("typed"),
            "typed wins"
        );

        let file_db = SavedConnection {
            scheme: "sqlite".into(),
            path: "/tmp/x.db".into(),
            ..SavedConnection::default()
        };
        page.edit(file_db, String::new(), String::new());
        assert_eq!(
            page.resolve_password().as_deref(),
            Some(""),
            "a file has no password"
        );
    }

    #[test]
    fn deleting_removes_the_row_the_file_entry_and_the_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let (one, two) = (server("one", ""), server("two", ""));
        let id = one.id;
        seed(dir.path(), vec![one, two]);
        let (mut page, vault) = page(dir.path());
        vault.set_password(&id, "stored").unwrap();
        assert!(
            page.delete_selected().is_err(),
            "quick connect cannot be deleted"
        );
        page.go(Target::Saved(id));
        assert!(page.can_delete());
        page.delete_selected().unwrap();
        assert_eq!(page.selection, Selection::Quick);
        assert_eq!(vault.password(&id), None);
        let left = store::load(dir.path()).unwrap().connections;
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].name, "two");
    }

    #[test]
    fn an_unreadable_file_shows_its_error_and_is_never_written() {
        let dir = tempfile::tempdir().unwrap();
        let path = store::file_path(dir.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "{ nope").unwrap();
        let (mut page, _) = page(dir.path());
        let banner = page.banner().expect("a banner");
        assert!(banner.contains("connections.json"), "{banner}");
        page.go(Target::New);
        assert!(page.save().is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ nope");
    }

    #[test]
    fn a_newer_file_gets_a_banner_and_is_never_written() {
        let dir = tempfile::tempdir().unwrap();
        let path = store::file_path(dir.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let text = r#"{"version": 3, "connections": []}"#;
        std::fs::write(&path, text).unwrap();
        let (mut page, _) = page(dir.path());
        assert!(page.banner().unwrap().contains("version 3"));
        assert!(page.save().is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    }

    #[test]
    fn going_to_the_row_already_showing_is_not_a_move() {
        let dir = tempfile::tempdir().unwrap();
        let conn = server("one", "");
        let id = conn.id;
        seed(dir.path(), vec![conn]);
        let (mut page, _) = page(dir.path());
        assert!(!page.is_move(Target::Quick));
        assert!(page.is_move(Target::New));
        assert!(page.is_move(Target::Saved(id)));
        page.go(Target::Saved(id));
        assert!(!page.is_move(Target::Saved(id)));
    }

    #[test]
    fn badges_are_two_letters() {
        let all: Vec<_> = CATALOG.iter().map(|d| badge(d.scheme)).collect();
        assert_eq!(
            all,
            [
                "PG", "Mo", "MS", "My", "SS", "ES", "Ed", "SL", "Rd", "Mq", "Kf", "NT"
            ]
        );
        assert_eq!(badge("duckdb"), "Du");
        assert_eq!(badge(""), "");
    }
}
