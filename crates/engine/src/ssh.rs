//! Checking an SSH bastion's settings before anything is dialled.
//!
//! Every failure here is a form filled in wrong rather than a server that said
//! no, and each gets its own sentence. The alternative — quietly dialling the
//! database directly when the bastion is half-configured — is the failure worth
//! spending the words on: it succeeds on the one network where the database was
//! reachable anyway and fails everywhere else, which is the hardest kind of fault
//! to be told about.

use dbtunnel::{Credential, TunnelConfig};
use std::path::PathBuf;

/// A bastion as a front end collects it, before it is checked.
///
/// Empty strings count as absent. A form hands over the empty string for a field
/// nobody typed in, and a bastion configured with an empty user is not a
/// different thing from one configured with no user at all.
#[derive(Debug, Clone, Copy)]
pub struct SshFields<'a> {
    pub host: Option<&'a str>,
    pub port: u16,
    pub user: Option<&'a str>,
    pub password: Option<&'a str>,
    pub key_path: Option<&'a str>,
    pub passphrase: Option<&'a str>,
    pub known_hosts: Option<&'a str>,
}

/// The empty string is "not filled in".
fn present(field: Option<&str>) -> Option<&str> {
    field.filter(|s| !s.is_empty())
}

/// Turns the fields into what the tunnel takes, or says what is missing.
pub fn bastion(fields: &SshFields<'_>) -> Result<TunnelConfig, String> {
    let host = present(fields.host).ok_or("an SSH bastion needs a host to reach")?;
    let user = present(fields.user).ok_or("an SSH bastion needs a user to log in as")?;
    let known_hosts = present(fields.known_hosts)
        .ok_or("an SSH bastion needs a known_hosts file to check its identity against")?;
    if fields.port == 0 {
        return Err("an SSH bastion needs a port".into());
    }
    let credential = match (present(fields.password), present(fields.key_path)) {
        (Some(password), None) => Credential::Password(password.to_owned()),
        (None, Some(path)) => Credential::Key {
            path: PathBuf::from(path),
            passphrase: present(fields.passphrase).map(str::to_owned),
        },
        (Some(_), Some(_)) => {
            return Err("an SSH bastion takes a password or a key file, not both".into());
        }
        // Neither is the agent, and not an error. It is the only remaining
        // meaning: a password of "" is not a password anybody sets, and the
        // front end sends both fields empty when they were left empty — so the
        // alternative was refusing the one arrangement that needs no secret
        // typed in at all, which is the arrangement most people behind a bastion
        // already have.
        //
        // `None` for the socket, so `$SSH_AUTH_SOCK` decides. Which agent is a
        // question the session this process was started in has already answered,
        // and a path in the connection form would be one more thing to keep in
        // step with it.
        (None, None) => Credential::Agent { socket: None },
    };
    Ok(TunnelConfig {
        host: host.to_owned(),
        port: fields.port,
        user: user.to_owned(),
        credential,
        known_hosts: PathBuf::from(known_hosts),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn good() -> SshFields<'static> {
        SshFields {
            host: Some("bastion.example"),
            port: 22,
            user: Some("me"),
            password: None,
            key_path: None,
            passphrase: None,
            known_hosts: Some("/home/me/.ssh/known_hosts"),
        }
    }

    fn refusal(fields: SshFields<'_>) -> String {
        // `TunnelConfig` is deliberately not `Debug` (it holds secrets), so no
        // `expect_err`.
        match bastion(&fields) {
            Ok(_) => panic!("should have been refused"),
            Err(said) => said,
        }
    }

    #[test]
    fn no_host_is_refused() {
        let said = refusal(SshFields {
            host: None,
            ..good()
        });
        assert_eq!(said, "an SSH bastion needs a host to reach");
        // An empty string is the same as nothing.
        let said = refusal(SshFields {
            host: Some(""),
            ..good()
        });
        assert_eq!(said, "an SSH bastion needs a host to reach");
    }

    #[test]
    fn no_user_is_refused() {
        let said = refusal(SshFields {
            user: None,
            ..good()
        });
        assert_eq!(said, "an SSH bastion needs a user to log in as");
    }

    #[test]
    fn no_known_hosts_is_refused() {
        let said = refusal(SshFields {
            known_hosts: None,
            ..good()
        });
        assert_eq!(
            said,
            "an SSH bastion needs a known_hosts file to check its identity against"
        );
    }

    #[test]
    fn port_zero_is_refused() {
        let said = refusal(SshFields { port: 0, ..good() });
        assert_eq!(said, "an SSH bastion needs a port");
    }

    #[test]
    fn a_password_and_a_key_together_are_refused() {
        let said = refusal(SshFields {
            password: Some("p"),
            key_path: Some("/k"),
            ..good()
        });
        assert_eq!(
            said,
            "an SSH bastion takes a password or a key file, not both"
        );
    }

    #[test]
    fn neither_secret_means_the_agent() {
        let config = bastion(&SshFields {
            password: Some(""),
            key_path: Some(""),
            ..good()
        })
        .expect("valid");
        assert!(matches!(
            config.credential,
            Credential::Agent { socket: None }
        ));
        assert_eq!(config.host, "bastion.example");
        assert_eq!(config.port, 22);
    }

    #[test]
    fn a_key_carries_its_passphrase() {
        let config = bastion(&SshFields {
            key_path: Some("/k"),
            passphrase: Some("pw"),
            ..good()
        })
        .expect("valid");
        match config.credential {
            Credential::Key { path, passphrase } => {
                assert_eq!(path, PathBuf::from("/k"));
                assert_eq!(passphrase.as_deref(), Some("pw"));
            }
            _ => panic!("expected a key credential"),
        }
    }
}
