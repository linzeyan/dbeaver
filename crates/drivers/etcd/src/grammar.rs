//! The statement language: one command per line, `get`, `put` and `del`.

use dbconn::DbError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Get {
        key: String,
        prefix: bool,
        limit: Option<u64>,
        rev: Option<i64>,
        /// Only keys that belong to no group (the `(root)` relation).
        root: bool,
    },
    Put {
        key: String,
        value: String,
        /// Leave the key's lease alone (`ignore_lease`); a plain put detaches it, as `etcdctl put` does.
        keep_lease: bool,
    },
    Del {
        key: String,
        prefix: bool,
    },
}

/// A parsed line and the line it was on (1-based).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub at: usize,
    pub command: Command,
}

const USAGE: &str = "a statement is one command per line: get <key> [--prefix] [--limit N] [--rev R], \
put <key> <value>, del <key> [--prefix]";

fn fail(message: impl Into<String>, text: &str, line: usize) -> DbError {
    DbError::new(message).at_position(caret(text, line))
}

/// The 1-based character offset where `line` starts, for a statement of more than one line;
/// a single line locates nothing, so it gets no position.
fn caret(text: &str, line: usize) -> Option<u32> {
    if !text.contains('\n') {
        return None;
    }
    let mut offset: u32 = 1;
    for (n, current) in text.split('\n').enumerate() {
        if n + 1 == line {
            return Some(offset);
        }
        offset += current.chars().count() as u32 + 1;
    }
    None
}

/// An argument and whether it was quoted (only an unquoted `--word` is a flag).
type Arg = (String, bool);

/// Whitespace separates; `"` and `'` quote, and inside quotes a backslash escapes the next
/// character (`\n`, `\t` and `\r` are the control characters). `None` for a quote never closed.
fn split_args(line: &str) -> Option<Vec<Arg>> {
    let mut args = Vec::new();
    let mut chars = line.chars().peekable();
    loop {
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        let Some(&first) = chars.peek() else {
            return Some(args);
        };
        let mut arg = String::new();
        let mut quoted = false;
        let mut quote: Option<char> = None;
        let _ = first;
        loop {
            let Some(c) = chars.next() else {
                if quote.is_some() {
                    return None;
                }
                break;
            };
            match quote {
                Some(q) if c == q => quote = None,
                Some(_) if c == '\\' => match chars.next()? {
                    'n' => arg.push('\n'),
                    't' => arg.push('\t'),
                    'r' => arg.push('\r'),
                    other => arg.push(other),
                },
                Some(_) => arg.push(c),
                None if c == '"' || c == '\'' => {
                    quote = Some(c);
                    quoted = true;
                }
                None if c.is_whitespace() => break,
                None => arg.push(c),
            }
        }
        args.push((arg, quoted));
    }
}

/// `text` as one argument this grammar reads back unchanged.
pub fn quote(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub fn parse(text: &str) -> Result<Vec<Line>, DbError> {
    let mut lines = Vec::new();
    for (n, current) in text.split('\n').enumerate() {
        if current.trim().is_empty() {
            continue;
        }
        let at = n + 1;
        let Some(args) = split_args(current) else {
            return Err(fail("this line opens a quote it never closes", text, at));
        };
        lines.push(Line {
            at,
            command: command(args, text, at)?,
        });
    }
    if lines.is_empty() {
        return Err(DbError::new(USAGE));
    }
    Ok(lines)
}

fn command(args: Vec<Arg>, text: &str, at: usize) -> Result<Command, DbError> {
    let name = args[0].0.to_ascii_lowercase();
    let mut positional: Vec<String> = Vec::new();
    let mut flags: Vec<(String, Option<String>)> = Vec::new();
    let mut rest = args.into_iter().skip(1).peekable();
    while let Some((arg, quoted)) = rest.next() {
        if !quoted && arg.starts_with("--") {
            let takes_value = matches!(arg.as_str(), "--limit" | "--rev");
            let value = if takes_value {
                match rest.next() {
                    Some((v, _)) => Some(v),
                    None => return Err(fail(format!("{arg} needs a number after it"), text, at)),
                }
            } else {
                None
            };
            flags.push((arg, value));
        } else {
            positional.push(arg);
        }
    }
    let allowed: &[&str] = match name.as_str() {
        "get" => &["--prefix", "--limit", "--rev", "--root"],
        "put" => &["--keep-lease"],
        "del" => &["--prefix"],
        "watch" => {
            return Err(fail("use Watch in the Content tab", text, at));
        }
        other => {
            return Err(fail(
                format!("{other} is not a command here. {USAGE}"),
                text,
                at,
            ));
        }
    };
    for (flag, _) in &flags {
        if !allowed.contains(&flag.as_str()) {
            return Err(fail(format!("{name} has no {flag} option"), text, at));
        }
    }
    let has = |f: &str| flags.iter().any(|(n, _)| n == f);
    let number = |f: &str| -> Result<Option<i64>, DbError> {
        match flags
            .iter()
            .find(|(n, _)| n == f)
            .and_then(|(_, v)| v.as_ref())
        {
            None => Ok(None),
            Some(v) => v
                .parse::<i64>()
                .map(Some)
                .map_err(|_| fail(format!("{f} takes a whole number, not {v:?}"), text, at)),
        }
    };
    let arity = |want: usize, shape: &str| -> Result<(), DbError> {
        if positional.len() == want {
            Ok(())
        } else {
            Err(fail(
                format!("{name} takes {shape}, as in {USAGE}"),
                text,
                at,
            ))
        }
    };
    match name.as_str() {
        "get" => {
            arity(1, "one key")?;
            let key = positional.remove(0);
            let prefix = has("--prefix");
            if key.is_empty() && !prefix {
                return Err(fail(
                    "an empty key names nothing; use --prefix to read every key",
                    text,
                    at,
                ));
            }
            if has("--root") && !prefix {
                return Err(fail("--root goes with --prefix", text, at));
            }
            let limit = match number("--limit")? {
                Some(n) if n >= 1 => Some(n as u64),
                Some(_) => return Err(fail("--limit must be at least 1", text, at)),
                None => None,
            };
            let rev = match number("--rev")? {
                Some(n) if n >= 1 => Some(n),
                Some(_) => return Err(fail("--rev must be at least 1", text, at)),
                None => None,
            };
            Ok(Command::Get {
                key,
                prefix,
                limit,
                rev,
                root: has("--root"),
            })
        }
        "put" => {
            arity(2, "a key and a value")?;
            let value = positional.remove(1);
            let key = positional.remove(0);
            if key.is_empty() {
                return Err(fail("a key cannot be empty", text, at));
            }
            Ok(Command::Put {
                key,
                value,
                keep_lease: has("--keep-lease"),
            })
        }
        _ => {
            arity(1, "one key")?;
            let key = positional.remove(0);
            let prefix = has("--prefix");
            if key.is_empty() {
                return Err(fail(
                    if prefix {
                        "del with an empty prefix would delete every key; refused"
                    } else {
                        "a key cannot be empty"
                    },
                    text,
                    at,
                ));
            }
            Ok(Command::Del { key, prefix })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(text: &str) -> Command {
        let mut lines = parse(text).unwrap();
        assert_eq!(lines.len(), 1);
        lines.remove(0).command
    }

    #[test]
    fn get_reads_its_options() {
        assert_eq!(
            one("get /a/ --prefix --limit 5 --rev 9"),
            Command::Get {
                key: "/a/".into(),
                prefix: true,
                limit: Some(5),
                rev: Some(9),
                root: false
            }
        );
        assert_eq!(
            one("GET k"),
            Command::Get {
                key: "k".into(),
                prefix: false,
                limit: None,
                rev: None,
                root: false
            }
        );
    }

    #[test]
    fn a_value_may_be_quoted_and_escaped() {
        assert_eq!(
            one(r#"put "my key" "hello \"world\"\nline2""#),
            Command::Put {
                key: "my key".into(),
                value: "hello \"world\"\nline2".into(),
                keep_lease: false
            }
        );
        assert_eq!(
            one("put k 'single quoted'"),
            Command::Put {
                key: "k".into(),
                value: "single quoted".into(),
                keep_lease: false
            }
        );
    }

    #[test]
    fn quote_and_parse_are_inverse() {
        for text in [
            "plain",
            "with space",
            "q\"uote",
            "back\\slash",
            "new\nline\ttab",
            "日本語",
        ] {
            let line = format!("put {} {}", quote(text), quote(text));
            assert_eq!(
                one(&line),
                Command::Put {
                    key: text.into(),
                    value: text.into(),
                    keep_lease: false
                },
                "{text:?}"
            );
        }
        // An empty value survives the round trip too.
        assert_eq!(
            one(&format!("put k {}", quote(""))),
            Command::Put {
                key: "k".into(),
                value: String::new(),
                keep_lease: false
            }
        );
    }

    #[test]
    fn a_quoted_word_that_looks_like_a_flag_is_a_key() {
        assert_eq!(
            one(r#"get "--prefix""#),
            Command::Get {
                key: "--prefix".into(),
                prefix: false,
                limit: None,
                rev: None,
                root: false
            }
        );
    }

    #[test]
    fn an_empty_prefix_reads_everything_but_deletes_nothing() {
        assert!(
            matches!(one(r#"get "" --prefix"#), Command::Get { ref key, prefix: true, .. } if key.is_empty())
        );
        assert!(parse(r#"get """#).is_err());
        assert!(parse(r#"del "" --prefix"#).is_err());
    }

    #[test]
    fn watch_is_refused_with_where_to_go() {
        let e = parse("watch a --prefix").unwrap_err();
        assert!(
            e.to_string().contains("use Watch in the Content tab"),
            "{e}"
        );
    }

    #[test]
    fn a_bad_line_reports_where_only_in_a_multi_line_statement() {
        assert_eq!(parse("wibble x").unwrap_err().statement_position(), None);
        let e = parse("put a b\nwibble x").unwrap_err();
        assert_eq!(e.statement_position(), Some(9));
        assert!(parse("get a --limit").is_err());
        assert!(parse("get a --limit x").is_err());
        assert!(parse("get a --bogus").is_err());
        assert!(parse("put a").is_err());
        assert!(parse("put a \"open").is_err());
        assert!(parse("  \n").is_err());
    }
}
