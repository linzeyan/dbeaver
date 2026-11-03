//! Operations a front end performs on a [`crate::Connection`], moved out of the C ABI's
//! function bodies so that the C ABI and the Rust front ends call the same code.

pub mod browse;
pub mod complete;
pub mod ddl;
pub mod diff;
pub mod edit;
pub mod query;
pub mod structure;
pub mod transfer;
