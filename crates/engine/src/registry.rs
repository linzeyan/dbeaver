//! Which driver a connection string names.
//!
//! One rule: a connection string is `<scheme>://<rest>`, the scheme names the
//! driver, and what the rest means is that driver's business. There is no
//! fallback for a string without one — a guess about which database a bare
//! `host=… port=…` refers to would be right until the day somebody pastes a
//! MySQL string in the same shape.
//!
//! The registry is static. Every driver is known at compile time, which is what
//! lets this be a `match` rather than the plugin system, extension registry and
//! manifest parsing that upstream needs to discover its own drivers at startup.

use dbconn::{DbError, Driver};
use dbstream::Broker;
use dbtunnel::{Tunnel, TunnelConfig};
use driver_elasticsearch::ElasticSource;
use driver_etcd::EtcdSource;
use driver_kafka::KafkaBroker;
use driver_mongodb::MongoSource;
use driver_mqtt::MqttBroker;
use driver_mssql::MsSqlSource;
use driver_mysql::MySqlSource;
use driver_nats::NatsBroker;
use driver_postgres::PgSource;
use driver_redis::RedisSource;
use driver_sqlite::SqliteSource;
use serde::Serialize;
use std::sync::Arc;
use url::Url;

/// What a connection to this kind of database is made of.
///
/// The connection form asks for different things depending on the answer, and
/// this is how it knows without having a list of database names in it. A form
/// that hardcoded "sqlite means show a file picker" would offer a file picker
/// for a second file database the day one arrived, or not offer one, depending on whether
/// somebody remembered.
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Shape {
    /// Host, port, database, user, password.
    Server,
    /// A path, and nothing else. There is no server to authenticate to.
    File,
}

/// Whether a catalogued scheme opens a database (a [`Driver`]) or a message
/// broker (a [`Broker`]). Brokers have no finite result set, so they are not
/// drivers and the app gives them a pane of their own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Database,
    Broker,
}

/// The kind of thing `scheme` opens. A scheme this build does not know is a
/// `Database`, so that `connect` is the one to say there is no such driver.
pub fn kind_of(scheme: &str) -> Kind {
    match scheme {
        "mqtt" | "mqtts" | "kafka" | "nats" => Kind::Broker,
        _ => CATALOG
            .iter()
            .find(|d| d.scheme == scheme)
            .map_or(Kind::Database, |d| d.kind),
    }
}

/// One database this build can open.
#[derive(Debug, Clone, Serialize)]
pub struct Catalogued {
    /// The scheme a connection string starts with, and the identity the front
    /// end stores.
    pub scheme: &'static str,
    /// What to show in the picker. The database's own name, capitalised as its
    /// vendor capitalises it.
    pub label: &'static str,
    pub shape: Shape,
    /// The port to offer before the user has typed one, for a `Server`. `None`
    /// for a file.
    pub default_port: Option<u16>,
    /// Whether this driver reads libpq's `sslmode` and `sslrootcert` out of the
    /// connection string it is handed.
    ///
    /// Narrower than "speaks TLS", on purpose. Several drivers here negotiate
    /// TLS from spellings of their own; what this answers is only whether the
    /// two parameters the connection form knows how to write mean anything to
    /// them. A form that offered an SSL section over a driver that ignored it
    /// would be showing a control with no effect, and the effect it would appear
    /// to be claiming is whether anybody on the network can read the wire.
    pub honours_sslmode: bool,
    /// A database (opened by `connect`) or a broker (opened by `connect_broker`).
    pub kind: Kind,
}

/// Every database this build can open.
///
/// The one place the list lives. `connect` matches against it, the error for an
/// unknown scheme is built from it, and the front end reads it over the FFI
/// rather than keeping a second copy that drifts — which is the whole reason it
/// is a table and not just a `match`.
///
/// Alternate spellings of the same driver are deliberately absent. `postgresql`
/// and `mongodb+srv` are accepted by `connect` because they are what somebody
/// pastes; they are not offered in a picker, where two entries for one database
/// is a question the user cannot answer.
pub const CATALOG: &[Catalogued] = &[
    Catalogued {
        scheme: "postgres",
        label: "PostgreSQL",
        shape: Shape::Server,
        default_port: Some(5432),
        // The only one so far. The others are not refusals of TLS — most of them
        // negotiate it from their own URL spellings — but a `true` here is a
        // promise that these two parameter names reach that driver's client,
        // and that promise is made one driver at a time.
        honours_sslmode: true,
        kind: Kind::Database,
    },
    Catalogued {
        scheme: "mongodb",
        label: "MongoDB",
        shape: Shape::Server,
        default_port: Some(27017),
        honours_sslmode: false,
        kind: Kind::Database,
    },
    Catalogued {
        scheme: "sqlserver",
        label: "SQL Server",
        shape: Shape::Server,
        default_port: Some(1433),
        honours_sslmode: false,
        kind: Kind::Database,
    },
    Catalogued {
        scheme: "mysql",
        label: "MySQL",
        shape: Shape::Server,
        default_port: Some(3306),
        honours_sslmode: false,
        kind: Kind::Database,
    },
    Catalogued {
        scheme: "singlestore",
        label: "SingleStore",
        shape: Shape::Server,
        default_port: Some(3306),
        honours_sslmode: false,
        kind: Kind::Database,
    },
    Catalogued {
        scheme: "elasticsearch",
        label: "Elasticsearch",
        shape: Shape::Server,
        default_port: Some(9200),
        honours_sslmode: false,
        kind: Kind::Database,
    },
    Catalogued {
        scheme: "etcd",
        label: "etcd",
        shape: Shape::Server,
        default_port: Some(2379),
        honours_sslmode: false,
        kind: Kind::Database,
    },
    Catalogued {
        scheme: "sqlite",
        label: "SQLite",
        shape: Shape::File,
        default_port: None,
        honours_sslmode: false,
        kind: Kind::Database,
    },
    Catalogued {
        scheme: "redis",
        label: "Redis",
        shape: Shape::Server,
        default_port: Some(6379),
        honours_sslmode: false,
        kind: Kind::Database,
    },
    Catalogued {
        scheme: "mqtt",
        label: "MQTT",
        shape: Shape::Server,
        default_port: Some(1883),
        honours_sslmode: false,
        kind: Kind::Broker,
    },
    Catalogued {
        scheme: "kafka",
        label: "Kafka",
        shape: Shape::Server,
        default_port: Some(9092),
        honours_sslmode: false,
        kind: Kind::Broker,
    },
    Catalogued {
        scheme: "nats",
        label: "NATS",
        shape: Shape::Server,
        default_port: Some(4222),
        honours_sslmode: false,
        kind: Kind::Broker,
    },
];

/// The schemes this build answers to, for the message a wrong one gets.
fn known() -> String {
    CATALOG
        .iter()
        .map(|d| d.scheme)
        .collect::<Vec<_>>()
        .join(", ")
}

/// The driver `url` names, or `""` for a string that names none.
///
/// The scheme decides two things and this is where both of them read it: which
/// driver opens the connection, and which SQL the editor is written in. A second
/// copy of the rule elsewhere would be a place for a connection opened as one
/// database to be highlighted as another.
pub fn scheme_of(url: &str) -> &str {
    url.split_once("://").map_or("", |(scheme, _)| scheme)
}

/// Where a connection string points, for a tunnel to forward to.
///
/// The port is the one written down, or the driver's own default when none is —
/// read from the same table the connection form offers it from, so a string
/// that omits the port tunnels to the place it would otherwise have dialled.
///
/// A file is refused rather than quietly tunnelled to nothing. SQLite
/// opens a path on this machine; there is no host on the far side for a
/// forward to end at, and a tunnel that appeared to work would be one that
/// opened a different database than the one asked for.
fn target_of(url: &str) -> Result<(String, u16), DbError> {
    let scheme = scheme_of(url);
    // `mqtts` is an alternate spelling `connect_broker` accepts and the picker does not offer.
    let lookup = if scheme == "mqtts" { "mqtt" } else { scheme };
    let Some(entry) = CATALOG.iter().find(|d| d.scheme == lookup) else {
        return Err(DbError::new(format!(
            "no driver for {scheme}://. This build has: {}",
            known()
        )));
    };
    if matches!(entry.shape, Shape::File) {
        return Err(DbError::new(format!(
            "a tunnel forwards to a server, and {} opens a file on this machine",
            entry.label
        )));
    }
    // Deliberately without the string in any of these, as everywhere else in
    // this module: a connection string holds a password.
    let parsed = Url::parse(url)
        .map_err(|_| DbError::new("that connection string is not a URL a tunnel can read"))?;
    let host = parsed
        .host_str()
        .ok_or_else(|| DbError::new("that connection string names no host to forward to"))?;
    let port = parsed
        .port()
        .or(if scheme == "mqtts" {
            Some(8883)
        } else {
            entry.default_port
        })
        .ok_or_else(|| {
            DbError::new(format!(
                "{} has no default port, so one has to be written down",
                entry.label
            ))
        })?;
    Ok((host.to_owned(), port))
}

/// Opens whichever database `url` names, through `bastion` when there is one.
///
/// The tunnel comes back beside the driver rather than being kept inside it.
/// The forward is what the driver is talking through, so it has to outlive the
/// connection — and the only thing that knows when a connection is finished is
/// whatever is holding it.
pub async fn connect_through(
    url: &str,
    bastion: Option<TunnelConfig>,
) -> Result<(Box<dyn Driver>, Option<Tunnel>), DbError> {
    let Some(bastion) = bastion else {
        return Ok((connect(url).await?, None));
    };
    let (host, port) = target_of(url)?;
    let tunnel = Tunnel::open(bastion, &host, port)
        .await
        .map_err(|error| DbError::new(error.to_string()))?;

    // Rewritten rather than handed to the driver as an extra argument. Every
    // driver takes an address out of a string, and a tunnel every one of
    // them had to know about would be a tunnel in every driver — which is the
    // shape this whole item exists to avoid.
    let local = tunnel.local_addr();
    let mut dialled = Url::parse(url)
        .map_err(|_| DbError::new("that connection string is not a URL a tunnel can read"))?;
    // `_` rather than `()` in both: these two answer with different error types
    // — `set_host` reports a parse failure and `set_port` reports only that it
    // refused — and neither shape adds anything to a message that is already
    // about the string this could not rewrite.
    dialled
        .set_host(Some(&local.ip().to_string()))
        .map_err(|_| DbError::new("that connection string will not take a different host"))?;
    dialled
        .set_port(Some(local.port()))
        .map_err(|_| DbError::new("that connection string will not take a different port"))?;
    Ok((connect(dialled.as_str()).await?, Some(tunnel)))
}

/// Opens whichever broker `url` names, through `bastion` when there is one.
pub async fn connect_broker_through(
    url: &str,
    bastion: Option<TunnelConfig>,
) -> Result<(Arc<dyn Broker>, Option<Tunnel>), DbError> {
    let Some(bastion) = bastion else {
        return Ok((connect_broker(url).await?, None));
    };
    if scheme_of(url) == "kafka" {
        return Err(DbError::new(
            "Kafka cannot go through an SSH tunnel: brokers advertise their own addresses after the first contact, and a single forward cannot follow them",
        ));
    }
    let (host, port) = target_of(url)?;
    let tunnel = Tunnel::open(bastion, &host, port)
        .await
        .map_err(|error| DbError::new(error.to_string()))?;
    let local = tunnel.local_addr();
    let mut dialled = Url::parse(url)
        .map_err(|_| DbError::new("that connection string is not a URL a tunnel can read"))?;
    dialled
        .set_host(Some(&local.ip().to_string()))
        .map_err(|_| DbError::new("that connection string will not take a different host"))?;
    dialled
        .set_port(Some(local.port()))
        .map_err(|_| DbError::new("that connection string will not take a different port"))?;
    Ok((connect_broker(dialled.as_str()).await?, Some(tunnel)))
}

/// Opens whichever message broker `url` names.
pub async fn connect_broker(url: &str) -> Result<Arc<dyn Broker>, DbError> {
    match scheme_of(url) {
        "mqtt" | "mqtts" => Ok(Arc::new(MqttBroker::connect(url).await?)),
        "kafka" => Ok(Arc::new(KafkaBroker::connect(url).await?)),
        "nats" | "tls" => Ok(Arc::new(NatsBroker::connect(url).await?)),
        "" => Err(DbError::new(
            "a connection string starts with the broker it names, as in mqtt://host:1883",
        )),
        other => Err(DbError::new(format!(
            "no broker for {other}://. This build has: {}",
            CATALOG
                .iter()
                .filter(|d| d.kind == Kind::Broker)
                .map(|d| d.scheme)
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

/// Opens whichever database `url` names.
pub async fn connect(url: &str) -> Result<Box<dyn Driver>, DbError> {
    let Some((scheme, rest)) = url.split_once("://").filter(|(s, _)| !s.is_empty()) else {
        // Deliberately without the string that failed. A connection string holds
        // a password, and an error message is the one place it is certain to be
        // shown on screen and written to a log.
        return Err(DbError::new(
            "a connection string starts with the driver it names, \
             as in postgres://user@host/database or sqlite:///path/to/file.db",
        ));
    };

    match scheme {
        // Both spellings, because neither is ours to choose: a connection string
        // is pasted from whichever console handed it out, and cloud providers
        // print both. Refusing the vendor's own spelling is a defect dressed as
        // consistency.
        //
        // Passed on whole, scheme included, since libpq's URL form is what
        // tokio-postgres parses.
        "postgres" | "postgresql" => Ok(Box::new(PgSource::connect(url).await?)),
        // Everything after the scheme is the path, so three slashes give an
        // absolute one and two give a path relative to where the client was
        // started. That is the convention every other tool in this space uses,
        // and inventing a different one would only be a thing to look up.
        // Passed on whole for the same reason PostgreSQL is: the scheme is part
        // of what the MongoDB URI parser reads, and `mongodb+srv` in particular
        // means "look the hosts up in DNS" rather than naming one.
        "mongodb" | "mongodb+srv" => Ok(Box::new(MongoSource::connect(url).await?)),
        // The one scheme whose rest is rewritten into a different grammar
        // rather than a different scheme: SQL Server's own connection string is
        // ADO's `Server=tcp:host,port;…`, and the driver reads both because
        // both are what somebody arrives with.
        "sqlserver" => Ok(Box::new(MsSqlSource::connect(url).await?)),
        // Passed on whole for the third time, and for the third distinct
        // reason: `mysql://` is the URL form `mysql_async` reads, so the scheme
        // is part of what it parses rather than a prefix to strip off.
        "mysql" => Ok(Box::new(MySqlSource::connect(url).await?)),
        // Passed on whole: the scheme says whether it is http or https, and an `api_key`
        // parameter in the query is read by the driver.
        "elasticsearch" | "elasticsearchs" => Ok(Box::new(ElasticSource::connect(url).await?)),
        // Passed on whole: `etcds` is https, and the user and password in it are the login.
        "etcd" | "etcds" => Ok(Box::new(EtcdSource::connect(url).await?)),
        // SingleStore speaks MySQL's wire protocol, so the same client opens it
        // on the same URL with the scheme `mysql_async` knows.
        "singlestore" => Ok(Box::new(
            MySqlSource::connect(&format!("mysql://{rest}")).await?,
        )),
        // Three slashes give an absolute path, two give one relative to where
        // the client was started.
        "sqlite" => Ok(Box::new(SqliteSource::connect(rest).await?)),
        // Passed on whole, because the scheme is part of what redis-rs's URL
        // parser reads — and because the path after the host is the database
        // number rather than a name, so `redis://host:6379/3` opens on db3.
        "redis" => Ok(Box::new(RedisSource::connect(url).await?)),
        "mqtt" | "mqtts" | "kafka" | "nats" => Err(DbError::new(
            "that is a message broker, not a database: open it with connect_broker",
        )),
        other => Err(DbError::new(format!(
            "no driver for {other}://. This build has: {}",
            known()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    // Here rather than beside the other `dbtunnel` imports at the top: only the
    // fixture below names a credential, so at module scope it is an import the
    // non-test build has no use for — and `-D warnings` is right to say so.
    use dbtunnel::Credential;

    /// Where `make db-up-ssh` wrote the fixture's host keys.
    ///
    /// Read from the environment first, with a compile-time fallback, for the
    /// same reason `PGTLS_CA` is: `CARGO_MANIFEST_DIR` is baked into the test
    /// binary when it is built, so a workspace sharing one `target/` between
    /// git worktrees hands back a cached binary naming the worktree it was
    /// compiled in — which may since have been removed.
    fn known_hosts() -> PathBuf {
        std::env::var("SSH_KNOWN_HOSTS")
            .map(PathBuf::from)
            .unwrap_or_else(|_| {
                PathBuf::from(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../../target/ssh/known_hosts"
                ))
            })
    }

    fn bastion() -> TunnelConfig {
        TunnelConfig {
            host: "127.0.0.1".into(),
            port: 52222,
            user: "bench".into(),
            credential: Credential::Password("bench".into()),
            known_hosts: known_hosts(),
        }
    }

    /// A real driver opening a real database through the bastion.
    ///
    /// `crates/tunnel`'s own tests prove bytes cross the forward. This proves
    /// the thing above it: that the local end of that forward reaches the
    /// connection string, and that PostgreSQL's driver then opens on it without
    /// being told any of this happened. `pg` is the compose service name, which
    /// resolves inside the compose network and nowhere else — so a connection
    /// that succeeds here cannot have gone any other way.
    #[tokio::test]
    #[ignore = "requires the SSH server and the benchmark database (make db-up-ssh db-up)"]
    async fn a_driver_opens_on_a_host_only_the_bastion_can_reach() {
        // No port written down, on purpose. It is the shape somebody actually
        // types, and it is the only way `target_of`'s fallback to the driver's
        // own default port is ever reached: spelled `pg:5432`, this test would
        // pass against a tunnel that forwarded to the wrong port for every
        // string that omits one.
        let opened = connect_through("postgres://bench:bench@pg/bench", Some(bastion())).await;
        let Ok((driver, tunnel)) = opened else {
            panic!("the connection did not open through the tunnel");
        };

        // Held for the length of the test on purpose: dropping it closes the
        // forward, and a driver still talking through a closed forward is the
        // failure the return type exists to make hard to write.
        let tunnel = tunnel.expect("a tunnel was asked for, so one comes back");
        assert_eq!(tunnel.local_addr().ip().to_string(), "127.0.0.1");

        let schemas = driver.schemas().await.expect("the connection answers");
        assert!(
            schemas.iter().any(|s| s.name == "public"),
            "expected the benchmark database's schemas, got {schemas:?}"
        );
    }

    /// The other half of the contract: without a bastion nothing changes, and
    /// every connection this application makes goes through here now.
    #[tokio::test]
    #[ignore = "requires the benchmark database (make db-up)"]
    async fn without_a_bastion_the_string_is_dialled_as_written() {
        let opened = connect_through("postgres://bench:bench@127.0.0.1:55432/bench", None).await;
        let Ok((driver, tunnel)) = opened else {
            panic!("the connection did not open directly");
        };
        assert!(tunnel.is_none(), "nothing was asked to be tunnelled");
        driver.schemas().await.expect("the connection answers");
    }

    /// Needs no server: the refusal happens before anything is dialled.
    ///
    /// A file has no far side for a forward to end at, so a tunnel that
    /// appeared to work here would have opened a different database than the
    /// one asked for — on this machine rather than the other one.
    #[tokio::test]
    async fn a_file_database_cannot_be_tunnelled_to() {
        let error = connect_through("sqlite:///tmp/nowhere.db", Some(bastion()))
            .await
            .err()
            .expect("a file is refused");
        assert!(
            error.to_string().contains("opens a file"),
            "expected the refusal to say why, got {error}"
        );
    }

    /// The failure `url` produces, insisting there is one.
    ///
    /// A helper because `Box<dyn Driver>` is not `Debug` — the trait describes
    /// live connections, and a blanket `Debug` on one would be an invitation to
    /// print a struct holding a password.
    async fn refusal(url: &str) -> String {
        match connect(url).await {
            Err(e) => e.to_string(),
            Ok(_) => panic!("expected this to name no driver: {url}"),
        }
    }

    #[tokio::test]
    async fn a_string_that_names_no_driver_says_what_one_looks_like() {
        // The shape libpq accepts and this does not. Guessing PostgreSQL from it
        // would work until somebody pastes a MySQL string in the same shape.
        let message = refusal("host=127.0.0.1 port=5432 dbname=bench").await;
        assert!(message.contains("postgres://"), "got: {message}");
    }

    #[tokio::test]
    async fn a_driver_this_build_does_not_have_says_which_it_does() {
        let message = refusal("oracle://scott@localhost/orcl").await;
        assert!(message.contains("oracle"), "got: {message}");
        assert!(message.contains("sqlite"), "got: {message}");
    }

    /// Every database offered in the picker can actually be opened.
    ///
    /// The failure this guards against is quiet and embarrassing: a scheme added
    /// to `CATALOG` but not to the `match` shows up in the form, and choosing it
    /// reports "no driver for oracle://" — from the same build that just offered
    /// it. Connecting is expected to fail here, since none of these point at a
    /// server; what must not happen is failing for that reason.
    #[tokio::test]
    async fn every_database_the_picker_offers_can_be_asked_for() {
        for entry in CATALOG {
            let url = match entry.shape {
                Shape::Server => format!("{}://127.0.0.1:1/none", entry.scheme),
                Shape::File => format!("{}:///nonexistent/none.db", entry.scheme),
            };
            let message = match entry.kind {
                Kind::Database => refusal(&url).await,
                Kind::Broker => match connect_broker(&url).await {
                    Err(e) => e.to_string(),
                    Ok(_) => panic!("nothing listens on port 1"),
                },
            };
            assert!(
                !message.contains("no driver for"),
                "{} is in the catalog but not in connect(): {message}",
                entry.scheme
            );
        }
    }

    #[test]
    fn kind_of_separates_brokers_from_databases() {
        assert_eq!(kind_of("mqtt"), Kind::Broker);
        assert_eq!(kind_of("mqtts"), Kind::Broker);
        assert_eq!(kind_of("kafka"), Kind::Broker);
        assert_eq!(kind_of("nats"), Kind::Broker);
        for scheme in [
            "postgres",
            "mysql",
            "sqlite",
            "redis",
            "elasticsearch",
            "etcd",
            "oracle",
            "",
        ] {
            assert_eq!(kind_of(scheme), Kind::Database, "{scheme}");
        }
        for entry in CATALOG {
            assert_eq!(kind_of(entry.scheme), entry.kind);
        }
    }

    #[tokio::test]
    async fn a_failure_never_repeats_the_string_it_was_given() {
        // Whatever else an error says, it must not put the password back on
        // screen — an error message is the one place it is certain to be shown
        // and logged.
        // A SQLite path is deliberately not covered: it is not a secret, and
        // naming the file that is not there is the whole value of that message.
        for url in [
            "host=127.0.0.1 password=hunter2",
            "oracle://scott:hunter2@localhost/orcl",
        ] {
            let message = refusal(url).await;
            assert!(
                !message.contains("hunter2"),
                "the string leaked into: {message}"
            );
        }
    }
}
