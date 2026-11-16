//! The saved-connections file, shared with the Swift app.
//!
//! `<config dir>/dbclient/connections.json`, `{ "version": 1, "connections": [...] }`, one
//! flat object per connection. Read from `SavedConnection.Raw` and `ConnectionStore` in
//! `apps/macos/Sources/DbClient`; where the two disagree, the Swift side wins.
//!
//! No password is ever in this file: those are in the credential store (`secrets`).

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use dbengine::registry::{CATALOG, Catalogued, Shape};
use dbengine::ssh::SshFields;
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};
use uuid::Uuid;

/// The newest file shape this build understands. A file numbered higher is read as empty
/// and never written over, exactly as the Swift app treats it.
pub const CURRENT_VERSION: i64 = 1;

/// One saved connection, field for field as the file spells it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SavedConnection {
    #[serde(deserialize_with = "lenient_uuid", serialize_with = "upper_uuid")]
    pub id: Uuid,
    pub name: String,
    pub color: String,
    pub folder: String,
    pub scheme: String,
    pub host: String,
    pub port: String,
    pub database: String,
    pub user: String,
    pub path: String,
    pub server: String,
    pub ssl_mode: String,
    pub ssl_root_cert: String,
    pub ssh_host: String,
    pub ssh_port: String,
    pub ssh_user: String,
    pub ssh_key_path: String,
    pub timeout_seconds: i64,
    /// Absent means "whatever the settings default is", so `None` writes no key.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keep_alive_seconds: Option<i64>,
    pub read_only: bool,
    pub production: bool,
    pub saves_password: bool,
    #[serde(rename = "exposedToMCP")]
    pub exposed_to_mcp: bool,
    /// Fields this build does not know, kept so a save does not drop them.
    #[serde(flatten)]
    pub other: Map<String, Value>,
}

/// A hand-written entry that names no `id` gets a fresh one, as in Swift; so does one whose
/// `id` is not a UUID. Either way the entry stays in the list rather than emptying it.
fn lenient_uuid<'de, D: Deserializer<'de>>(d: D) -> Result<Uuid, D::Error> {
    let text = Option::<String>::deserialize(d)?.unwrap_or_default();
    Ok(Uuid::parse_str(text.trim()).unwrap_or_else(|_| Uuid::new_v4()))
}

/// Swift's `UUID.uuidString` is upper case, and the Keychain account is that string; a file
/// this build writes should read the same to a person diffing the two apps' output.
fn upper_uuid<S: Serializer>(id: &Uuid, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(id.hyphenated().encode_upper(&mut Uuid::encode_buffer()))
}

impl Default for SavedConnection {
    /// What an entry with every key missing means: Swift's own defaults for the optional keys.
    /// A fresh id, because Swift mints one for an entry that arrived without.
    fn default() -> Self {
        SavedConnection {
            id: Uuid::new_v4(),
            name: String::new(),
            color: "none".into(),
            folder: String::new(),
            scheme: String::new(),
            host: String::new(),
            port: String::new(),
            database: String::new(),
            user: String::new(),
            path: String::new(),
            server: String::new(),
            ssl_mode: "prefer".into(),
            ssl_root_cert: String::new(),
            ssh_host: String::new(),
            ssh_port: String::new(),
            ssh_user: String::new(),
            ssh_key_path: String::new(),
            timeout_seconds: 10,
            keep_alive_seconds: None,
            read_only: false,
            production: false,
            // Absent reads as true in Swift: an entry from before the key existed has
            // always kept its password.
            saves_password: true,
            exposed_to_mcp: false,
            other: Map::new(),
        }
    }
}

/// The colours a connection can carry, in the order the swatches are drawn.
pub const COLORS: [&str; 8] = [
    "none", "red", "orange", "yellow", "green", "blue", "purple", "grey",
];

/// The five `sslmode` words, in the order the picker lists them.
pub const SSL_MODES: [&str; 5] = ["disable", "prefer", "require", "verify-ca", "verify-full"];

pub fn color_index(color: &str) -> usize {
    COLORS.iter().position(|c| *c == color).unwrap_or(0)
}

impl SavedConnection {
    /// A blank form: the first catalogued driver and Swift's defaults.
    pub fn draft() -> Self {
        SavedConnection {
            scheme: CATALOG.first().map_or("", |d| d.scheme).to_owned(),
            ..SavedConnection::default()
        }
    }

    pub fn driver(&self) -> Option<&'static Catalogued> {
        CATALOG.iter().find(|d| d.scheme == self.scheme)
    }

    pub fn is_file(&self) -> bool {
        self.driver()
            .is_some_and(|d| matches!(d.shape, Shape::File))
    }

    /// `Swift's folderPath`: split on `/`, trim, drop empties, rejoin.
    pub fn folder_path(&self) -> String {
        self.folder
            .split('/')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("/")
    }

    /// Where this points, as a label: `user@host/database`, or the path for a file.
    /// Empty when nothing has been typed.
    pub fn address(&self) -> String {
        if self.is_file() {
            return self.path.trim().to_owned();
        }
        let (user, host, db) = (self.user.trim(), self.host.trim(), self.database.trim());
        let mut out = String::new();
        if !user.is_empty() {
            out.push_str(user);
            out.push('@');
        }
        out.push_str(host);
        if !db.is_empty() {
            out.push('/');
            out.push_str(db);
        }
        out
    }

    /// What a list row or tab calls this connection: its name, else its address, else
    /// "Untitled" — never blank, because a row with no text cannot be clicked with confidence.
    pub fn title(&self) -> String {
        let name = self.name.trim();
        if !name.is_empty() {
            return name.to_owned();
        }
        let address = self.address();
        if address.is_empty() {
            "Untitled".into()
        } else {
            address
        }
    }

    /// Repairs what a hand-edited file may hold, the way Swift's decoder does.
    fn normalised(mut self) -> Self {
        if self.timeout_seconds < 0 {
            self.timeout_seconds = 10;
        }
        if self.keep_alive_seconds.is_some_and(|k| k < 0) {
            self.keep_alive_seconds = None;
        }
        self
    }
}

/// The file as a whole.
#[derive(Clone, Debug, PartialEq)]
pub struct ConnectionFile {
    pub version: i64,
    pub connections: Vec<SavedConnection>,
}

impl Default for ConnectionFile {
    fn default() -> Self {
        ConnectionFile {
            version: CURRENT_VERSION,
            connections: Vec::new(),
        }
    }
}

/// `<dir>/dbclient/connections.json`, where `dir` is [`super::paths::config_dir`].
pub fn file_path(dir: &Path) -> PathBuf {
    dir.join("dbclient").join("connections.json")
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

/// Reads the file. A missing file is an empty one. A file numbered above
/// [`CURRENT_VERSION`] is also empty, and its entries are not even parsed (they may be in a
/// shape this build would misread). A file that is not valid JSON, or whose entries cannot
/// be read, is an `InvalidData` error naming the file and the parse error: the caller keeps
/// the original and must not write over it.
pub fn load(dir: &Path) -> io::Result<ConnectionFile> {
    let path = file_path(dir);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(ConnectionFile::default()),
        Err(e) => return Err(e),
    };
    let here = path.display();
    let value: Value =
        serde_json::from_slice(&bytes).map_err(|e| invalid(format!("{here}: {e}")))?;
    let object = value
        .as_object()
        .ok_or_else(|| invalid(format!("{here}: the top level is not a JSON object")))?;
    let version = match object.get("version") {
        None | Some(Value::Null) => CURRENT_VERSION,
        Some(v) => v
            .as_i64()
            .ok_or_else(|| invalid(format!("{here}: \"version\" is not a whole number")))?,
    };
    if version > CURRENT_VERSION {
        return Ok(ConnectionFile {
            version,
            connections: Vec::new(),
        });
    }
    let connections = match object.get("connections") {
        None | Some(Value::Null) => Vec::new(),
        Some(list) => serde_json::from_value::<Vec<SavedConnection>>(list.clone())
            .map_err(|e| invalid(format!("{here}: {e}")))?
            .into_iter()
            .map(SavedConnection::normalised)
            .collect(),
    };
    Ok(ConnectionFile {
        version,
        connections,
    })
}

/// Rebuilds a value with every object's keys in sorted order. `serde_json::Map` only sorts
/// itself without the `preserve_order` feature, and this workspace turns that on (through
/// `bson`), so the order is made here and holds either way.
fn sorted(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<String> = map.keys().cloned().collect();
            keys.sort();
            let mut out = Map::new();
            let mut map = map;
            for key in keys {
                if let Some(v) = map.remove(&key) {
                    out.insert(key, sorted(v));
                }
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.into_iter().map(sorted).collect()),
        other => other,
    }
}

/// `serde_json`'s pretty printer with `"key" : value`, the spacing Foundation's
/// `.prettyPrinted` writes, so the two apps do not rewrite each other's lines.
struct SwiftStyle<'a>(serde_json::ser::PrettyFormatter<'a>);

impl serde_json::ser::Formatter for SwiftStyle<'_> {
    fn begin_array<W: ?Sized + Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.0.begin_array(w)
    }
    fn end_array<W: ?Sized + Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.0.end_array(w)
    }
    fn begin_array_value<W: ?Sized + Write>(&mut self, w: &mut W, first: bool) -> io::Result<()> {
        self.0.begin_array_value(w, first)
    }
    fn end_array_value<W: ?Sized + Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.0.end_array_value(w)
    }
    fn begin_object<W: ?Sized + Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.0.begin_object(w)
    }
    fn end_object<W: ?Sized + Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.0.end_object(w)
    }
    fn begin_object_key<W: ?Sized + Write>(&mut self, w: &mut W, first: bool) -> io::Result<()> {
        self.0.begin_object_key(w, first)
    }
    fn begin_object_value<W: ?Sized + Write>(&mut self, w: &mut W) -> io::Result<()> {
        w.write_all(b" : ")
    }
    fn end_object_value<W: ?Sized + Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.0.end_object_value(w)
    }
}

fn render(file: &ConnectionFile) -> io::Result<Vec<u8>> {
    let mut entries = Vec::with_capacity(file.connections.len());
    for connection in &file.connections {
        let mut tidy = connection.clone();
        // Written back tidied, so a saved file holds one spelling of a folder.
        tidy.folder = tidy.folder_path();
        entries.push(serde_json::to_value(&tidy).map_err(io::Error::other)?);
    }
    let mut root = Map::new();
    root.insert("version".into(), Value::from(file.version));
    root.insert("connections".into(), Value::Array(entries));
    let value = sorted(Value::Object(root));

    let mut out = Vec::new();
    {
        let formatter = SwiftStyle(serde_json::ser::PrettyFormatter::with_indent(b"  "));
        let mut serializer = serde_json::Serializer::with_formatter(&mut out, formatter);
        value.serialize(&mut serializer).map_err(io::Error::other)?;
    }
    out.push(b'\n');
    Ok(out)
}

/// What is on disk now must be something this save may replace: absent, or a readable
/// version-1 file. An unreadable or newer file is someone's work this build cannot
/// represent, and it is kept.
fn check_replaceable(dir: &Path) -> io::Result<()> {
    match load(dir) {
        Ok(on_disk) if on_disk.version > CURRENT_VERSION => {
            Err(newer(&file_path(dir), on_disk.version))
        }
        Ok(_) => Ok(()),
        Err(e) => Err(e),
    }
}

fn newer(path: &Path, version: i64) -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        format!(
            "{} is version {version}, newer than this build understands ({CURRENT_VERSION}); it was left alone",
            path.display()
        ),
    )
}

/// Writes the whole list: pretty, sorted keys, newline-terminated, to a temporary file in
/// the same directory and renamed over the target, mode 0600 from the moment it exists.
///
/// Refuses (and writes nothing) when `file.version` is newer than this build knows, and when
/// the file already on disk is newer or unreadable.
pub fn save(dir: &Path, file: &ConnectionFile) -> io::Result<()> {
    let path = file_path(dir);
    if file.version > CURRENT_VERSION {
        return Err(newer(&path, file.version));
    }
    check_replaceable(dir)?;
    let bytes = render(file)?;
    let parent = path.parent().expect("file_path has a parent");
    fs::create_dir_all(parent)?;

    let temporary = parent.join(format!(".connections.json.{}.tmp", std::process::id()));
    let written = (|| {
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut handle = options.open(&temporary)?;
        handle.write_all(&bytes)?;
        handle.sync_all()?;
        drop(handle);
        fs::rename(&temporary, &path)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    written
}

/// Port of `ConnectionSettings.connectionString(password:)`.
///
/// - A file shape is `<scheme>://` + the path with a leading `/` ensured. The path is not
///   percent-encoded: the SQLite driver takes everything after `://` as the file name, so an
///   encoded space would name a different file.
/// - A server shape is `scheme://user:password@host:port/database`. Fields are trimmed, the
///   password is not. The password is left out when empty (`:@` would state something the form
///   did not), and percent-encoded when present.
/// - `sslmode` / `sslrootcert` only when the driver honours them: `prefer` writes nothing,
///   and the root certificate only for `verify-ca` / `verify-full`.
pub fn connection_url(c: &SavedConnection, password: &str) -> String {
    if c.is_file() {
        let path = c.path.trim();
        let slash = if path.starts_with('/') { "" } else { "/" };
        return format!("{}://{slash}{path}", c.scheme);
    }

    let host = c.host.trim();
    let user = c.user.trim();
    let port = c.port.trim().parse::<u16>().ok();
    let database = c.database.trim();

    // Kafka: `host` holds comma-separated bootstrap servers, which `url::Url` cannot
    // represent, and `database` holds the SASL mechanism (plain, scram-sha-256, scram-sha-512).
    if c.scheme == "kafka" {
        let servers: Vec<&str> = host
            .split(',')
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .collect();
        let mut text = String::from("kafka://");
        if !user.is_empty() {
            text.push_str(&utf8_percent_encode(user, NON_ALPHANUMERIC).to_string());
            if !password.is_empty() {
                text.push(':');
                text.push_str(&utf8_percent_encode(password, NON_ALPHANUMERIC).to_string());
            }
            text.push('@');
        }
        text.push_str(&servers.join(","));
        if !database.is_empty() {
            text.push_str("/?sasl=");
            text.push_str(&utf8_percent_encode(database, NON_ALPHANUMERIC).to_string());
        }
        return text;
    }

    let built = url::Url::parse(&format!("{}://", c.scheme))
        .ok()
        .and_then(|mut u| {
            if !host.is_empty() {
                u.set_host(Some(host)).ok()?;
            }
            if !user.is_empty() {
                u.set_username(user).ok()?;
            }
            // Elasticsearch: a password with no user is an API key, which the driver reads
            // from `?api_key=` (added below), not a credential for an empty user name.
            let api_key = matches!(c.scheme.as_str(), "elasticsearch" | "nats") && user.is_empty();
            if !password.is_empty() && !api_key {
                u.set_password(Some(password)).ok()?;
            }
            if let Some(port) = port {
                u.set_port(Some(port)).ok()?;
            }
            u.set_path(&format!("/{database}"));
            Some(u)
        });
    let mut text = match built {
        Some(u) => u.to_string(),
        // A scheme or host the URL grammar rejects: still produce something the core will
        // refuse with its own sentence, rather than panic. No password in it.
        None => format!("{}://{host}", c.scheme),
    };

    // NATS: a password with no user is a token, which the driver reads from `?token=`.
    if c.scheme == "nats" && user.is_empty() && !password.is_empty() {
        text.push_str("?token=");
        text.push_str(&utf8_percent_encode(password, NON_ALPHANUMERIC).to_string());
    }

    if c.scheme == "elasticsearch" && user.is_empty() && !password.is_empty() {
        text.push_str("?api_key=");
        text.push_str(&utf8_percent_encode(password, NON_ALPHANUMERIC).to_string());
    }

    // SQL Server spells TLS in its own settings: `Require` encrypts without verifying the
    // certificate (what a development server with a self-signed one needs), `Disable` asks for
    // no encryption; Prefer (the default) and the Verify modes leave the driver's default, which
    // verifies.
    if c.scheme == "sqlserver" {
        match c.ssl_mode.as_str() {
            "require" => text.push_str("?TrustServerCertificate=true"),
            "disable" => text.push_str("?Encrypt=false"),
            _ => {}
        }
    }

    if c.driver().is_some_and(|d| d.honours_sslmode) {
        let mut query: Vec<String> = Vec::new();
        if c.ssl_mode != "prefer" && SSL_MODES.contains(&c.ssl_mode.as_str()) {
            query.push(format!("sslmode={}", c.ssl_mode));
        }
        let ca = c.ssl_root_cert.trim();
        if !ca.is_empty() && matches!(c.ssl_mode.as_str(), "verify-ca" | "verify-full") {
            query.push(format!(
                "sslrootcert={}",
                utf8_percent_encode(ca, NON_ALPHANUMERIC)
            ));
        }
        if !query.is_empty() {
            text.push('?');
            text.push_str(&query.join("&"));
        }
    }
    text
}

/// Port of `AppModel.bastion(for:secret:)`. `None` when `ssh_host` is blank. The same
/// `secret` field is a password, or a key's passphrase when a key file is named; neither
/// means the ssh-agent, which the core reads from empty strings, so the empties are kept.
pub fn ssh_fields<'a>(
    c: &'a SavedConnection,
    secret: &'a str,
    known_hosts: &'a str,
) -> Option<SshFields<'a>> {
    let host = c.ssh_host.trim();
    if host.is_empty() {
        return None;
    }
    let key = c.ssh_key_path.trim();
    Some(SshFields {
        host: Some(host),
        port: c.ssh_port.trim().parse::<u16>().unwrap_or(22),
        user: Some(c.ssh_user.trim()),
        password: if key.is_empty() { Some(secret) } else { None },
        key_path: if key.is_empty() { None } else { Some(key) },
        passphrase: if key.is_empty() { None } else { Some(secret) },
        known_hosts: Some(known_hosts),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every `Raw` field, plus one this build has never heard of.
    const FIXTURE: &str = r#"{
  "connections" : [
    {
      "color" : "green",
      "database" : "orders",
      "exposedToMCP" : true,
      "folder" : "clients/acme",
      "futureField" : 1,
      "host" : "db.example.com",
      "id" : "2E7C4B1A-9F3D-4C88-B0A1-7E5D6C3F2A10",
      "keepAliveSeconds" : 30,
      "name" : "Acme prod",
      "path" : "",
      "port" : "5432",
      "production" : true,
      "readOnly" : true,
      "savesPassword" : false,
      "scheme" : "postgres",
      "server" : "PostgreSQL 16.2",
      "sshHost" : "bastion.example.com",
      "sshKeyPath" : "/Users/me/.ssh/id_ed25519",
      "sshPort" : "2222",
      "sshUser" : "me",
      "sslMode" : "verify-full",
      "sslRootCert" : "/etc/ssl/acme.pem",
      "timeoutSeconds" : 25,
      "user" : "app"
    }
  ],
  "version" : 1
}
"#;

    fn write_raw(dir: &Path, text: &str) {
        let path = file_path(dir);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn pg() -> SavedConnection {
        SavedConnection {
            scheme: "postgres".into(),
            host: "db.local".into(),
            port: "5432".into(),
            database: "app".into(),
            user: "me".into(),
            ..SavedConnection::default()
        }
    }

    #[test]
    fn a_swift_written_file_round_trips_without_losing_fields() {
        let dir = tempfile::tempdir().unwrap();
        write_raw(dir.path(), FIXTURE);

        let first = load(dir.path()).unwrap();
        assert_eq!(first.version, 1);
        let c = &first.connections[0];
        assert_eq!(c.name, "Acme prod");
        assert_eq!(c.keep_alive_seconds, Some(30));
        assert!(c.exposed_to_mcp && c.production && c.read_only && !c.saves_password);
        assert_eq!(c.ssl_mode, "verify-full");
        assert_eq!(c.other.get("futureField"), Some(&Value::from(1)));

        save(dir.path(), &first).unwrap();
        let second = load(dir.path()).unwrap();
        assert_eq!(first, second);
        assert_eq!(
            second.connections[0].other.get("futureField"),
            Some(&Value::from(1))
        );

        // The file this build writes is the file Swift wrote, byte for byte.
        let written = fs::read_to_string(file_path(dir.path())).unwrap();
        assert_eq!(written, FIXTURE);
    }

    #[test]
    fn a_file_from_a_newer_version_is_neither_read_nor_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let text = r#"{"version": 2, "connections": [{"id": 12, "shape": "from the future"}]}"#;
        write_raw(dir.path(), text);

        let loaded = load(dir.path()).unwrap();
        assert_eq!(loaded.version, 2);
        assert!(loaded.connections.is_empty(), "not read");

        let error = save(dir.path(), &loaded).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        // Even a caller that hands over a fresh version-1 file does not clobber it.
        assert!(save(dir.path(), &ConnectionFile::default()).is_err());
        assert_eq!(
            fs::read_to_string(file_path(dir.path())).unwrap(),
            text,
            "not overwritten"
        );
    }

    #[test]
    fn a_file_that_does_not_parse_is_reported_and_kept() {
        let dir = tempfile::tempdir().unwrap();
        let text = "{\"connections\": [oops";
        write_raw(dir.path(), text);

        let error = load(dir.path()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("connections.json"), "{error}");
        assert!(save(dir.path(), &ConnectionFile::default()).is_err());
        assert_eq!(fs::read_to_string(file_path(dir.path())).unwrap(), text);
    }

    #[test]
    fn a_missing_file_is_an_empty_one() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load(dir.path()).unwrap(), ConnectionFile::default());
    }

    /// The exact shape `tools/mcp-smoke.sh` writes: no version, nine keys.
    #[test]
    fn a_hand_written_minimal_file_loads() {
        let dir = tempfile::tempdir().unwrap();
        write_raw(
            dir.path(),
            r#"{"connections": [
  {"id": "2E7C4B1A-9F3D-4C88-B0A1-7E5D6C3F2A10", "name": "exposed",
   "scheme": "sqlite", "host": "", "port": "", "database": "", "user": "",
   "path": "/tmp/x.db", "exposedToMCP": true},
  {"id": "3F8D5C2B-A04E-4D99-C1B2-8F6E7D4A3B21", "name": "hidden",
   "scheme": "sqlite", "host": "", "port": "", "database": "", "user": "",
   "path": "/tmp/x.db", "exposedToMCP": false}
]}"#,
        );
        let file = load(dir.path()).unwrap();
        assert_eq!(file.version, 1);
        assert_eq!(file.connections.len(), 2);
        let c = &file.connections[0];
        assert_eq!(c.id.to_string(), "2e7c4b1a-9f3d-4c88-b0a1-7e5d6c3f2a10");
        assert_eq!(c.name, "exposed");
        assert_eq!(c.path, "/tmp/x.db");
        assert!(c.exposed_to_mcp);
        assert!(!file.connections[1].exposed_to_mcp);
        // Defaults for everything the file left out.
        assert_eq!(c.color, "none");
        assert_eq!(c.ssl_mode, "prefer");
        assert_eq!(c.timeout_seconds, 10);
        assert_eq!(c.keep_alive_seconds, None);
        assert!(c.saves_password && !c.read_only && !c.production);
        assert!(c.other.is_empty());
    }

    #[test]
    fn a_missing_or_bad_id_is_minted_and_bad_numbers_are_repaired() {
        let dir = tempfile::tempdir().unwrap();
        write_raw(
            dir.path(),
            r#"{"connections": [{"scheme": "sqlite", "timeoutSeconds": -5, "keepAliveSeconds": -1},
                                {"id": "not-a-uuid", "scheme": "sqlite"}]}"#,
        );
        let file = load(dir.path()).unwrap();
        assert_eq!(file.connections.len(), 2);
        assert_ne!(file.connections[0].id, file.connections[1].id);
        assert_eq!(file.connections[0].timeout_seconds, 10);
        assert_eq!(file.connections[0].keep_alive_seconds, None);
    }

    #[test]
    fn keys_are_sorted_and_an_absent_keep_alive_writes_no_key() {
        let dir = tempfile::tempdir().unwrap();
        let file = ConnectionFile {
            version: 1,
            connections: vec![pg()],
        };
        save(dir.path(), &file).unwrap();
        let text = fs::read_to_string(file_path(dir.path())).unwrap();
        assert!(!text.contains("keepAliveSeconds"));
        let keys: Vec<&str> = text
            .lines()
            .filter(|l| l.starts_with("      \""))
            .map(|l| l.trim().split('"').nth(1).unwrap())
            .collect();
        let mut expected = keys.clone();
        expected.sort();
        assert_eq!(keys, expected);
        assert!(text.ends_with("}\n"));
    }

    #[test]
    fn folders_are_written_tidied() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = pg();
        c.folder = " /clients//acme / ".into();
        save(
            dir.path(),
            &ConnectionFile {
                version: 1,
                connections: vec![c],
            },
        )
        .unwrap();
        assert_eq!(
            load(dir.path()).unwrap().connections[0].folder,
            "clients/acme"
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_saved_file_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let file = ConnectionFile {
            version: 1,
            connections: vec![pg()],
        };
        save(dir.path(), &file).unwrap();
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&file_path(dir.path())), 0o600);

        // Replacing a file somebody left world-readable makes it private too.
        fs::set_permissions(file_path(dir.path()), fs::Permissions::from_mode(0o644)).unwrap();
        save(dir.path(), &file).unwrap();
        assert_eq!(mode(&file_path(dir.path())), 0o600);
    }

    // ---- connection_url ----

    #[test]
    fn postgres_with_sslmode_prefer_has_no_query() {
        assert_eq!(
            connection_url(&pg(), "secret"),
            "postgres://me:secret@db.local:5432/app"
        );
    }

    #[test]
    fn verify_full_carries_the_root_certificate() {
        let mut c = pg();
        c.ssl_mode = "verify-full".into();
        c.ssl_root_cert = "/etc/ssl/my ca.pem".into();
        assert_eq!(
            connection_url(&c, "pw"),
            "postgres://me:pw@db.local:5432/app?sslmode=verify-full&sslrootcert=%2Fetc%2Fssl%2Fmy%20ca%2Epem"
        );
        // The certificate is only named for the modes that check it.
        c.ssl_mode = "require".into();
        assert_eq!(
            connection_url(&c, "pw"),
            "postgres://me:pw@db.local:5432/app?sslmode=require"
        );
        c.ssl_mode = "disable".into();
        assert_eq!(
            connection_url(&c, "pw"),
            "postgres://me:pw@db.local:5432/app?sslmode=disable"
        );
    }

    #[test]
    fn a_password_with_at_and_slash_is_percent_encoded() {
        let url = connection_url(&pg(), "p@ss/word:1");
        assert_eq!(url, "postgres://me:p%40ss%2Fword%3A1@db.local:5432/app");
        let parsed = url::Url::parse(&url).unwrap();
        assert_eq!(parsed.host_str(), Some("db.local"));
        assert_eq!(parsed.path(), "/app");
    }

    #[test]
    fn an_empty_password_leaves_out_the_colon() {
        assert_eq!(connection_url(&pg(), ""), "postgres://me@db.local:5432/app");
    }

    #[test]
    fn sqlite_absolute_and_relative_paths() {
        let mut c = SavedConnection {
            scheme: "sqlite".into(),
            path: "/tmp/notes.db".into(),
            ..SavedConnection::default()
        };
        assert_eq!(connection_url(&c, "ignored"), "sqlite:///tmp/notes.db");
        c.path = "  notes.db ".into();
        assert_eq!(connection_url(&c, ""), "sqlite:///notes.db");
        // Not percent-encoded: the driver opens whatever follows `://` as the file name.
        c.path = "/tmp/my notes.db".into();
        assert_eq!(connection_url(&c, ""), "sqlite:///tmp/my notes.db");
    }

    #[test]
    fn mysql_with_no_port_omits_it_and_ignores_sslmode() {
        let c = SavedConnection {
            scheme: "mysql".into(),
            host: " db.local ".into(),
            user: "root".into(),
            database: "shop".into(),
            ssl_mode: "verify-full".into(),
            ssl_root_cert: "/ca.pem".into(),
            ..SavedConnection::default()
        };
        assert_eq!(connection_url(&c, "pw"), "mysql://root:pw@db.local/shop");
    }

    #[test]
    fn redis_without_a_user_or_database() {
        let c = SavedConnection {
            scheme: "redis".into(),
            host: "127.0.0.1".into(),
            port: "6379".into(),
            ..SavedConnection::default()
        };
        assert_eq!(connection_url(&c, ""), "redis://127.0.0.1:6379/");
    }

    #[test]
    fn elasticsearch_password_without_a_user_is_an_api_key() {
        let mut c = SavedConnection {
            scheme: "elasticsearch".into(),
            host: "es.local".into(),
            port: "9200".into(),
            ..SavedConnection::default()
        };
        assert_eq!(
            connection_url(&c, "ab=="),
            "elasticsearch://es.local:9200/?api_key=ab%3D%3D"
        );
        c.user = "elastic".into();
        assert_eq!(
            connection_url(&c, "pw"),
            "elasticsearch://elastic:pw@es.local:9200/"
        );
    }

    // ---- ssh_fields ----

    #[test]
    fn no_ssh_host_means_no_tunnel() {
        let mut c = pg();
        c.ssh_host = "  ".into();
        assert!(ssh_fields(&c, "s", "/kh").is_none());
    }

    #[test]
    fn the_ssh_secret_is_a_password_or_a_passphrase_depending_on_the_key() {
        let mut c = pg();
        c.ssh_host = " bastion ".into();
        c.ssh_user = "me".into();
        let f = ssh_fields(&c, "hunter2", "/kh").unwrap();
        assert_eq!((f.host, f.port, f.user), (Some("bastion"), 22, Some("me")));
        assert_eq!(
            (f.password, f.key_path, f.passphrase),
            (Some("hunter2"), None, None)
        );

        c.ssh_port = "2222".into();
        c.ssh_key_path = "/k".into();
        let f = ssh_fields(&c, "phrase", "/kh").unwrap();
        assert_eq!(f.port, 2222);
        assert_eq!(
            (f.password, f.key_path, f.passphrase),
            (None, Some("/k"), Some("phrase"))
        );

        // No secret and no key: empty strings, which the core reads as "ask the agent".
        c.ssh_key_path.clear();
        let f = ssh_fields(&c, "", "/kh").unwrap();
        assert_eq!(f.password, Some(""));
        assert!(dbengine::ssh::bastion(&f).is_ok());
    }

    #[test]
    fn titles_fall_back_to_the_address() {
        let mut c = pg();
        assert_eq!(c.title(), "me@db.local/app");
        c.name = " Prod ".into();
        assert_eq!(c.title(), "Prod");
        assert_eq!(SavedConnection::draft().title(), "Untitled");
    }
}
