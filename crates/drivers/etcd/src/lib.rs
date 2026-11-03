//! etcd (v3.5 and later) through its JSON gRPC gateway, over `dbhttp`.
//!
//! Not through `etcd-client`: that crate's build script needs a system `protoc`, and this
//! workspace builds with nothing but a Rust toolchain. etcd serves the same API as JSON under
//! `/v3/*`, with keys and values in base64 and 64-bit numbers as strings.
//!
//! The model mirrors Redis's: one schema, `keys`; a relation is a **group of keys** (the first
//! path segment of each key, so `/registry/pods/x` is in `/registry/`), a row is a key, and the
//! columns are fixed — `key`, `value`, `version`, `create_revision`, `mod_revision`, `lease`.
//! A key with no `/` in it is in `(root)`. When the keyspace is too big to group (more than
//! 50,000 keys) the only relation is `(all)`, which is every key.
//!
//! # The statement grammar
//!
//! One command per line, blank lines skipped, arguments split on whitespace with `"…"` (and
//! `\n \t \r \\ \"` escapes inside) or `'…'` quoting. The result of the **last** line is shown;
//! earlier lines run for their effect (a `get` before the last line has none, and is checked
//! for syntax only).
//!
//! ```text
//! get <key> [--prefix] [--limit N] [--rev R] [--root]
//! put <key> <value> [--keep-lease]
//! del <key> [--prefix]
//! ```
//!
//! `--root` (only with `--prefix`) keeps just the keys that belong to no group — it is how the
//! `(root)` relation is read. `--keep-lease` leaves the key's lease alone (a plain `put` detaches
//! it, as `etcdctl put` does); the grid's updates use it. `del "" --prefix` is refused rather than deleting everything. `watch` is refused in a
//! statement: it is a stream, and the Content tab has a Watch button for it.
//!
//! # Paging
//!
//! A cursor reads `batch_rows` keys at a time, the next page starting at `last_key + "\0"`, and
//! pins the first page's revision for every later page. etcd's ranges are ordered and its
//! revisions are snapshots, so pages agree with each other whatever is written meanwhile.
//!
//! # Authentication
//!
//! `etcd://user:pass@host:2379` posts to `/v3/auth/authenticate` and sends the token as the bare
//! `Authorization` header value. A token the server later calls stale is replaced once, by logging
//! in again. `etcds://` is https.

mod driver;
mod edits;
mod grammar;
mod pager;
mod session;
mod shape;
mod watch;
mod wire;

pub use driver::{ALL, ROOT, key_prefix};
pub use session::EtcdSource;
pub use shape::BYTES_AS_HEX;
