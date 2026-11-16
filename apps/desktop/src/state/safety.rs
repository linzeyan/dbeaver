//! The rules that decide whether a tab may write, and what a write must ask first.

use dbsql::Danger;

use super::sessions::{Safety, Session};

/// Every write path of this client asks this first. A read-only connection refuses all of them.
pub fn guard_write(session: &Session) -> Result<(), String> {
    guard_safety(&session.safety)
}

pub fn guard_safety(safety: &Safety) -> Result<(), String> {
    if safety.read_only {
        Err("this connection is read-only; edit the connection to allow changes".to_string())
    } else {
        Ok(())
    }
}

/// The question a production connection puts before a save, or `None` when it runs straight away.
pub fn confirm_save(safety: &Safety, statements: usize, danger: Danger) -> Option<String> {
    if !safety.production || statements == 0 {
        return None;
    }
    Some(format!(
        "This is a production connection. Run {} statement{} ({} danger)?",
        statements,
        if statements == 1 { "" } else { "s" },
        danger.name()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_only_refuses() {
        let s = Safety {
            read_only: true,
            production: false,
        };
        assert!(guard_safety(&s).unwrap_err().contains("read-only"));
        assert!(guard_safety(&Safety::default()).is_ok());
    }

    #[test]
    fn production_asks_with_count_and_class() {
        let s = Safety {
            read_only: false,
            production: true,
        };
        let q = confirm_save(&s, 3, Danger::Modify).unwrap();
        assert!(q.contains("3 statements") && q.contains("modify"), "{q}");
        assert!(confirm_save(&Safety::default(), 3, Danger::Modify).is_none());
        assert!(confirm_save(&s, 0, Danger::Safe).is_none());
    }
}
