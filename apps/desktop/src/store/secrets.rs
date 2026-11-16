//! Passwords, in the platform credential store under the names the Swift app uses
//! (`ConnectionKeychain` in `Connection.swift`): service `dev.dbclient.connection`,
//! account = the connection's UUID string, and `<uuid>/ssh` for the bastion's secret.
//!
//! The UUID is spelled the way Swift's `UUID.uuidString` spells it — upper case — because
//! a Keychain account is compared as text: a lower-case account would be a second item
//! the Swift app never finds.
//!
//! `keyring` 4 with its `v1` feature: `keyring::v1::Entry::new(service, account)`,
//! `get_password`, `set_password`, `delete_credential` (read from docs.rs/keyring/4.2.0/keyring/v1).
//! No secret is ever logged or put in an error.

use keyring::v1::{Entry, Error};
use uuid::Uuid;

const SERVICE: &str = "dev.dbclient.connection";

/// The account for one of a connection's two secrets. `suffix` is `""` or `"/ssh"`.
pub fn account(id: &Uuid, suffix: &str) -> String {
    format!(
        "{}{suffix}",
        id.hyphenated().encode_upper(&mut Uuid::encode_buffer())
    )
}

fn entry(id: &Uuid, suffix: &str) -> Result<Entry, Error> {
    Entry::new(SERVICE, &account(id, suffix))
}

/// A failed read is "nothing saved", as in the Swift app: a build whose code signature
/// changed since the item was written cannot read it without a prompt, and the right
/// answer then is to ask for the password again.
fn get(id: &Uuid, suffix: &str) -> Option<String> {
    entry(id, suffix).ok()?.get_password().ok()
}

/// Deletes and adds rather than updating in place, as `ConnectionKeychain.save` does: an
/// update finds the item by reading its secret, and an item written by another build — the
/// Swift app, or this one before a rebuild changed its signature — cannot be read without
/// the Keychain asking. A delete asks nothing, and the add leaves the item readable by the
/// build that wrote it. Empty stops after the delete: nothing to remember.
fn set(id: &Uuid, suffix: &str, secret: &str) -> Result<(), String> {
    let entry = entry(id, suffix).map_err(|e| e.to_string())?;
    match entry.delete_credential() {
        Ok(()) | Err(Error::NoEntry) => {}
        Err(e) => return Err(e.to_string()),
    }
    if secret.is_empty() {
        return Ok(());
    }
    entry.set_password(secret).map_err(|e| e.to_string())
}

pub fn password(id: &Uuid) -> Option<String> {
    get(id, "")
}

/// Empty `secret` deletes the stored password.
pub fn set_password(id: &Uuid, secret: &str) -> Result<(), String> {
    set(id, "", secret)
}

pub fn ssh_secret(id: &Uuid) -> Option<String> {
    get(id, "/ssh")
}

pub fn set_ssh_secret(id: &Uuid, secret: &str) -> Result<(), String> {
    set(id, "/ssh", secret)
}

/// Forgets both secrets, for a connection that has been deleted: a secret keyed by an id
/// nothing will ever show again is one nobody can remove.
pub fn forget(id: &Uuid) {
    let _ = set(id, "", "");
    let _ = set(id, "/ssh", "");
}

/// The credential store as the page uses it, so tests can swap in a map instead of
/// touching the real Keychain.
pub trait Vault {
    fn password(&self, id: &Uuid) -> Option<String>;
    fn set_password(&self, id: &Uuid, secret: &str) -> Result<(), String>;
    fn ssh_secret(&self, id: &Uuid) -> Option<String>;
    fn set_ssh_secret(&self, id: &Uuid, secret: &str) -> Result<(), String>;
    fn forget(&self, id: &Uuid);
}

/// The platform credential store, through the free functions above.
pub struct Keyring;

impl Vault for Keyring {
    fn password(&self, id: &Uuid) -> Option<String> {
        password(id)
    }
    fn set_password(&self, id: &Uuid, secret: &str) -> Result<(), String> {
        set_password(id, secret)
    }
    fn ssh_secret(&self, id: &Uuid) -> Option<String> {
        ssh_secret(id)
    }
    fn set_ssh_secret(&self, id: &Uuid, secret: &str) -> Result<(), String> {
        set_ssh_secret(id, secret)
    }
    fn forget(&self, id: &Uuid) {
        forget(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accounts_are_spelled_like_swifts_uuid_string() {
        let id = Uuid::parse_str("2e7c4b1a-9f3d-4c88-b0a1-7e5d6c3f2a10").unwrap();
        assert_eq!(account(&id, ""), "2E7C4B1A-9F3D-4C88-B0A1-7E5D6C3F2A10");
        assert_eq!(
            account(&id, "/ssh"),
            "2E7C4B1A-9F3D-4C88-B0A1-7E5D6C3F2A10/ssh"
        );
    }
}
