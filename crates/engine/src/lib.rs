//! What a connection is, independent of any front end.
//!
//! The driver a connection string names, the dialect and completion names that go
//! with it, the transaction state a client has to remember, and the SSH forward it
//! may be reached through. Both the C ABI (`dbffi`) and any Rust front end build on
//! this, so that the knowledge of "what a connection is" lives in one place.

mod connection;
pub mod ops;
pub mod registry;
pub mod session;
pub mod ssh;

pub use connection::{BrokerConnection, ConnectRequest, Connection, Surface};
pub use registry::{Kind, kind_of};

/// The one runtime every blocking caller drives the core on.
pub fn runtime() -> &'static tokio::runtime::Runtime {
    static RT: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
    RT.get_or_init(|| tokio::runtime::Runtime::new().expect("failed to start tokio runtime"))
}
