//! What could be typed at the caret: the question the text asks ([`dbsql::complete`]) put to
//! the connection's names ([`dbcatalog::Names`]).
//!
//! Moved out of `db_complete_json` so that the C ABI and the Rust front ends answer alike.
//! It does not take `Connection::lane()`: `Names` reads its own cache behind its own locks and
//! may ask the driver for metadata, which is the same thing the navigator does while a
//! statement runs.

pub use dbcatalog::{Kind, Suggestion};

use crate::Connection;

/// The most suggestions one answer carries.
///
/// Cut here rather than in the catalog: the catalog's ranking decides which thousand survive,
/// so it has to have ranked all of them first.
pub const SUGGESTION_CAP: usize = 1000;

/// An answer: what accepting one of the suggestions replaces, and the suggestions, best first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offers {
    /// The characters already typed of the name, as `dbsql::Completion::span` says (character
    /// offsets, not bytes). Empty (`start == end`) where nothing has been typed.
    pub span: dbsql::Span,
    pub suggestions: Vec<Suggestion>,
}

/// The suggestions for `caret` (characters from zero) in `text`, with the span they replace.
pub async fn offers(conn: &Connection, text: &str, caret: u32) -> Offers {
    let question = dbsql::complete(text, caret, conn.names().dialect());
    let mut suggestions = conn.names().suggest(&question).await;
    suggestions.truncate(SUGGESTION_CAP);
    Offers {
        span: question.span,
        suggestions,
    }
}

/// The suggestions alone.
pub async fn suggest(conn: &Connection, text: &str, caret: u32) -> Vec<Suggestion> {
    offers(conn, text, caret).await.suggestions
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ConnectRequest;

    async fn sqlite() -> (tempfile::TempDir, Connection) {
        let dir = tempfile::tempdir().expect("a temp dir");
        let path = dir.path().join("c.db");
        std::fs::File::create(&path).expect("an empty file");
        let conn = Connection::open(ConnectRequest {
            url: format!("sqlite://{}", path.display()),
            bastion: None,
            timeout: None,
        })
        .await
        .unwrap_or_else(|e| panic!("sqlite should open: {e}"));
        (dir, conn)
    }

    #[tokio::test]
    async fn a_relation_is_offered_after_from() {
        let (_dir, conn) = sqlite().await;
        {
            let _lane = conn.lane().await;
            conn.driver()
                .query("CREATE TABLE customers(id INTEGER, name TEXT)", 10)
                .await
                .expect("create")
                .next_batch()
                .await
                .expect("run");
        }
        let text = "SELECT * FROM cu";
        let answer = offers(&conn, text, text.chars().count() as u32).await;
        assert_eq!(answer.span, 14..16);
        assert!(
            answer.suggestions.iter().any(|s| s.label == "customers"),
            "{:?}",
            answer
                .suggestions
                .iter()
                .map(|s| &s.label)
                .collect::<Vec<_>>()
        );
        let plain = suggest(&conn, text, text.chars().count() as u32).await;
        assert_eq!(plain, answer.suggestions);
    }
}
