//! Find in the grid: which cell next contains the text. Plain functions over [`CellSource`] so
//! the rules are testable without a window; `content/nav.rs` adapts the grid's model to it.
//!
//! The rules (Phase 16): case-insensitive "contains", row-major, a NULL cell never matches,
//! and the search wraps once and then stops (so a single match is found again from itself, and
//! no match is `None`). Only rows already fetched exist for it; the caller says so on screen.

/// The cells a search reads. `text` is `None` for NULL.
pub trait CellSource {
    fn rows(&self) -> usize;
    fn cols(&self) -> usize;
    fn text(&self, r: usize, c: usize) -> Option<String>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    All,
    Column(usize),
}

impl Scope {
    /// The find bar's combo index: 0 is "All", `n` is column `n - 1`.
    pub fn from_index(index: i32) -> Scope {
        match usize::try_from(index) {
            Ok(n) if n > 0 => Scope::Column(n - 1),
            _ => Scope::All,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Forward,
    Backward,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hit {
    pub row: usize,
    pub col: usize,
}

/// The first cell after `from` (before it, going backward) whose text contains `needle`,
/// wrapping past the end once. `from` is the selected cell; without one a forward search starts
/// at the first cell and a backward one at the last. An empty needle finds nothing.
pub fn find(
    src: &dyn CellSource,
    needle: &str,
    scope: Scope,
    from: Option<(usize, usize)>,
    dir: Direction,
) -> Option<Hit> {
    let (rows, cols) = (src.rows(), src.cols());
    if needle.is_empty() || rows == 0 || cols == 0 {
        return None;
    }
    if let Scope::Column(c) = scope
        && c >= cols
    {
        return None;
    }
    let needle = needle.to_lowercase();
    let total = rows * cols;
    let start: i128 = match (from, dir) {
        (Some((r, c)), _) if r < rows && c < cols => (r * cols + c) as i128,
        (_, Direction::Forward) => -1,
        (_, Direction::Backward) => total as i128,
    };
    for k in 1..=total as i128 {
        let lin = match dir {
            Direction::Forward => start + k,
            Direction::Backward => start - k,
        }
        .rem_euclid(total as i128) as usize;
        let (row, col) = (lin / cols, lin % cols);
        if let Scope::Column(c) = scope
            && col != c
        {
            continue;
        }
        if src
            .text(row, col)
            .is_some_and(|t| t.to_lowercase().contains(&needle))
        {
            return Some(Hit { row, col });
        }
    }
    None
}

/// `row 42,000 · name`: the row and the column the hit is in. Rows count from one at the start
/// of the table, so `before` is how many of them come before the first one searched (the rows
/// of the earlier pages).
pub fn result_text(hit: Hit, before: usize, column: &str) -> String {
    format!(
        "row {} · {}",
        crate::content::group_digits(before + hit.row + 1),
        column
    )
}

pub const NOT_FOUND: &str = "not found";

#[cfg(test)]
mod tests {
    use super::*;

    struct Grid(Vec<Vec<Option<&'static str>>>);

    impl CellSource for Grid {
        fn rows(&self) -> usize {
            self.0.len()
        }
        fn cols(&self) -> usize {
            self.0.first().map_or(0, |r| r.len())
        }
        fn text(&self, r: usize, c: usize) -> Option<String> {
            self.0[r][c].map(str::to_owned)
        }
    }

    fn grid() -> Grid {
        Grid(vec![
            vec![Some("alpha"), Some("Beta"), None],
            vec![Some("gamma"), Some("alpha beta"), Some("")],
            vec![None, Some("delta"), Some("ALPHA")],
        ])
    }

    fn hit(row: usize, col: usize) -> Option<Hit> {
        Some(Hit { row, col })
    }

    #[test]
    fn contains_is_case_insensitive_and_row_major() {
        let g = grid();
        assert_eq!(
            find(&g, "ALPHA", Scope::All, None, Direction::Forward),
            hit(0, 0)
        );
        assert_eq!(
            find(&g, "alpha", Scope::All, Some((0, 0)), Direction::Forward),
            hit(1, 1)
        );
        assert_eq!(
            find(&g, "alpha", Scope::All, Some((1, 1)), Direction::Forward),
            hit(2, 2)
        );
        assert_eq!(
            find(&g, "beta", Scope::All, Some((0, 0)), Direction::Forward),
            hit(0, 1),
            "row-major: (0,1) comes before (1,1)"
        );
    }

    #[test]
    fn it_wraps_once_and_then_stops() {
        let g = grid();
        // Past the last match: back to the first.
        assert_eq!(
            find(&g, "alpha", Scope::All, Some((2, 2)), Direction::Forward),
            hit(0, 0)
        );
        // The only match is where we stand: found again after one lap, not skipped.
        assert_eq!(
            find(&g, "delta", Scope::All, Some((2, 1)), Direction::Forward),
            hit(2, 1)
        );
        // Backward from the start wraps to the end.
        assert_eq!(
            find(&g, "alpha", Scope::All, Some((0, 0)), Direction::Backward),
            hit(2, 2)
        );
        assert_eq!(
            find(&g, "alpha", Scope::All, None, Direction::Backward),
            hit(2, 2)
        );
        assert_eq!(
            find(&g, "zzz", Scope::All, Some((1, 1)), Direction::Forward),
            None
        );
    }

    #[test]
    fn null_never_matches_and_the_empty_string_is_not_null() {
        let g = grid();
        // "" is a value; an empty needle is no search at all.
        assert_eq!(find(&g, "", Scope::All, None, Direction::Forward), None);
        let only_null = Grid(vec![vec![None, None]]);
        assert_eq!(
            find(&only_null, "null", Scope::All, None, Direction::Forward),
            None
        );
        assert_eq!(
            find(&only_null, "n", Scope::All, None, Direction::Forward),
            None
        );
    }

    #[test]
    fn a_column_scope_looks_only_in_that_column() {
        let g = grid();
        assert_eq!(
            find(&g, "alpha", Scope::Column(1), None, Direction::Forward),
            hit(1, 1)
        );
        assert_eq!(
            find(
                &g,
                "alpha",
                Scope::Column(1),
                Some((1, 1)),
                Direction::Forward
            ),
            hit(1, 1),
            "the one match in the column, after a lap"
        );
        assert_eq!(
            find(&g, "gamma", Scope::Column(1), None, Direction::Forward),
            None
        );
        assert_eq!(
            find(&g, "alpha", Scope::Column(9), None, Direction::Forward),
            None
        );
    }

    #[test]
    fn an_empty_grid_finds_nothing_and_the_combo_index_maps_to_a_scope() {
        let g = Grid(vec![]);
        assert_eq!(find(&g, "a", Scope::All, None, Direction::Forward), None);
        assert_eq!(Scope::from_index(0), Scope::All);
        assert_eq!(Scope::from_index(-1), Scope::All);
        assert_eq!(Scope::from_index(3), Scope::Column(2));
    }

    #[test]
    fn the_result_text_counts_rows_from_one_with_digit_groups() {
        assert_eq!(
            result_text(
                Hit {
                    row: 41_999,
                    col: 2
                },
                0,
                "name"
            ),
            "row 42,000 · name"
        );
        // A hit on a later page is numbered as the grid numbers that row.
        assert_eq!(result_text(Hit { row: 2, col: 0 }, 50, "id"), "row 53 · id");
    }
}
