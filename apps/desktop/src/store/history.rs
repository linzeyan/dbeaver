//! `<config dir>/dbclient/history.json`: every statement the Query view and the Content tab
//! sent, newest first, capped.

use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{set_aside, write_atomic};

/// Entries kept when nothing says otherwise: the default of the History limit setting. `0` means
/// keep all.
pub const DEFAULT_CAP: usize = 200;

const VERSION: u32 = 1;

/// Where a statement came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Origin {
    /// Typed in the Query view.
    Typed,
    /// Written by the Content tab to show a table.
    Browse,
    /// Written by a grid edit (Phase 12).
    Edit,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub statement: String,
    pub origin: Origin,
    pub scheme: String,
    pub connection_label: String,
    /// The saved connection the statement ran on (its id), so that inserting it from the library
    /// can open a tab on that connection while it still exists. `None` for an unsaved one.
    #[serde(default)]
    pub connection: Option<String>,
    /// Seconds since the Unix epoch.
    pub started_at: u64,
    pub ms: u64,
    pub rows: Option<u64>,
    pub error: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct File {
    version: u32,
    entries: Vec<Entry>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct History {
    entries: Vec<Entry>,
    cap: usize,
}

impl History {
    pub fn new(cap: usize) -> Self {
        History {
            entries: Vec::new(),
            cap,
        }
    }

    /// Changes the cap (the History limit setting) and drops what no longer fits.
    pub fn set_cap(&mut self, cap: usize) {
        self.cap = cap;
        self.trim();
    }

    /// Newest first.
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// Puts `entry` first and drops the oldest past the cap.
    pub fn record(&mut self, entry: Entry) {
        self.entries.insert(0, entry);
        self.trim();
    }

    fn trim(&mut self) {
        if self.cap > 0 && self.entries.len() > self.cap {
            self.entries.truncate(self.cap);
        }
    }

    /// Entries whose statement or connection name contains `needle`, ignoring case; all of them for
    /// a blank one. Newest first. Each is paired with its index in [`History::entries`].
    pub fn filter(&self, needle: &str) -> Vec<(usize, &Entry)> {
        let needle = needle.trim().to_lowercase();
        self.entries
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                needle.is_empty()
                    || e.statement.to_lowercase().contains(&needle)
                    || e.connection_label.to_lowercase().contains(&needle)
            })
            .collect()
    }
}

pub fn file_path(dir: &Path) -> PathBuf {
    dir.join("dbclient").join("history.json")
}

/// Reads the history. A missing file is an empty history; an unreadable one is set aside
/// (`history.json.corrupt`) and also gives an empty one.
pub fn load(dir: &Path, cap: usize) -> History {
    let path = file_path(dir);
    let mut history = History::new(cap);
    let Ok(bytes) = std::fs::read(&path) else {
        return history;
    };
    match serde_json::from_slice::<File>(&bytes) {
        Ok(file) if file.version <= VERSION => {
            history.entries = file.entries;
            history.trim();
        }
        // A newer file is left where it is; `save` will replace it, as it is only history.
        Ok(_) => {}
        Err(_) => set_aside(&path),
    }
    history
}

pub fn save(dir: &Path, history: &History) -> io::Result<()> {
    let file = File {
        version: VERSION,
        entries: history.entries.clone(),
    };
    let mut bytes = serde_json::to_vec_pretty(&file).map_err(io::Error::other)?;
    bytes.push(b'\n');
    write_atomic(&file_path(dir), &bytes)
}

/// Seconds since the epoch, now.
pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// `just now`, `5 min ago`, `3 h ago`, `2 d ago`. Relative, because a clock time would need a
/// time zone this build does not look up.
pub fn age(started_at: u64, now: u64) -> String {
    let secs = now.saturating_sub(started_at);
    match secs {
        0..=44 => "just now".into(),
        45..=3_599 => format!("{} min ago", secs.div_ceil(60).max(1)),
        3_600..=86_399 => format!("{} h ago", secs / 3_600),
        _ => format!("{} d ago", secs / 86_400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(statement: &str) -> Entry {
        Entry {
            statement: statement.into(),
            origin: Origin::Typed,
            scheme: "sqlite".into(),
            connection_label: "local".into(),
            connection: None,
            started_at: 1_000,
            ms: 3,
            rows: Some(1),
            error: None,
        }
    }

    #[test]
    fn newest_comes_first() {
        let mut h = History::new(10);
        h.record(entry("a"));
        h.record(entry("b"));
        let s: Vec<_> = h.entries().iter().map(|e| e.statement.as_str()).collect();
        assert_eq!(s, ["b", "a"]);
    }

    #[test]
    fn the_cap_drops_the_oldest() {
        let mut h = History::new(3);
        for s in ["1", "2", "3", "4", "5"] {
            h.record(entry(s));
        }
        let s: Vec<_> = h.entries().iter().map(|e| e.statement.as_str()).collect();
        assert_eq!(s, ["5", "4", "3"]);
    }

    #[test]
    fn lowering_the_cap_trims_at_once_and_zero_keeps_all_again() {
        let mut h = History::new(0);
        for s in ["1", "2", "3", "4"] {
            h.record(entry(s));
        }
        h.set_cap(2);
        let s: Vec<_> = h.entries().iter().map(|e| e.statement.as_str()).collect();
        assert_eq!(s, ["4", "3"]);
        h.set_cap(0);
        h.record(entry("5"));
        assert_eq!(h.entries().len(), 3);
    }

    #[test]
    fn a_cap_of_zero_keeps_everything() {
        let mut h = History::new(0);
        for i in 0..500 {
            h.record(entry(&i.to_string()));
        }
        assert_eq!(h.entries().len(), 500);
    }

    #[test]
    fn the_default_cap_is_200() {
        let mut h = History::new(DEFAULT_CAP);
        for i in 0..250 {
            h.record(entry(&i.to_string()));
        }
        assert_eq!(h.entries().len(), 200);
        assert_eq!(h.entries()[0].statement, "249");
    }

    #[test]
    fn the_filter_ignores_case_and_keeps_order() {
        let mut h = History::new(10);
        h.record(entry("select 1"));
        h.record(entry("DELETE FROM t"));
        h.record(entry("Select 2"));
        let hits: Vec<_> = h
            .filter("SELECT")
            .into_iter()
            .map(|(i, e)| (i, e.statement.as_str()))
            .collect();
        assert_eq!(hits, [(0, "Select 2"), (2, "select 1")]);
        assert_eq!(h.filter("  ").len(), 3);
    }

    #[test]
    fn the_filter_also_matches_the_connection_name() {
        let mut h = History::new(10);
        let mut other = entry("select 1");
        other.connection_label = "Warehouse".into();
        h.record(entry("select 2"));
        h.record(other);
        let hits: Vec<_> = h.filter("wareh").into_iter().map(|(i, _)| i).collect();
        assert_eq!(
            hits,
            [0],
            "the library's filter covers connection names too"
        );
    }

    #[test]
    fn it_survives_a_round_trip_and_a_corrupt_file_is_set_aside() {
        let dir = tempfile::tempdir().unwrap();
        let mut h = History::new(10);
        let mut failed = entry("SELEC 1");
        failed.error = Some("near \"SELEC\"".into());
        failed.origin = Origin::Browse;
        h.record(entry("é 😀"));
        h.record(failed);
        save(dir.path(), &h).unwrap();
        assert_eq!(load(dir.path(), 10), h);

        std::fs::write(file_path(dir.path()), "{ not json").unwrap();
        assert!(load(dir.path(), 10).entries().is_empty());
        assert!(!file_path(dir.path()).exists());
        assert!(dir.path().join("dbclient/history.json.corrupt").exists());
    }

    #[test]
    fn ages_read_relative() {
        assert_eq!(age(100, 110), "just now");
        assert_eq!(age(0, 300), "5 min ago");
        assert_eq!(age(0, 7_300), "2 h ago");
        assert_eq!(age(0, 200_000), "2 d ago");
        assert_eq!(age(500, 100), "just now");
    }
}
