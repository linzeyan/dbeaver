//! What may run over MCP. A port of `MCPReadOnlyGuard.swift`, plus the core's own reading of
//! the statement (`dbsql::danger`) as a second opinion once the connection's dialect is known.
//!
//! The first pass scans: it strips quoted text and comments, refuses a second statement, and
//! admits only a read verb with no write word in the rest. It is deliberately a scan, not a
//! parse, and errs towards refusing: `WITH` is refused whole because a CTE can carry a write.

use dbsql::{Danger, Dialect};

/// Why `sql` may not run, or `None` when the scan lets it through. Needs no dialect, so it can
/// answer before a connection is opened.
pub fn obstacle(sql: &str) -> Option<String> {
    let stripped = match strip(sql) {
        Stripped::Unterminated => {
            return Some("Unterminated quote or comment. Refused rather than guessed at.".into());
        }
        Stripped::ExecutableComment => {
            return Some(
                "Executable comments (/*! … */) run on the server. The guard does not relay what it cannot read."
                    .into(),
            );
        }
        Stripped::Clean(text) => text,
    };
    let mut statement = stripped.trim();
    if let Some(rest) = statement.strip_suffix(';') {
        statement = rest.trim();
    }
    if statement.contains(';') {
        return Some("One statement at a time over MCP.".into());
    }
    let tokens = words(statement);
    let Some(verb) = tokens.first() else {
        return Some("Nothing to run.".into());
    };
    match verb.as_str() {
        // SHOW takes no subquery on any dialect that has it, so the verb is the whole verdict.
        "SHOW" => None,
        "SELECT" | "DESCRIBE" | "DESC" | "EXPLAIN" => tokens
            .iter()
            .find(|t| FORBIDDEN.contains(&t.as_str()))
            .map(|caught| format!("{caught} does not belong in a read.")),
        "WITH" => Some(
            "WITH can carry writes in its body. Refused until the guard can parse rather than scan."
                .into(),
        ),
        _ => Some("Only reads run over MCP: SELECT, SHOW, EXPLAIN, DESCRIBE.".into()),
    }
}

/// The whole verdict once the dialect is known.
///
/// There is no switch for writes, so a production connection is read-only by the same rule as
/// every other one: nothing a connection's flags say (`production`, `read_only`) can widen
/// what this lets through.
pub fn verdict(sql: &str, dialect: Option<&Dialect>) -> Result<(), String> {
    if let Some(why) = obstacle(sql) {
        return Err(why);
    }
    if let Some(dialect) = dialect {
        let danger = dbsql::danger(sql, dialect);
        if danger != Danger::Safe {
            return Err(format!(
                "The statement reads as {}, and only reads run over MCP.",
                danger.name()
            ));
        }
    }
    Ok(())
}

const FORBIDDEN: &[&str] = &[
    "INSERT",
    "UPDATE",
    "DELETE",
    "REPLACE",
    "MERGE",
    "UPSERT",
    "DROP",
    "ALTER",
    "CREATE",
    "TRUNCATE",
    "RENAME",
    "GRANT",
    "REVOKE",
    "SET",
    "USE",
    "CALL",
    "EXEC",
    "EXECUTE",
    "COPY",
    "IMPORT",
    "LOAD",
    "LOAD_FILE",
    "OUTFILE",
    "DUMPFILE",
    "INTO",
    "VACUUM",
    "ANALYZE",
    "ANALYSE",
    "REINDEX",
    "CLUSTER",
    "CHECKPOINT",
    "LOCK",
    "SHARE",
    "BEGIN",
    "COMMIT",
    "ROLLBACK",
    "START",
    "SAVEPOINT",
    "ATTACH",
    "DETACH",
    "PRAGMA",
    "KILL",
    "DO",
    "INSTALL",
    "RESET",
    "DECLARE",
    "PREPARE",
    "DEALLOCATE",
    "REFRESH",
    "LISTEN",
    "NOTIFY",
    "UNLISTEN",
];

enum Stripped {
    Clean(String),
    Unterminated,
    ExecutableComment,
}

fn strip(sql: &str) -> Stripped {
    let chars: Vec<char> = sql.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '\'' | '"' | '`' => {
                out.push(' ');
                i += 1;
                let mut closed = false;
                while i < chars.len() {
                    if chars[i] == c {
                        // Doubling is the one escape every dialect agrees on.
                        if i + 1 < chars.len() && chars[i + 1] == c {
                            i += 2;
                            continue;
                        }
                        i += 1;
                        closed = true;
                        break;
                    }
                    i += 1;
                }
                if !closed {
                    return Stripped::Unterminated;
                }
            }
            '$' => match dollar_tag(&chars, i) {
                Some((tag, after_open)) => match find_closer(&tag, &chars, after_open) {
                    Some(end) => {
                        out.push(' ');
                        i = end;
                    }
                    None => return Stripped::Unterminated,
                },
                None => {
                    out.push(c);
                    i += 1;
                }
            },
            '-' => {
                let comment = chars.get(i + 1) == Some(&'-')
                    && matches!(chars.get(i + 2), None | Some(' ' | '\t' | '\n' | '\r'));
                if comment {
                    while i < chars.len() && chars[i] != '\n' {
                        i += 1;
                    }
                    out.push(' ');
                } else {
                    out.push(c);
                    i += 1;
                }
            }
            '/' if chars.get(i + 1) == Some(&'*') => {
                let after = i + 2;
                if chars.get(after) == Some(&'!')
                    || (chars.get(after) == Some(&'M') && chars.get(after + 1) == Some(&'!'))
                {
                    return Stripped::ExecutableComment;
                }
                let mut j = after;
                let mut closed = false;
                while j + 1 < chars.len() {
                    if chars[j] == '*' && chars[j + 1] == '/' {
                        closed = true;
                        break;
                    }
                    j += 1;
                }
                if !closed {
                    return Stripped::Unterminated;
                }
                out.push(' ');
                i = j + 2;
            }
            _ => {
                out.push(c);
                i += 1;
            }
        }
    }
    Stripped::Clean(out)
}

/// A PostgreSQL dollar quote opener `$tag$`: the tag is empty or does not start with a digit
/// (`$1` stays a parameter).
fn dollar_tag(chars: &[char], at: usize) -> Option<(Vec<char>, usize)> {
    let mut j = at + 1;
    let mut tag = Vec::new();
    while j < chars.len() && (chars[j].is_alphanumeric() || chars[j] == '_') {
        tag.push(chars[j]);
        j += 1;
    }
    if chars.get(j) != Some(&'$') {
        return None;
    }
    if tag.first().is_some_and(|c| c.is_numeric()) {
        return None;
    }
    Some((tag, j + 1))
}

fn find_closer(tag: &[char], chars: &[char], from: usize) -> Option<usize> {
    let mut closer = vec!['$'];
    closer.extend_from_slice(tag);
    closer.push('$');
    let mut i = from;
    while i + closer.len() <= chars.len() {
        if chars[i..i + closer.len()] == closer[..] {
            return Some(i + closer.len());
        }
        i += 1;
    }
    None
}

fn words(statement: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    for c in statement.chars() {
        if c.is_alphanumeric() || c == '_' {
            current.push(c);
        } else if !current.is_empty() {
            tokens.push(current.to_uppercase());
            current.clear();
        }
    }
    if !current.is_empty() {
        tokens.push(current.to_uppercase());
    }
    tokens
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refused(sql: &str) -> bool {
        verdict(sql, Some(dbsql::for_scheme("sqlite"))).is_err()
    }

    #[test]
    fn reads_run() {
        for sql in [
            "SELECT 1",
            "select * from t;",
            "SHOW CREATE TABLE t",
            "EXPLAIN SELECT 1",
            "DESCRIBE t",
            // Words inside text and comments are not statements.
            "SELECT 'DROP TABLE t; --' AS note",
            "SELECT 1 -- DELETE FROM t",
            "SELECT \"update\" FROM t",
        ] {
            assert_eq!(
                verdict(sql, Some(dbsql::for_scheme("sqlite"))),
                Ok(()),
                "{sql}"
            );
        }
    }

    #[test]
    fn writes_and_ddl_are_refused() {
        for sql in [
            "INSERT INTO t VALUES (1)",
            "UPDATE t SET a = 1",
            "DELETE FROM t",
            "DROP TABLE t",
            "CREATE TABLE t (a int)",
            "ALTER TABLE t ADD b int",
            "TRUNCATE t",
            "WITH x AS (SELECT 1) DELETE FROM t",
            "SELECT * INTO copy FROM t",
            "SELECT 1; DROP TABLE t",
            "SELECT 1 /*! DROP TABLE t */",
            "SELECT 'open",
            "",
        ] {
            assert!(refused(sql), "{sql}");
        }
    }

    #[test]
    fn the_guard_says_why_in_the_swift_sentences() {
        assert_eq!(
            obstacle("DELETE FROM widgets").as_deref(),
            Some("Only reads run over MCP: SELECT, SHOW, EXPLAIN, DESCRIBE.")
        );
        assert_eq!(
            obstacle("SELECT 1; SELECT 2").as_deref(),
            Some("One statement at a time over MCP.")
        );
    }

    #[test]
    fn the_core_reading_is_a_second_opinion() {
        // Passes the scan (the verb is a read) but the core does not call it safe.
        let sqlite = dbsql::for_scheme("sqlite");
        assert_eq!(dbsql::danger("SELECT 1", sqlite), Danger::Safe);
        assert!(verdict("VACUUM", Some(sqlite)).is_err());
    }
}
