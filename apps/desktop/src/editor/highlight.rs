//! Token → colour class. Not drawn by the UI yet (see the spike note in `editor/mod.rs`); kept
//! and tested so that the mapping is settled once, and `Theme` carries the colours.
#![allow(dead_code)]

use dbsql::{Dialect, TokenKind, tokens};

/// The six colours an editor token can have. The integer values are what `Theme.editor-color`
/// takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    Plain = 0,
    Keyword = 1,
    String = 2,
    Number = 3,
    Comment = 4,
    Identifier = 5,
}

/// Which colour a token kind gets.
///
/// Follows the Swift editor's palette: a `$fn$…$fn$` body is a string to the server, so it takes
/// the string colour; a quoted identifier is a name, so it takes the identifier colour;
/// terminators, parameters, whitespace and anything else are plain.
pub fn class_of(kind: TokenKind) -> Class {
    match kind {
        TokenKind::Keyword => Class::Keyword,
        TokenKind::String | TokenKind::DollarQuoted => Class::String,
        TokenKind::Number => Class::Number,
        TokenKind::Comment => Class::Comment,
        TokenKind::Identifier | TokenKind::QuotedIdentifier => Class::Identifier,
        TokenKind::Terminator | TokenKind::Parameter | TokenKind::Whitespace | TokenKind::Other => {
            Class::Plain
        }
    }
}

/// A run of characters of one colour on one line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    pub text: String,
    pub class: Class,
}

/// `text` as lines of coloured runs. A token that spans lines (a block comment, a `$$` body) is
/// cut at each newline; the newline itself ends the line and is not in any run. Adjacent runs
/// of one class are merged.
pub fn lines(text: &str, dialect: &Dialect) -> Vec<Vec<Run>> {
    let chars: Vec<char> = text.chars().collect();
    let mut out: Vec<Vec<Run>> = vec![Vec::new()];
    let mut push = |out: &mut Vec<Vec<Run>>, piece: &str, class: Class| {
        if piece.is_empty() {
            return;
        }
        let line = out.last_mut().expect("one line at least");
        match line.last_mut() {
            Some(last) if last.class == class => last.text.push_str(piece),
            _ => line.push(Run {
                text: piece.to_owned(),
                class,
            }),
        }
    };
    let mut at = 0u32;
    for token in tokens(text, dialect) {
        // The lexer covers the text; a gap would be plain.
        if token.start > at {
            let gap: String = chars[at as usize..token.start as usize].iter().collect();
            split_into(&mut out, &gap, Class::Plain, &mut push);
        }
        let piece: String = chars[token.start as usize..token.end as usize]
            .iter()
            .collect();
        split_into(&mut out, &piece, class_of(token.kind), &mut push);
        at = token.end;
    }
    if (at as usize) < chars.len() {
        let rest: String = chars[at as usize..].iter().collect();
        split_into(&mut out, &rest, Class::Plain, &mut push);
    }
    out
}

fn split_into(
    out: &mut Vec<Vec<Run>>,
    piece: &str,
    class: Class,
    push: &mut impl FnMut(&mut Vec<Vec<Run>>, &str, Class),
) {
    let mut parts = piece.split('\n').peekable();
    while let Some(part) = parts.next() {
        let part = part.strip_suffix('\r').unwrap_or(part);
        push(out, part, class);
        if parts.peek().is_some() {
            out.push(Vec::new());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_kind_has_the_colour_the_swift_editor_gives_it() {
        use TokenKind::*;
        let table = [
            (Keyword, Class::Keyword),
            (String, Class::String),
            (DollarQuoted, Class::String),
            (Number, Class::Number),
            (Comment, Class::Comment),
            (Identifier, Class::Identifier),
            (QuotedIdentifier, Class::Identifier),
            (Terminator, Class::Plain),
            (Parameter, Class::Plain),
            (Whitespace, Class::Plain),
            (Other, Class::Plain),
        ];
        for (kind, class) in table {
            assert_eq!(class_of(kind), class, "{kind:?}");
        }
    }

    #[test]
    fn a_line_is_split_into_coloured_runs() {
        let got = lines("SELECT 1, 'é' -- hi", &dbsql::SQLITE);
        assert_eq!(got.len(), 1);
        let kinds: Vec<_> = got[0].iter().map(|r| (r.text.as_str(), r.class)).collect();
        assert_eq!(
            kinds,
            [
                ("SELECT", Class::Keyword),
                (" ", Class::Plain),
                ("1", Class::Number),
                (", ", Class::Plain),
                ("'é'", Class::String),
                (" ", Class::Plain),
                ("-- hi", Class::Comment),
            ]
        );
    }

    #[test]
    fn a_block_comment_is_cut_at_each_newline() {
        let got = lines("/* a\nb */ SELECT", &dbsql::SQLITE);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0][0].text, "/* a");
        assert_eq!(got[0][0].class, Class::Comment);
        assert_eq!(got[1][0].text, "b */");
        assert_eq!(got[1].last().unwrap().class, Class::Keyword);
    }

    #[test]
    fn the_runs_rebuild_the_text() {
        let text = "SELECT \"a b\", 😀\r\nFROM t; -- é\n\n";
        let rebuilt = lines(text, &dbsql::POSTGRES)
            .iter()
            .map(|l| l.iter().map(|r| r.text.as_str()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(rebuilt, text.replace("\r\n", "\n"));
    }

    /// The whole-buffer re-lex the brief accepts up to 5,000 lines. Prints the time so that the
    /// number can be quoted (`cargo test -p dbclient-desktop lex_timing -- --nocapture`).
    #[test]
    fn lex_timing_for_5000_lines() {
        let mut text = String::new();
        for i in 0..5000 {
            text.push_str(&format!(
                "SELECT a{i}, 'é{i}', 12.5 FROM \"T{i}\" WHERE x = {i}; -- 註解 {i}\n"
            ));
        }
        let started = std::time::Instant::now();
        let got = lines(&text, &dbsql::POSTGRES);
        let took = started.elapsed();
        println!("lex+group 5000 lines: {took:?}");
        assert_eq!(got.len(), 5001);
        assert!(took < std::time::Duration::from_secs(2), "{took:?}");
    }
}
