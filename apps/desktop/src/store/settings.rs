//! `<config dir>/dbclient/settings.json`: the options of the Settings window.
//!
//! Read key by key, not as one derived struct: a value of the wrong type (a hand edit, a
//! newer build) costs that one setting its default instead of the whole file, and a key this
//! build does not know is kept in `other` so that a save does not drop it.

use std::io;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use super::{set_aside, write_atomic};

/// Which colour scheme the window uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Appearance {
    System,
    Light,
    Dark,
}

impl Appearance {
    pub fn word(self) -> &'static str {
        match self {
            Appearance::System => "system",
            Appearance::Light => "light",
            Appearance::Dark => "dark",
        }
    }

    pub fn parse(word: &str) -> Option<Appearance> {
        match word {
            "system" => Some(Appearance::System),
            "light" => Some(Appearance::Light),
            "dark" => Some(Appearance::Dark),
            _ => None,
        }
    }
}

pub const FONT_SIZE_RANGE: std::ops::RangeInclusive<u8> = 10..=18;

/// The rows one page of the Content tab can hold. The last is the ceiling: more rows than that
/// are reached by turning the page, never by one read.
pub const PAGE_SIZES: [u32; 4] = [50, 100, 500, 1000];

#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    // General
    pub reopen_tabs: bool,
    /// `0` keeps all.
    pub history_limit: u32,
    pub appearance: Appearance,
    // Connections
    /// `0` is off. A saved connection's own value wins.
    pub keep_alive_seconds: u32,
    // Grid
    pub confirm_deletions: bool,
    /// Rows a table opens with: one of [`PAGE_SIZES`]. A tab's own choice (its footer) wins.
    pub content_page_size: u32,
    // Editor
    pub font_size: u8,
    /// 4 or 8.
    pub tab_width: u8,
    pub indent_with_spaces: bool,
    // Sidebar
    pub show_system_schemas: bool,
    // SQL library panel (right edge)
    pub sql_library_open: bool,
    /// Logical pixels.
    pub sql_library_width: u32,
    // MCP (read by Phase 19)
    pub mcp_enabled: bool,
    pub mcp_port: u16,
    pub mcp_row_cap: u32,
    /// Keys this build does not know, written back as they were.
    pub other: Map<String, Value>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            reopen_tabs: true,
            history_limit: super::history::DEFAULT_CAP as u32,
            appearance: Appearance::System,
            keep_alive_seconds: 60,
            confirm_deletions: true,
            content_page_size: PAGE_SIZES[0],
            font_size: 13,
            tab_width: 4,
            indent_with_spaces: true,
            show_system_schemas: false,
            sql_library_open: false,
            sql_library_width: 320,
            mcp_enabled: false,
            mcp_port: 8765,
            mcp_row_cap: 1000,
            other: Map::new(),
        }
    }
}

/// The panel's drag range, shared with the window so a stored width can never exceed it.
pub const LIBRARY_WIDTH_RANGE: std::ops::RangeInclusive<u32> = 260..=420;

const KNOWN: [&str; 15] = [
    "reopen_tabs",
    "history_limit",
    "appearance",
    "keep_alive_seconds",
    "confirm_deletions",
    "content_page_size",
    "font_size",
    "tab_width",
    "indent_with_spaces",
    "show_system_schemas",
    "sql_library_open",
    "sql_library_width",
    "mcp_enabled",
    "mcp_port",
    "mcp_row_cap",
];

fn uint<T: TryFrom<u64>>(map: &Map<String, Value>, key: &str, default: T) -> T {
    map.get(key)
        .and_then(Value::as_u64)
        .and_then(|n| T::try_from(n).ok())
        .unwrap_or(default)
}

fn flag(map: &Map<String, Value>, key: &str, default: bool) -> bool {
    map.get(key).and_then(Value::as_bool).unwrap_or(default)
}

impl Settings {
    /// Reads a settings object; anything missing or of the wrong type is the default, and a
    /// number outside its range is brought into it.
    pub fn from_map(mut map: Map<String, Value>) -> Settings {
        let d = Settings::default();
        let mut s = Settings {
            reopen_tabs: flag(&map, "reopen_tabs", d.reopen_tabs),
            history_limit: uint(&map, "history_limit", d.history_limit),
            appearance: map
                .get("appearance")
                .and_then(Value::as_str)
                .and_then(Appearance::parse)
                .unwrap_or(d.appearance),
            keep_alive_seconds: uint(&map, "keep_alive_seconds", d.keep_alive_seconds),
            confirm_deletions: flag(&map, "confirm_deletions", d.confirm_deletions),
            content_page_size: uint(&map, "content_page_size", d.content_page_size),
            font_size: uint(&map, "font_size", d.font_size),
            tab_width: uint(&map, "tab_width", d.tab_width),
            indent_with_spaces: flag(&map, "indent_with_spaces", d.indent_with_spaces),
            show_system_schemas: flag(&map, "show_system_schemas", d.show_system_schemas),
            sql_library_open: flag(&map, "sql_library_open", d.sql_library_open),
            sql_library_width: uint(&map, "sql_library_width", d.sql_library_width),
            mcp_enabled: flag(&map, "mcp_enabled", d.mcp_enabled),
            mcp_port: uint(&map, "mcp_port", d.mcp_port),
            mcp_row_cap: uint(&map, "mcp_row_cap", d.mcp_row_cap),
            other: Map::new(),
        };
        for key in KNOWN {
            map.remove(key);
        }
        s.other = map;
        s.clamp();
        s
    }

    /// Brings every value into the range the Settings window offers.
    pub fn clamp(&mut self) {
        self.font_size = self
            .font_size
            .clamp(*FONT_SIZE_RANGE.start(), *FONT_SIZE_RANGE.end());
        if self.tab_width != 4 && self.tab_width != 8 {
            self.tab_width = 4;
        }
        if self.mcp_port == 0 {
            self.mcp_port = 8765;
        }
        // The largest choice that is not more than what was asked for: a hand edit can neither
        // go past the ceiling nor land between two sizes the menu could not show as chosen.
        self.content_page_size = PAGE_SIZES
            .iter()
            .rev()
            .copied()
            .find(|size| *size <= self.content_page_size)
            .unwrap_or(PAGE_SIZES[0]);
        self.sql_library_width = self
            .sql_library_width
            .clamp(*LIBRARY_WIDTH_RANGE.start(), *LIBRARY_WIDTH_RANGE.end());
    }

    /// The object as it is written: the unknown keys first, then ours (ours win a clash).
    pub fn to_map(&self) -> Map<String, Value> {
        let mut map = self.other.clone();
        map.insert("reopen_tabs".into(), self.reopen_tabs.into());
        map.insert("history_limit".into(), self.history_limit.into());
        map.insert("appearance".into(), self.appearance.word().into());
        map.insert("keep_alive_seconds".into(), self.keep_alive_seconds.into());
        map.insert("confirm_deletions".into(), self.confirm_deletions.into());
        map.insert("content_page_size".into(), self.content_page_size.into());
        map.insert("font_size".into(), self.font_size.into());
        map.insert("tab_width".into(), self.tab_width.into());
        map.insert("indent_with_spaces".into(), self.indent_with_spaces.into());
        map.insert(
            "show_system_schemas".into(),
            self.show_system_schemas.into(),
        );
        map.insert("sql_library_open".into(), self.sql_library_open.into());
        map.insert("sql_library_width".into(), self.sql_library_width.into());
        map.insert("mcp_enabled".into(), self.mcp_enabled.into());
        map.insert("mcp_port".into(), self.mcp_port.into());
        map.insert("mcp_row_cap".into(), self.mcp_row_cap.into());
        map
    }
}

pub fn file_path(dir: &Path) -> PathBuf {
    dir.join("dbclient").join("settings.json")
}

/// Reads the settings. No file is the defaults; a file that is not a JSON object is set aside
/// (`settings.json.corrupt`) and also gives the defaults.
pub fn load(dir: &Path) -> Settings {
    let path = file_path(dir);
    let Ok(bytes) = std::fs::read(&path) else {
        return Settings::default();
    };
    match serde_json::from_slice::<Value>(&bytes) {
        Ok(Value::Object(map)) => Settings::from_map(map),
        _ => {
            set_aside(&path);
            Settings::default()
        }
    }
}

pub fn save(dir: &Path, settings: &Settings) -> io::Result<()> {
    let mut bytes =
        serde_json::to_vec_pretty(&Value::Object(settings.to_map())).map_err(io::Error::other)?;
    bytes.push(b'\n');
    write_atomic(&file_path(dir), &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_defaults_are_the_ones_the_brief_names() {
        let s = Settings::default();
        assert!(s.reopen_tabs);
        assert_eq!(s.history_limit, 200);
        assert_eq!(s.appearance, Appearance::System);
        assert_eq!(s.keep_alive_seconds, 60);
        assert!(s.confirm_deletions);
        assert_eq!(s.content_page_size, 50);
        assert_eq!((s.font_size, s.tab_width), (13, 4));
        assert!(s.indent_with_spaces);
        assert!(!s.show_system_schemas);
        assert!(!s.mcp_enabled);
        assert_eq!((s.mcp_port, s.mcp_row_cap), (8765, 1000));
    }

    #[test]
    fn the_library_panel_round_trips_and_its_width_stays_in_the_drag_range() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Settings::default();
        assert!(!s.sql_library_open, "closed until somebody opens it");
        s.sql_library_open = true;
        s.sql_library_width = 410;
        save(dir.path(), &s).unwrap();
        assert_eq!(load(dir.path()), s);
        let map = serde_json::json!({"sql_library_width": 5000});
        let wide = Settings::from_map(map.as_object().unwrap().clone());
        assert_eq!(
            wide.sql_library_width, 420,
            "a hand edit cannot push it off the window"
        );
    }

    /// A page is never larger than the ceiling, whatever the file says: the page size is what
    /// bounds one read of a table.
    #[test]
    fn the_page_size_is_one_of_the_four_choices() {
        let read = |value: serde_json::Value| {
            let map = serde_json::json!({ "content_page_size": value });
            Settings::from_map(map.as_object().unwrap().clone()).content_page_size
        };
        for size in PAGE_SIZES {
            assert_eq!(read(size.into()), size);
        }
        assert_eq!(read(1_000_000.into()), 1000, "nothing above the ceiling");
        assert_eq!(read(200.into()), 100, "between two choices: the one below");
        assert_eq!(read(7.into()), 50);
        assert_eq!(read(0.into()), 50);
        assert_eq!(read("many".into()), 50, "wrong type: the default");
        let dir = tempfile::tempdir().unwrap();
        let s = Settings {
            content_page_size: 500,
            ..Settings::default()
        };
        save(dir.path(), &s).unwrap();
        assert_eq!(load(dir.path()).content_page_size, 500);
    }

    #[test]
    fn no_file_is_the_defaults() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load(dir.path()), Settings::default());
    }

    #[test]
    fn unknown_keys_survive_a_load_and_save() {
        let dir = tempfile::tempdir().unwrap();
        let path = file_path(dir.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            r#"{"font_size": 15, "from_the_future": {"a": [1, 2]}, "zzz": "kept"}"#,
        )
        .unwrap();
        let mut s = load(dir.path());
        assert_eq!(s.font_size, 15);
        s.history_limit = 0;
        save(dir.path(), &s).unwrap();
        let back: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(back["from_the_future"], serde_json::json!({"a": [1, 2]}));
        assert_eq!(back["zzz"], "kept");
        assert_eq!(back["history_limit"], 0);
        assert_eq!(back["font_size"], 15);
        assert_eq!(load(dir.path()), s);
    }

    #[test]
    fn a_wrong_typed_or_out_of_range_value_costs_only_that_setting() {
        let map = serde_json::json!({
            "reopen_tabs": "yes",
            "font_size": 99,
            "tab_width": 3,
            "appearance": "sepia",
            "history_limit": 5,
            "mcp_port": 70000,
        });
        let s = Settings::from_map(map.as_object().unwrap().clone());
        assert!(s.reopen_tabs, "wrong type: the default");
        assert_eq!(s.font_size, 18, "clamped into 10..=18");
        assert_eq!(s.tab_width, 4);
        assert_eq!(s.appearance, Appearance::System);
        assert_eq!(s.history_limit, 5, "the good key is kept");
        assert_eq!(s.mcp_port, 8765, "does not fit a port: the default");
    }

    #[test]
    fn a_file_that_is_not_an_object_is_set_aside() {
        let dir = tempfile::tempdir().unwrap();
        let path = file_path(dir.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "[1, 2").unwrap();
        assert_eq!(load(dir.path()), Settings::default());
        assert!(!path.exists());
        assert!(path.with_file_name("settings.json.corrupt").exists());
    }
}
