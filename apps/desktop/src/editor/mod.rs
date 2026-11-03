//! The Query editor's handle: what the rest of the app may ask of it, and the pure text rules
//! behind those questions.
//!
//! # Spike decision (2026-11-02): **A for the caret, colours dropped from the UI**
//!
//! Evidence, from the 1.18.1 sources:
//!
//! ```text
//! i-slint-compiler-1.18.1/builtin_elements.rs:2298:  out property <int> cursor-position-byte-offset;
//! i-slint-compiler-1.18.1/builtin_elements.rs:2300:  out property <int> anchor-position-byte-offset;
//! i-slint-core-1.18.1/items/text.rs:781:  pub cursor_position_byte_offset: Property<i32>,
//! ```
//!
//! Both are `out` properties of `TextInput` (commented "internal, undocumented, only exposed for
//! tests"), so a `.slint` file can read them. `ui/editor.slint` therefore uses a `TextInput`
//! itself, inside a `ScrollView` copied from `TextEdit`'s base (which does not forward the two
//! properties), and exposes them as `caret` and `anchor`. The caret is a real **byte** offset.
//! This is still Slint's own text widget, so IME (Zhuyin, Cangjie) works as before: nothing here
//! handles keys except the completion popup's Up/Down/Return/Tab/Escape while it is open.
//!
//! Colours are **not** drawn. Both ways to draw them need something that cannot be checked
//! without a display or an input method:
//! * a coloured layer under a `TextInput` whose own text is transparent hides the IME's
//!   pre-edit string (it is drawn in the input's text colour) and, off macOS, the caret too;
//! * a layer positioned per token from a fixed cell width is wrong the moment a CJK character
//!   (two cells wide, not a monospace advance) appears, and the owner writes Chinese in strings
//!   and comments.
//!
//! [`highlight`] keeps the token → colour mapping, the `Theme` has the `editor-*` colours, and
//! both are tested, so the day Slint can colour runs inside a `TextInput` (or the owner accepts
//! the layer's limits) only the drawing is missing. Proposed `limitations.md` entry is in
//! `dev_docs/dbeaver/slint/doc-updates.md`.

pub mod highlight;

use std::ops::Range;

/// What the rest of the app may ask of the editor. **All offsets are characters** (as `dbsql`
/// counts them), never bytes: the byte offsets Slint speaks are converted at the edge
/// ([`UiEditor`]), because a byte offset used as a character offset is wrong from the first `é`.
pub trait EditorHandle {
    fn text(&self) -> String;
    /// Where the caret is: the end of the selection that moves.
    fn caret(&self) -> u32;
    /// `(start, end)`, start ≤ end; equal when nothing is selected.
    fn selection(&self) -> (u32, u32);
    /// `anchor` stays put and `focus` is where the caret goes.
    fn set_selection(&self, anchor: u32, focus: u32);
    /// Replaces the characters `span` with `with` and puts the caret after it.
    fn replace(&self, span: (u32, u32), with: &str);
}

/// Byte offset of character offset `chars`; past the end is the end.
pub fn char_to_byte(text: &str, chars: u32) -> usize {
    text.char_indices()
        .nth(chars as usize)
        .map_or(text.len(), |(byte, _)| byte)
}

/// Character offset of byte offset `byte`; a byte inside a character counts that character
/// as not yet passed, and past the end is the length.
pub fn byte_to_char(text: &str, byte: usize) -> u32 {
    text.char_indices().take_while(|(b, _)| *b < byte).count() as u32
}

/// `text` with the characters `span` replaced by `with`, and the character offset just after
/// the replacement. A span past the end is clamped to it, an inverted one is an insertion at
/// its start.
pub fn splice(text: &str, span: Range<u32>, with: &str) -> (String, u32) {
    let start = char_to_byte(text, span.start);
    let end = char_to_byte(text, span.end.max(span.start));
    let mut out = String::with_capacity(text.len() + with.len());
    out.push_str(&text[..start]);
    out.push_str(with);
    out.push_str(&text[end..]);
    let caret = byte_to_char(text, start) + with.chars().count() as u32;
    (out, caret)
}

/// Accepts a completion: the typed part of the name (`span`, from `dbsql::Completion`) becomes
/// `insert`.
pub fn accept(editor: &dyn EditorHandle, span: Range<u32>, insert: &str) {
    editor.replace((span.start, span.end), insert);
}

/// The editor as `QueryUi` shows it. Reads and writes the globals, so it must be used on the
/// UI thread.
pub struct UiEditor {
    pub ui: slint::Weak<crate::app::AppWindow>,
}

impl UiEditor {
    fn read<T: Default>(&self, f: impl FnOnce(&crate::app::QueryUi) -> T) -> T {
        use slint::ComponentHandle;
        self.ui
            .upgrade()
            .map(|ui| f(&ui.global::<crate::app::QueryUi>()))
            .unwrap_or_default()
    }
}

impl EditorHandle for UiEditor {
    fn text(&self) -> String {
        self.read(|g| g.get_editor_text().to_string())
    }

    fn caret(&self) -> u32 {
        let text = self.text();
        let byte = self.read(|g| g.get_caret_byte()).max(0) as usize;
        byte_to_char(&text, byte)
    }

    fn selection(&self) -> (u32, u32) {
        let text = self.text();
        let (a, f) = self.read(|g| (g.get_anchor_byte(), g.get_caret_byte()));
        let (a, f) = (
            byte_to_char(&text, a.max(0) as usize),
            byte_to_char(&text, f.max(0) as usize),
        );
        (a.min(f), a.max(f))
    }

    fn set_selection(&self, anchor: u32, focus: u32) {
        let text = self.text();
        let (a, f) = (
            char_to_byte(&text, anchor) as i32,
            char_to_byte(&text, focus) as i32,
        );
        self.read(|g| {
            g.set_select_anchor(a);
            g.set_select_focus(f);
            g.set_select_serial(g.get_select_serial().wrapping_add(1));
        });
    }

    fn replace(&self, span: (u32, u32), with: &str) {
        let (text, caret) = splice(&self.text(), span.0..span.1, with);
        self.read(|g| g.set_editor_text(text.as_str().into()));
        // Programmatic text changes do not fire `edited`: tell the buffer ourselves.
        self.read(|g| g.invoke_text_edited(g.get_editor_text()));
        self.set_selection(caret, caret);
    }
}

// ---- Tab / Shift+Tab ----------------------------------------------------------------------------

/// What Tab (or Shift+Tab, `outdent`) does to `text` with the selection `sel` (characters,
/// anchor ≤ focus): the span to replace, what replaces it, and the selection afterwards.
///
/// * Tab with nothing selected inserts spaces up to the next multiple of `width` (or one tab
///   character when `spaces` is off).
/// * With a selection, every line it touches is indented (or outdented): a selection that ends
///   at the very start of a line does not touch that line.
/// * Shift+Tab with nothing selected outdents the caret's line.
///
/// Outdenting removes up to `width` leading spaces, or one leading tab character.
pub struct IndentEdit {
    pub span: (u32, u32),
    pub with: String,
    pub selection: (u32, u32),
}

pub fn indent_edit(
    text: &str,
    sel: (u32, u32),
    outdent: bool,
    width: usize,
    spaces: bool,
) -> IndentEdit {
    let chars: Vec<char> = text.chars().collect();
    let (a, f) = (
        (sel.0 as usize).min(chars.len()),
        (sel.1 as usize).min(chars.len()),
    );
    let width = width.max(1);
    let unit: String = if spaces {
        " ".repeat(width)
    } else {
        "\t".to_owned()
    };

    if !outdent && a == f {
        // The caret's column, counted from the start of its line.
        let line_start = chars[..a]
            .iter()
            .rposition(|c| *c == '\n')
            .map_or(0, |i| i + 1);
        let with = if spaces {
            let column = a - line_start;
            " ".repeat(width - column % width)
        } else {
            "\t".to_owned()
        };
        let end = (a + with.chars().count()) as u32;
        return IndentEdit {
            span: (a as u32, a as u32),
            with,
            selection: (end, end),
        };
    }

    // Whole lines from the one holding `a` to the one holding `f` (not counting a line the
    // selection merely ends at the start of).
    let first = chars[..a]
        .iter()
        .rposition(|c| *c == '\n')
        .map_or(0, |i| i + 1);
    let last_char = if f > a && chars[f - 1] == '\n' {
        f - 1
    } else {
        f
    };
    let end = chars[last_char..]
        .iter()
        .position(|c| *c == '\n')
        .map_or(chars.len(), |i| last_char + i);
    let block: String = chars[first..end].iter().collect();

    let mut out = String::new();
    let (mut delta_first, mut delta_total) = (0i64, 0i64);
    for (n, line) in block.split('\n').enumerate() {
        let new_line = if outdent {
            let lead: usize = if spaces {
                line.chars().take(width).take_while(|c| *c == ' ').count()
            } else if line.starts_with('\t') {
                1
            } else {
                // Spaces off but the line is indented with spaces: still take them away.
                line.chars().take(width).take_while(|c| *c == ' ').count()
            };
            line.chars().skip(lead).collect::<String>()
        } else if line.is_empty() {
            // Blank lines stay blank: trailing whitespace is noise.
            String::new()
        } else {
            format!("{unit}{line}")
        };
        let change = new_line.chars().count() as i64 - line.chars().count() as i64;
        if n == 0 {
            delta_first = change;
        }
        delta_total += change;
        if n > 0 {
            out.push('\n');
        }
        out.push_str(&new_line);
    }
    let shift = |pos: usize, d: i64| (pos as i64 + d).max(first as i64) as u32;
    let selection = if a == f {
        let p = shift(a, delta_first);
        (p, p)
    } else {
        (shift(a, delta_first), shift(f, delta_total))
    };
    IndentEdit {
        span: (first as u32, end as u32),
        with: out,
        selection,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn splice_counts_characters_not_bytes() {
        // `é` is 2 bytes, 😀 is 4: the span 8..10 is "cu", not whatever sits at byte 8.
        let text = "é 😀 -- SELECT cu";
        let start = text.chars().count() as u32 - 2;
        let (out, caret) = splice(text, start..start + 2, "customers");
        assert_eq!(out, "é 😀 -- SELECT customers");
        assert_eq!(caret, text.chars().count() as u32 - 2 + 9);
    }

    #[test]
    fn splice_in_the_middle_of_multibyte_text() {
        let (out, caret) = splice("a😀b é c", 2..3, "XYZ");
        assert_eq!(out, "a😀XYZ é c");
        assert_eq!(caret, 5);
        let (out, caret) = splice("é", 1..1, "😀");
        assert_eq!(out, "é😀");
        assert_eq!(caret, 2);
    }

    #[test]
    fn splice_clamps_and_tolerates_an_inverted_span() {
        assert_eq!(splice("ab", 5..9, "c"), ("abc".into(), 3));
        let (from, to) = (2, 1);
        assert_eq!(splice("ab", from..to, "c"), ("abc".into(), 3));
        assert_eq!(splice("", 0..0, "é"), ("é".into(), 1));
    }

    #[test]
    fn bytes_and_characters_convert_both_ways() {
        let text = "aé😀b";
        assert_eq!(char_to_byte(text, 0), 0);
        assert_eq!(char_to_byte(text, 2), 3);
        assert_eq!(char_to_byte(text, 3), 7);
        assert_eq!(char_to_byte(text, 99), text.len());
        assert_eq!(byte_to_char(text, 3), 2);
        assert_eq!(byte_to_char(text, 7), 3);
        assert_eq!(byte_to_char(text, 99), 4);
        for c in 0..=4 {
            assert_eq!(byte_to_char(text, char_to_byte(text, c)), c);
        }
    }

    /// An editor that is only text and a caret, to exercise [`accept`] through the trait.
    struct Fake(RefCell<(String, u32)>);

    impl EditorHandle for Fake {
        fn text(&self) -> String {
            self.0.borrow().0.clone()
        }
        fn caret(&self) -> u32 {
            self.0.borrow().1
        }
        fn selection(&self) -> (u32, u32) {
            (self.caret(), self.caret())
        }
        fn set_selection(&self, _anchor: u32, focus: u32) {
            self.0.borrow_mut().1 = focus;
        }
        fn replace(&self, span: (u32, u32), with: &str) {
            let (text, caret) = splice(&self.text(), span.0..span.1, with);
            *self.0.borrow_mut() = (text, caret);
        }
    }

    #[test]
    fn accepting_a_completion_replaces_the_typed_name_after_multibyte_text() {
        let text = "SELECT 'é😀' FROM ord";
        let caret = text.chars().count() as u32;
        let question = dbsql::complete(text, caret, &dbsql::SQLITE);
        assert_eq!(question.prefix, "ord");
        let editor = Fake(RefCell::new((text.into(), caret)));
        accept(&editor, question.span.clone(), "\"Order Lines\"");
        assert_eq!(editor.text(), "SELECT 'é😀' FROM \"Order Lines\"");
        assert_eq!(editor.caret(), editor.text().chars().count() as u32);
    }

    fn apply(text: &str, e: &IndentEdit) -> String {
        let chars: Vec<char> = text.chars().collect();
        let mut out: String = chars[..e.span.0 as usize].iter().collect();
        out.push_str(&e.with);
        out.extend(&chars[e.span.1 as usize..]);
        out
    }

    #[test]
    fn tab_at_a_caret_goes_to_the_next_tab_stop() {
        let e = indent_edit("ab", (2, 2), false, 4, true);
        assert_eq!(apply("ab", &e), "ab  ");
        assert_eq!(e.selection, (4, 4));
        let e = indent_edit("abcd", (4, 4), false, 4, true);
        assert_eq!(apply("abcd", &e), "abcd    ", "on a stop: a full width");
        let e = indent_edit("x\nab", (4, 4), false, 8, true);
        assert_eq!(
            apply("x\nab", &e),
            "x\nab      ",
            "columns count from the line start"
        );
        let e = indent_edit("ab", (2, 2), false, 4, false);
        assert_eq!(apply("ab", &e), "ab\t", "spaces off: a tab character");
    }

    #[test]
    fn a_selection_indents_every_line_it_touches() {
        let text = "select\n  a,\n\n  b\nfrom t";
        // From inside line 1 to inside line 4 ("  b").
        let e = indent_edit(text, (3, 16), false, 4, true);
        assert_eq!(apply(text, &e), "    select\n      a,\n\n      b\nfrom t");
        assert_eq!(e.selection, (7, 16 + 4 * 3), "blank lines gain nothing");
    }

    #[test]
    fn a_selection_ending_at_a_line_start_leaves_that_line_alone() {
        let text = "a\nb\nc";
        let e = indent_edit(text, (0, 4), false, 2, true);
        assert_eq!(apply(text, &e), "  a\n  b\nc");
    }

    #[test]
    fn shift_tab_outdents_by_up_to_a_width_or_one_tab() {
        let e = indent_edit("      x", (7, 7), true, 4, true);
        assert_eq!(apply("      x", &e), "  x");
        assert_eq!(e.selection, (3, 3));
        let e = indent_edit(" x", (2, 2), true, 4, true);
        assert_eq!(apply(" x", &e), "x", "less than a width: what is there");
        let e = indent_edit("\tx", (2, 2), true, 4, false);
        assert_eq!(apply("\tx", &e), "x");
        let e = indent_edit("x", (1, 1), true, 4, true);
        assert_eq!(apply("x", &e), "x", "nothing to remove");
    }
}
