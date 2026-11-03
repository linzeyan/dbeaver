//! One open connection, whichever database is behind it.
//!
//! The driver is chosen by the scheme of the connection string and never
//! mentioned again: everything built on this is written against the trait, so
//! adding a database adds an arm to `registry` and nothing here.

use crate::{registry, session::Session};
use dbcatalog::Names;
use dbconn::{DbError, Driver};
use dbsql::Dialect;
use dbtunnel::{Tunnel, TunnelConfig};
use std::sync::Arc;
use std::time::Duration;

/// What it takes to open a connection.
pub struct ConnectRequest {
    /// The connection string. Never logged and never put in an error: it holds a
    /// password.
    pub url: String,
    /// A bastion to reach the database through, or `None` to dial it directly.
    pub bastion: Option<TunnelConfig>,
    /// Bounds the whole attempt, not the TCP connection inside it. `None` waits as
    /// long as it takes.
    pub timeout: Option<Duration>,
}

/// One open session.
///
/// The names live here because this is the only thing whose lifetime they match.
/// They are what a connection was told when it asked, so they are wrong for a
/// different connection and gone when this one closes.
pub struct Connection {
    driver: Arc<dyn Driver>,
    names: Names,
    session: Session,
    /// The dialect this connection is actually in, where this build knows it.
    ///
    /// `Names` carries the editor's answer, which guesses PostgreSQL for a
    /// database it does not know — a wrong guess there costs colour. This is the
    /// answer for everything that generates SQL rather than painting it, where a
    /// wrong guess costs a statement.
    dialect: Option<&'static Dialect>,
    scheme: String,
    lane: tokio::sync::Mutex<()>,
    /// The forward this connection was opened through, or `None` when dialled
    /// directly.
    ///
    /// Never read, and here for its `Drop`: closing the forward is what the
    /// tunnel's lifetime means. The socket the driver already dialled goes on
    /// working — what closes is the forward — so it is the *next* connection that
    /// cannot be made, as a refusal from 127.0.0.1 that explains nothing.
    _tunnel: Option<Tunnel>,
}

impl Connection {
    /// Opens the database `request.url` names.
    pub async fn open(request: ConnectRequest) -> Result<Connection, DbError> {
        let ConnectRequest {
            url,
            bastion,
            timeout,
        } = request;
        // The one door every connection goes through, with a bastion or without
        // one. A second entry point for the tunnelled case would be a path
        // exercised only by the connections somebody remembered to send through it.
        let attempt = registry::connect_through(&url, bastion);
        let opened = match timeout {
            None => attempt.await,
            Some(limit) => match tokio::time::timeout(limit, attempt).await {
                Ok(outcome) => outcome,
                // Deliberately without the connection string: it holds a password,
                // and this message is certain to be shown on screen. What is worth
                // saying is that the limit was reached rather than that the
                // database refused, because those send somebody to different
                // places to look.
                Err(_) => {
                    return Err(DbError::new(format!(
                        "the database did not answer within {}s",
                        limit.as_secs()
                    )));
                }
            },
        };
        let (driver, tunnel) = opened?;
        let driver: Arc<dyn Driver> = Arc::from(driver);
        let scheme = registry::scheme_of(&url);
        let names = Names::new(driver.clone(), dbsql::for_scheme(scheme));
        Ok(Connection {
            driver,
            names,
            session: Session::new(),
            dialect: dbsql::of_scheme(scheme),
            scheme: scheme.to_owned(),
            lane: tokio::sync::Mutex::new(()),
            _tunnel: tunnel,
        })
    }

    pub fn driver(&self) -> &Arc<dyn Driver> {
        &self.driver
    }

    /// The etcd driver behind this connection, for `watch`; `None` for every other kind.
    pub fn etcd(&self) -> Option<driver_etcd::EtcdSource> {
        self.driver
            .as_any()?
            .downcast_ref::<driver_etcd::EtcdSource>()
            .cloned()
    }

    pub fn names(&self) -> &Names {
        &self.names
    }

    pub fn session(&self) -> &Session {
        &self.session
    }

    pub fn dialect(&self) -> Option<&'static Dialect> {
        self.dialect
    }

    pub fn scheme(&self) -> &str {
        &self.scheme
    }

    /// Serialises use of the driver's session: one statement at a time per
    /// connection. Cancellation (`driver().cancel()`, `CursorCancel`) must not take
    /// the lane — it exists to interrupt whoever is holding it.
    pub async fn lane(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.lane.lock().await
    }

    /// The lane if nobody holds it, else `None` at once: for a caller that would rather skip
    /// than queue behind a running statement (the health ping: a busy connection is alive).
    pub fn try_lane(&self) -> Option<tokio::sync::MutexGuard<'_, ()>> {
        self.lane.try_lock().ok()
    }

    /// What this connection can do. No I/O: everything in it was settled when the
    /// connection opened.
    pub fn surface(&self) -> Surface {
        let dialect = self.dialect;
        let capabilities = self.driver.capabilities();
        Surface {
            driver: capabilities,
            writes_statements: dialect.is_some(),
            edits_rows: dialect.is_some() || capabilities.writes_rows,
            changes_relations: dialect.is_some_and(dbddl::changes_relations),
            changes_columns: dialect.is_some_and(dbddl::changes_columns),
            alters_columns: dialect.is_some_and(dbddl::alters_columns),
            changes_indexes: dialect.is_some_and(dbddl::changes_indexes),
            index_methods: dialect.map_or(&[], dbddl::index_methods),
            changes_constraints: dialect.is_some_and(dbddl::changes_constraints),
            changes_databases: dialect.is_some_and(dbddl::changes_databases),
        }
    }
}

/// What `db_capabilities_json` answers with: the driver's capabilities, and the
/// one fact about a connection that belongs to this build rather than to it.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Surface {
    #[serde(flatten)]
    pub driver: dbconn::Capabilities,

    /// Whether this build can *write* statements for this database, as opposed
    /// to running the ones somebody typed.
    ///
    /// Four calls here need a dialect and refuse without one — `db_ddl_text`,
    /// `db_edit_sql_json`, `db_filter_clause`, `db_filter_columns_json` — and
    /// they are the four that compose SQL rather than carry it. False does not
    /// mean the connection is read-only or half-working: Redis runs every
    /// command typed into a Query pane, and MongoDB runs its own statements.
    /// What is missing is a grammar to build a statement *in*, so a grid's Set
    /// button has nothing to send and says so after being pressed.
    ///
    /// Not a `Driver::capabilities` field, and this is the reason: no driver can
    /// answer it. It is a fact about which dialects `dbsql` carries, resolved
    /// once at connect and kept on the handle, and a driver asked to report it
    /// would be reading a table on the other side of the crate graph and
    /// guessing whether it still says the same thing.
    pub writes_statements: bool,

    /// Whether `db_edit_sql_json` writes anything for this database.
    ///
    /// Wider than `writes_statements` and the reason that one is no longer the
    /// grid's question: an edit needs a grammar to say "set this field of that
    /// row", and a dialect is one way to have one but not the only way. MongoDB
    /// says it in a command document and Redis in a command, and both are
    /// written by the driver — see `Capabilities::writes_rows`, which is the
    /// half of this that no dialect table can answer.
    ///
    /// Still narrower than "this connection can be written to". A filter clause
    /// and a `SELECT` need SQL and nothing else, which is what
    /// `writes_statements` stays the answer for.
    pub edits_rows: bool,

    /// Whether `db_table_change_sql` writes anything at all for this database.
    ///
    /// Narrower than `writes_statements` and not implied by it: every dialect
    /// this build carries can have a `SELECT` composed for it, and only three of
    /// the four have had a drop, a truncate and a rename written. A navigator
    /// keyed on the wider flag would put three items on the menu of a table
    /// whose database has none written, and each would refuse whichever is clicked.
    ///
    /// Here rather than in `Capabilities` for the same reason `writes_statements`
    /// is: it is a fact about what `dbddl` has been taught, and no driver can
    /// read it. Whether a *particular* relation takes a *particular* change is a
    /// different question — a view has no rows of its own to truncate — and that
    /// one is answered by `db_table_change_sql` in place of the statement, so
    /// the reason is read where the statement would have been shown.
    pub changes_relations: bool,

    /// Whether `db_column_change_sql` writes anything at all for this database.
    ///
    /// Its own flag rather than a second reading of `changes_relations`, though
    /// the two answer alike today. They are not one question, and upstream is
    /// where that shows: DBeaver writes SQLite's `DROP TABLE` and refuses its
    /// column drop outright, recreating the whole table instead. A build reading
    /// one flag for both would be asserting something its own specification
    /// does not.
    ///
    /// Whether a *particular* relation takes a *particular* change is the
    /// narrower question — no server alters a view's columns, those being its
    /// query's — and `db_column_change_sql` answers that in place of the
    /// statement.
    pub changes_columns: bool,

    /// Whether `db_column_change_sql` writes an `alter` for this database.
    ///
    /// Narrower than `changes_columns` and deliberately separate from it: adding,
    /// dropping and renaming change which columns a table has, while this changes
    /// what one of them is, and SQLite's `ALTER TABLE` does the first three and
    /// none of the fourth. The Edit Column item is drawn from this one.
    pub alters_columns: bool,

    /// Whether `db_index_change_sql` writes either statement for this database.
    ///
    /// Its own flag again, and for the reason each of the others is: an index is
    /// a different object from the table it is on, and a server this build can
    /// drop a table on is not one it can necessarily index.
    pub changes_indexes: bool,

    /// The access methods offered for an index here, in the order a picker
    /// should show them, and empty where the front end should draw no picker.
    ///
    /// A list rather than a flag because the answer is neither yes nor no. Empty
    /// means "take the server's default", which is not the same as the server
    /// having one method: MySQL takes `USING HASH` and InnoDB ignores it, so it
    /// is left out rather than offered and quietly discarded.
    pub index_methods: &'static [&'static str],

    /// Whether `db_constraint_change_sql` writes either statement for this
    /// database.
    ///
    /// Its own flag again, and SQLite is what stops it being a second reading of
    /// `changes_indexes`: it makes and drops an index, and its `ALTER TABLE`
    /// cannot write two of the three constraints. A front end reading one flag
    /// for both would put an Add Foreign Key on a SQLite table that refuses
    /// every time it is clicked.
    ///
    /// One flag for all three sorts, which is why SQLite answers false rather
    /// than half-true: the library this build links does take a check
    /// constraint, and a section drawn from a capability that is right about one
    /// item in three is a section that lies about the other two.
    pub changes_constraints: bool,

    /// Whether `db_database_change_sql` writes anything at all for this
    /// database.
    ///
    /// Not implied by `changes_relations` and deliberately not folded into it.
    /// SQLite is the case: it drops and renames a table, and a database there is
    /// a file rather than something a statement makes. One flag for both would
    /// have to be wrong about one of them.
    pub changes_databases: bool,
}

/// One open message broker. The sibling of [`Connection`]: no names, no session
/// and no lane, because a broker has no statements to serialise.
pub struct BrokerConnection {
    broker: Arc<dyn dbstream::Broker>,
    scheme: String,
    /// Held for its `Drop`, as in [`Connection`].
    _tunnel: Option<Tunnel>,
}

impl BrokerConnection {
    /// Opens the broker `request.url` names.
    pub async fn open(request: ConnectRequest) -> Result<BrokerConnection, DbError> {
        let ConnectRequest {
            url,
            bastion,
            timeout,
        } = request;
        let attempt = registry::connect_broker_through(&url, bastion);
        let opened = match timeout {
            None => attempt.await,
            Some(limit) => match tokio::time::timeout(limit, attempt).await {
                Ok(outcome) => outcome,
                Err(_) => {
                    return Err(DbError::new(format!(
                        "the broker did not answer within {}s",
                        limit.as_secs()
                    )));
                }
            },
        };
        let (broker, tunnel) = opened?;
        Ok(BrokerConnection {
            broker,
            scheme: registry::scheme_of(&url).to_owned(),
            _tunnel: tunnel,
        })
    }

    pub fn broker(&self) -> &Arc<dyn dbstream::Broker> {
        &self.broker
    }

    pub fn scheme(&self) -> &str {
        &self.scheme
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_sqlite_file_opens_and_reports_its_surface() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let path = dir.path().join("x.db");
        // The SQLite driver opens a file that exists and does not create one.
        std::fs::File::create(&path).expect("an empty file");
        let conn = Connection::open(ConnectRequest {
            url: format!("sqlite://{}", path.display()),
            bastion: None,
            timeout: None,
        })
        .await
        .unwrap_or_else(|e| panic!("sqlite should open: {e}"));
        assert_eq!(conn.scheme(), "sqlite");
        assert!(conn.surface().writes_statements);
        // The lane is free until somebody holds it.
        let held = conn.lane().await;
        assert!(conn.lane.try_lock().is_err(), "the lane serialises use");
        assert!(
            conn.try_lane().is_none(),
            "try_lane does not wait for a held lane"
        );
        drop(held);
        assert!(conn.try_lane().is_some(), "and takes a free one");
    }

    #[tokio::test]
    async fn a_timeout_names_the_limit_and_not_the_string() {
        // 10.255.255.1 is not routable from anywhere this runs, so the attempt
        // is expected to hang until the limit rather than be refused.
        let Err(error) = Connection::open(ConnectRequest {
            url: "postgres://u:hunter2@10.255.255.1:5432/x".to_owned(),
            bastion: None,
            timeout: Some(Duration::from_secs(1)),
        })
        .await
        else {
            panic!("an unroutable address should not open");
        };
        let said = error.to_string();
        assert!(said.contains("1s"), "{said}");
        assert!(!said.contains("hunter2"), "{said}");
    }
}
