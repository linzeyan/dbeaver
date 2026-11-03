//! `dbcheck` as the Makefile runs it: a process that answers with an exit code.
//!
//! Having an integration test that names the binary is also what makes
//! `cargo test --workspace` build it and leave it in `target/debug/`, which is
//! where CI copies it from. A package with only unit tests does not get its
//! binaries built.

use std::process::Command;

fn dbcheck() -> Command {
    Command::new(env!("CARGO_BIN_EXE_dbcheck"))
}

#[test]
fn a_database_that_is_not_there_fails_with_a_message_and_exit_1() {
    let out = dbcheck()
        .args(["sqlite:///nonexistent/x.db", "1"])
        .output()
        .expect("dbcheck should run");
    assert_eq!(out.status.code(), Some(1));
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(said.contains("dbcheck: could not connect:"), "{said}");
    assert!(said.contains("still failing after 1s"), "{said}");
}

#[test]
fn no_arguments_is_a_usage_error_with_exit_2() {
    let out = dbcheck().output().expect("dbcheck should run");
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("usage: dbcheck"));
}
