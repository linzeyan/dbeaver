//! The statement language: Elasticsearch SQL, or Kibana console form.

use dbconn::DbError;
use http::Method;
use serde_json::Value;

#[derive(Debug, PartialEq)]
pub enum Statement {
    Sql(String),
    Request {
        method: Method,
        /// With a leading slash, and any query string still attached.
        path: String,
        body: Option<Value>,
    },
}

/// Percent-encodes one path segment, leaving what index names and patterns are made of
/// (`,` joins indices, `*` is a wildcard, `:` names a remote cluster).
pub fn segment(text: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || b"_.,*-:".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn parse(statement: &str) -> Result<Statement, DbError> {
    let trimmed = statement.trim_start();
    let first = trimmed
        .split(|c: char| c.is_whitespace())
        .next()
        .unwrap_or_default();
    if ["select", "show", "describe", "desc"]
        .iter()
        .any(|k| first.eq_ignore_ascii_case(k))
    {
        return Ok(Statement::Sql(
            statement.trim().trim_end_matches(';').to_string(),
        ));
    }

    let lead = statement.chars().count() - trimmed.chars().count();
    let (head, rest) = trimmed.split_once('\n').unwrap_or((trimmed, ""));
    let mut words = head.split_whitespace();
    let (Some(method), Some(path), None) = (words.next(), words.next(), words.next()) else {
        return Err(DbError::new(
            "a request starts with a method and a path, as in `GET /_cat/indices`; \
             SQL starts with SELECT, SHOW or DESCRIBE",
        )
        .at_position(Some(lead as u32 + 1)));
    };
    let method = match method.to_ascii_uppercase().as_str() {
        "GET" => Method::GET,
        "POST" => Method::POST,
        "PUT" => Method::PUT,
        "DELETE" => Method::DELETE,
        other => {
            return Err(DbError::new(format!(
                "{other} is not a method this driver sends (GET, POST, PUT or DELETE)"
            ))
            .at_position(Some(lead as u32 + 1)));
        }
    };
    let path = if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    };

    let body = if rest.trim().is_empty() {
        None
    } else {
        match serde_json::from_str::<Value>(rest) {
            Ok(v) => Some(v),
            Err(e) => {
                // Absolute 1-based character position: the lines before the body, then
                // serde's line and column within it.
                let before = lead + head.chars().count() + 1;
                let within: usize = rest
                    .split('\n')
                    .take(e.line().saturating_sub(1))
                    .map(|l| l.chars().count() + 1)
                    .sum();
                let total = statement.chars().count();
                let at = (before + within + e.column().max(1)).min(total + 1);
                return Err(DbError::new(format!("the request body is not JSON: {e}"))
                    .at_position(Some(at as u32)));
            }
        }
    };
    Ok(Statement::Request { method, path, body })
}

/// Where Elasticsearch SQL says it failed (`line 1:20: …`) as a 1-based character position in
/// `statement`, or `None` when the message names no place.
pub fn sql_position(message: &str, statement: &str) -> Option<u32> {
    let rest = &message[message.find("line ")? + 5..];
    let (line, rest) = rest.split_once(':')?;
    let column: String = rest.chars().take_while(char::is_ascii_digit).collect();
    let (line, column): (usize, usize) = (line.trim().parse().ok()?, column.parse().ok()?);
    if line == 0 {
        return None;
    }
    let before: usize = statement
        .split('\n')
        .take(line - 1)
        .map(|l| l.chars().count() + 1)
        .sum();
    let total = statement.chars().count();
    Some((before + column.max(1)).min(total + 1) as u32)
}

/// If `path` is a search, the index part (still encoded, empty for all indices).
pub fn search_index(path: &str) -> Option<&str> {
    let bare = path.split('?').next().unwrap_or(path).trim_end_matches('/');
    let index = bare.strip_suffix("/_search")?;
    let index = index.trim_start_matches('/');
    (!index.starts_with('_') || index == "_all").then_some(index)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sql_is_recognised_by_its_first_word_in_any_case() {
        for text in ["select 1", "  SHOW TABLES", "Describe x;"] {
            assert!(matches!(parse(text), Ok(Statement::Sql(_))), "{text}");
        }
        assert_eq!(
            parse("select 1;\n").unwrap(),
            Statement::Sql("select 1".into())
        );
    }

    #[test]
    fn console_form_is_a_method_a_path_and_a_json_body() {
        let got = parse("post idx/_search\n{\"size\": 3}").unwrap();
        assert_eq!(
            got,
            Statement::Request {
                method: Method::POST,
                path: "/idx/_search".into(),
                body: Some(json!({"size": 3}))
            }
        );
        let Statement::Request { body, .. } = parse("GET /_cat/indices?format=json").unwrap()
        else {
            panic!()
        };
        assert!(body.is_none());
    }

    #[test]
    fn a_bad_head_or_body_says_where() {
        assert_eq!(parse("WIBBLE").unwrap_err().statement_position(), Some(1));
        assert!(parse("PATCH /x").unwrap_err().to_string().contains("PATCH"));
        let text = "POST /i/_search\n{\"query\": ";
        let at = parse(text).unwrap_err().statement_position().unwrap();
        assert!(at >= 17 && at as usize <= text.chars().count() + 1, "{at}");
    }

    #[test]
    fn sql_errors_name_a_line_and_column() {
        assert_eq!(
            sql_position("HTTP 400: line 1:20: no viable", "select * from x where"),
            Some(20)
        );
        assert_eq!(sql_position("HTTP 400: line 2:3: x", "ab\ncdef"), Some(6));
        assert_eq!(sql_position("HTTP 400: line 1:99: x", "ab"), Some(3));
        assert_eq!(sql_position("HTTP 500: boom", "ab"), None);
    }

    #[test]
    fn a_search_path_names_its_index() {
        assert_eq!(search_index("/idx/_search"), Some("idx"));
        assert_eq!(search_index("/a,b/_search?x=1"), Some("a,b"));
        assert_eq!(search_index("/_search"), Some(""));
        assert_eq!(search_index("/idx/_count"), None);
        assert_eq!(search_index("/_sql/_search"), None);
    }

    #[test]
    fn segments_are_encoded_except_what_names_indices() {
        assert_eq!(segment("logs-*,b.c"), "logs-*,b.c");
        assert_eq!(segment("a b/c"), "a%20b%2Fc");
    }
}
