//! Where the saved-connections file lives. The same rule `ConnectionDirectories` in
//! `apps/macos/Sources/DbClient/Connection.swift` follows, so both front ends read one file.

use std::path::{Path, PathBuf};

/// `$XDG_CONFIG_HOME` when it is an absolute path, else `~/.config`.
///
/// A relative `XDG_CONFIG_HOME` is ignored, as the XDG specification says and as the Swift
/// app does: otherwise the file would move with the directory the app was started from.
/// The connections file is `<this>/dbclient/connections.json`.
pub fn config_dir() -> PathBuf {
    config_dir_from(
        std::env::var_os("XDG_CONFIG_HOME").as_deref(),
        home_dir().as_deref(),
    )
}

/// [`config_dir`] with its inputs as arguments, so the rule can be tested without touching
/// the process environment.
pub fn config_dir_from(xdg_config_home: Option<&std::ffi::OsStr>, home: Option<&Path>) -> PathBuf {
    if let Some(xdg) = xdg_config_home {
        let xdg = Path::new(xdg);
        if xdg.is_absolute() {
            return xdg.to_path_buf();
        }
    }
    home.map_or_else(|| PathBuf::from(".config"), |h| h.join(".config"))
}

pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

/// `~/.ssh/known_hosts`, which the SSH bastion's host key is checked against. Empty when
/// there is no home directory: the core then refuses the tunnel with its own sentence.
pub fn known_hosts() -> String {
    home_dir()
        .map(|h| {
            h.join(".ssh")
                .join("known_hosts")
                .to_string_lossy()
                .into_owned()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn an_absolute_xdg_config_home_wins() {
        let dir = config_dir_from(Some(OsStr::new("/tmp/xdg")), Some(Path::new("/home/me")));
        assert_eq!(dir, PathBuf::from("/tmp/xdg"));
    }

    #[test]
    fn a_relative_or_missing_xdg_config_home_means_dot_config() {
        let home = Some(Path::new("/home/me"));
        assert_eq!(
            config_dir_from(Some(OsStr::new(".config")), home),
            PathBuf::from("/home/me/.config")
        );
        assert_eq!(
            config_dir_from(Some(OsStr::new("")), home),
            PathBuf::from("/home/me/.config")
        );
        assert_eq!(
            config_dir_from(None, home),
            PathBuf::from("/home/me/.config")
        );
    }
}
