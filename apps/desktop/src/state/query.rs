//! The Query view's buffers, and the pure rules for what a Run sends.
//!
//! No Slint types. Offsets into text are **characters**, as `dbsql` counts them; Slint's
//! `set-selection-offsets` wants **bytes**, so [`char_to_byte`] stands between the two and every
//! caret goes through [`error_spot`].

use dbsql::{Dialect, Span};

/// Longest a statement is quoted in the outcome list.
pub const OUTCOME_TEXT_CHARS: usize = 80;

// ---- the buffer -------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Buffer {
    pub id: u64,
    pub name: String,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenameError {
    /// The name is empty or only whitespace.
    Blank,
}

/// What a Query tab edits: one buffer. Several buffers on one connection are several Query tabs,
/// so there is no list here. Persisted by the session file (`state::restore`).
#[derive(Debug, Clone)]
pub struct QueryState {
    buffer: Buffer,
}

impl Default for QueryState {
    fn default() -> Self {
        Self::new()
    }
}

impl QueryState {
    /// An empty buffer, `Query 1`.
    pub fn new() -> Self {
        Self::named("Query 1", "")
    }

    pub fn named(name: &str, text: &str) -> Self {
        QueryState {
            // The id is part of the key of the tab's run; one buffer per tab makes 1 enough.
            buffer: Buffer {
                id: 1,
                name: name.to_owned(),
                text: text.to_owned(),
            },
        }
    }

    pub fn active(&self) -> &Buffer {
        &self.buffer
    }

    pub fn active_mut(&mut self) -> &mut Buffer {
        &mut self.buffer
    }

    /// Renames the buffer to `name` without its surrounding whitespace. A blank name is refused
    /// and the old one stays.
    pub fn rename(&mut self, name: &str) -> Result<(), RenameError> {
        let name = name.trim();
        if name.is_empty() {
            return Err(RenameError::Blank);
        }
        self.buffer.name = name.to_owned();
        Ok(())
    }
}

// ---- what to run ------------------------------------------------------------------------------

/// Byte offset of character offset `chars` in `text`; past the end is the end.
pub fn char_to_byte(text: &str, chars: u32) -> usize {
    text.char_indices()
        .nth(chars as usize)
        .map_or(text.len(), |(byte, _)| byte)
}

/// The text a character span covers.
pub fn slice_chars<'a>(text: &'a str, span: &Span) -> &'a str {
    &text[char_to_byte(text, span.start)..char_to_byte(text, span.end)]
}

/// The whole buffer without the whitespace around it; `None` when nothing is left.
fn whole(text: &str) -> Option<Span> {
    let chars: Vec<char> = text.chars().collect();
    let start = chars.iter().position(|c| !c.is_whitespace())?;
    let end = chars.iter().rposition(|c| !c.is_whitespace())? + 1;
    Some(start as u32..end as u32)
}

/// What ⌘R sends, as a character span of `text` (exactly the text to send: a server error
/// position counts from its first character).
///
/// * `selection` is what the editor can say. `None` — nothing selected, or an editor that cannot
///   say — runs the whole buffer.
/// * A non-empty selection wins, as written (trimmed of surrounding blanks).
/// * An empty one is a caret: on a connection that `splits` it means the statement the caret is
///   in; on one that does not (MongoDB, Redis), the whole buffer, because one buffer is one
///   statement there.
pub fn statement_to_run(
    text: &str,
    selection: Option<Span>,
    dialect: &Dialect,
    splits: bool,
) -> Option<Span> {
    match selection {
        Some(sel) if sel.start != sel.end => dbsql::target(text, sel, dialect).map(|t| t.span),
        Some(caret) if splits => dbsql::target(text, caret, dialect).map(|t| t.span),
        _ => whole(text),
    }
}

/// What Run Script sends, in order: every statement when the connection `splits`, otherwise the
/// buffer as the one statement it is.
pub fn script_statements(text: &str, dialect: &Dialect, splits: bool) -> Vec<Span> {
    if splits {
        dbsql::statements(text, dialect)
    } else {
        whole(text).into_iter().collect()
    }
}

/// Where an error lands in the buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ErrorSpot {
    /// Character offset into the buffer.
    pub chars: u32,
    /// Byte offset into the buffer — what `set-selection-offsets` takes.
    pub byte: usize,
    /// 1-based.
    pub line: usize,
    pub column: usize,
}

/// Maps a server error `position` (1-based characters into the statement sent, `sent` being that
/// statement's span in `text`) to the buffer. `None` for a position that cannot have come from it.
pub fn error_spot(text: &str, sent: &Span, position: u32) -> Option<ErrorSpot> {
    let chars = dbsql::error_offset(position, sent)?;
    let byte = char_to_byte(text, chars);
    let before = &text[..byte];
    let line = before.matches('\n').count() + 1;
    let column = before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1;
    Some(ErrorSpot {
        chars,
        byte,
        line,
        column,
    })
}

// ---- words ------------------------------------------------------------------------------------

/// The statement on one line, cut to [`OUTCOME_TEXT_CHARS`] with `…` when it was longer.
pub fn quote_statement(statement: &str) -> String {
    let one_line = statement.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() > OUTCOME_TEXT_CHARS {
        let cut: String = one_line.chars().take(OUTCOME_TEXT_CHARS).collect();
        format!("{cut}…")
    } else {
        one_line
    }
}

/// `1 row`, `2 rows`: the one place a count meets its noun, so no caller prints `1 rows`.
pub fn plural(n: u64, one: &str, many: &str) -> String {
    format!(
        "{} {}",
        crate::content::group_digits(n as usize),
        if n == 1 { one } else { many }
    )
}

/// How a statement ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ending {
    Running,
    /// `columns`: it had result columns, so `rows` counts rows; otherwise `affected` is the count.
    Done {
        columns: bool,
        rows: usize,
        affected: Option<u64>,
        /// More rows came than are kept; `rows` is what is held.
        capped: bool,
    },
    Failed(String),
    Stopped,
}

/// The result column of the outcome list.
pub fn ending_text(ending: &Ending) -> String {
    match ending {
        Ending::Running => "running…".into(),
        Ending::Done {
            columns: true,
            rows,
            capped: true,
            ..
        } => {
            format!("first {} rows", crate::content::group_digits(*rows))
        }
        Ending::Done {
            columns: true,
            rows,
            ..
        } => plural(*rows as u64, "row", "rows"),
        Ending::Done { affected, .. } => match affected {
            Some(n) => format!("{} affected", plural(*n, "row", "rows")),
            None => "done".into(),
        },
        Ending::Failed(message) => message.lines().next().unwrap_or("").to_owned(),
        Ending::Stopped => "stopped".into(),
    }
}

/// The footer after a single statement: `2 rows · 12 ms`, `3 rows affected · 12 ms`.
pub fn summary_line(ending: &Ending, millis: u128) -> String {
    match ending {
        Ending::Done { .. } => format!("{} · {millis} ms", ending_text(ending)),
        Ending::Stopped => format!("stopped · {millis} ms"),
        Ending::Failed(_) => format!("failed · {millis} ms"),
        Ending::Running => "running…".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sqlite() -> &'static Dialect {
        dbsql::for_scheme("sqlite")
    }

    // ---- buffer

    #[test]
    fn a_new_buffer_is_query_1_and_empty() {
        let q = QueryState::new();
        assert_eq!(q.active().name, "Query 1");
        assert!(q.active().text.is_empty());
    }

    #[test]
    fn rename_trims_and_refuses_blank() {
        let mut q = QueryState::new();
        assert_eq!(q.rename("  report  "), Ok(()));
        assert_eq!(q.active().name, "report");
        assert_eq!(q.rename("   "), Err(RenameError::Blank));
        assert_eq!(q.rename(""), Err(RenameError::Blank));
        assert_eq!(
            q.active().name,
            "report",
            "a refused rename changes nothing"
        );
    }

    // ---- what to run

    #[test]
    fn selection_wins() {
        let text = "SELECT 1; SELECT 2; SELECT 3";
        let span = statement_to_run(text, Some(10..19), sqlite(), true).unwrap();
        assert_eq!(slice_chars(text, &span), "SELECT 2;");
        // Without splitting too: a highlight is taken as written.
        let span = statement_to_run(text, Some(10..19), sqlite(), false).unwrap();
        assert_eq!(slice_chars(text, &span), "SELECT 2;");
    }

    #[test]
    fn no_selection_runs_the_whole_buffer_trimmed() {
        let text = "\n  SELECT 1;\nSELECT 2;  \n";
        let span = statement_to_run(text, None, sqlite(), true).unwrap();
        assert_eq!(slice_chars(text, &span), "SELECT 1;\nSELECT 2;");
    }

    #[test]
    fn a_connection_that_does_not_split_runs_the_whole_buffer_even_from_a_caret() {
        let text = "{\"a\": 1}; {\"b\": 2}";
        let caret = Some(12..12);
        let span = statement_to_run(text, caret, sqlite(), false).unwrap();
        assert_eq!(slice_chars(text, &span), text);
    }

    #[test]
    fn a_caret_on_a_splitting_connection_picks_its_statement() {
        let text = "SELECT 1; SELECT 2";
        let span = statement_to_run(text, Some(12..12), sqlite(), true).unwrap();
        assert_eq!(slice_chars(text, &span), "SELECT 2");
    }

    #[test]
    fn nothing_to_run() {
        assert_eq!(statement_to_run("", None, sqlite(), true), None);
        assert_eq!(statement_to_run(" \n\t ", None, sqlite(), true), None);
        assert_eq!(statement_to_run("   ", Some(0..3), sqlite(), true), None);
        assert!(script_statements("  ", sqlite(), true).is_empty());
        assert!(script_statements("", sqlite(), false).is_empty());
    }

    #[test]
    fn a_script_splits_unless_the_connection_does_not() {
        let text = "CREATE TABLE t(a); INSERT INTO t VALUES (1),(2); SELECT * FROM t;";
        let spans = script_statements(text, sqlite(), true);
        let parts: Vec<_> = spans.iter().map(|s| slice_chars(text, s)).collect();
        assert_eq!(
            parts,
            [
                "CREATE TABLE t(a)",
                "INSERT INTO t VALUES (1),(2)",
                "SELECT * FROM t"
            ]
        );
        let whole = script_statements(text, sqlite(), false);
        assert_eq!(whole.len(), 1);
        assert_eq!(slice_chars(text, &whole[0]), text.trim());
    }

    // ---- error positions

    #[test]
    fn a_position_in_the_second_statement_lands_in_the_second_statement() {
        let text = "SELECT 1;\nSELEC 2;";
        let spans = dbsql::statements(text, sqlite());
        assert_eq!(spans.len(), 2);
        // The server was handed "SELEC 2" and says position 1.
        let spot = error_spot(text, &spans[1], 1).unwrap();
        assert_eq!(spot.chars, 10);
        assert_eq!(spot.byte, 10);
        assert_eq!((spot.line, spot.column), (2, 1));
        // Position 7 is the "2".
        let spot = error_spot(text, &spans[1], 7).unwrap();
        assert_eq!((spot.line, spot.column), (2, 7));
    }

    #[test]
    fn a_position_counts_characters_and_the_caret_is_in_bytes() {
        // "é" is two bytes. The error is at the "x" after it: character 12, byte 13.
        let text = "SELECT 'é' x FROM t";
        let sent = 0..text.chars().count() as u32;
        let spot = error_spot(text, &sent, 12).unwrap();
        assert_eq!(spot.chars, 11);
        assert_eq!(spot.byte, 12);
        assert_eq!(&text[spot.byte..spot.byte + 1], "x");
        assert_eq!((spot.line, spot.column), (1, 12));
    }

    #[test]
    fn end_of_input_is_a_real_position_and_beyond_it_is_not() {
        let text = "SELECT";
        let sent = 0..6;
        assert_eq!(error_spot(text, &sent, 7).unwrap().byte, 6);
        assert_eq!(error_spot(text, &sent, 8), None);
        assert_eq!(error_spot(text, &sent, 0), None, "zero means no position");
    }

    // ---- words

    #[test]
    fn statements_are_quoted_on_one_line_and_cut_at_80() {
        assert_eq!(quote_statement("SELECT *\n  FROM   t"), "SELECT * FROM t");
        let long = format!("SELECT {}", "x".repeat(200));
        let quoted = quote_statement(&long);
        assert_eq!(quoted.chars().count(), 81);
        assert!(quoted.ends_with('…'));
        let exact = "y".repeat(80);
        assert_eq!(quote_statement(&exact), exact);
    }

    #[test]
    fn outcomes_read_as_rows_or_affected() {
        let rows = |n| Ending::Done {
            columns: true,
            rows: n,
            affected: Some(n as u64),
            capped: false,
        };
        assert_eq!(ending_text(&rows(1)), "1 row");
        assert_eq!(ending_text(&rows(2)), "2 rows");
        let wrote = Ending::Done {
            columns: false,
            rows: 0,
            affected: Some(2),
            capped: false,
        };
        assert_eq!(ending_text(&wrote), "2 rows affected");
        assert_eq!(summary_line(&wrote, 12), "2 rows affected · 12 ms");
        assert_eq!(summary_line(&rows(1234), 3), "1,234 rows · 3 ms");
        let none = Ending::Done {
            columns: false,
            rows: 0,
            affected: Some(0),
            capped: false,
        };
        assert_eq!(ending_text(&none), "0 rows affected");
        assert_eq!(ending_text(&Ending::Stopped), "stopped");
        assert_eq!(ending_text(&Ending::Failed("a\nb".into())), "a");
    }
}
