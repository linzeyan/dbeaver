//! Back / Forward between the relations a tab has visited.
//!
//! A stack with a cursor, as a browser has: visiting something new while the cursor is not at
//! the end drops the entries ahead of it. Each entry carries the view state worth coming back
//! to — the filter, the order and the selected cell. Not the scroll position or the page:
//! fetching to a deep page again is not what Back is for.
//!
//! Generic over the state so the stack rules are tested without the grid.

use dbedit::FilterOp;

/// The most entries kept; the oldest go first.
pub const CAP: usize = 100;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NavEntry<S> {
    pub schema: String,
    pub name: String,
    pub state: S,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NavHistory<S> {
    entries: Vec<NavEntry<S>>,
    cursor: usize,
}

impl<S> Default for NavHistory<S> {
    fn default() -> Self {
        NavHistory {
            entries: Vec::new(),
            cursor: 0,
        }
    }
}

impl<S> NavHistory<S> {
    pub fn current(&self) -> Option<&NavEntry<S>> {
        self.entries.get(self.cursor)
    }

    pub fn is_current(&self, schema: &str, name: &str) -> bool {
        self.current()
            .is_some_and(|e| e.schema == schema && e.name == name)
    }

    /// Records a visit. A visit to the relation already shown is not a new entry (selecting it
    /// again changes nothing); anything else drops the forward entries and is pushed.
    /// Returns whether an entry was pushed.
    pub fn visit(&mut self, schema: &str, name: &str, state: S) -> bool {
        if self.is_current(schema, name) {
            return false;
        }
        self.visit_always(schema, name, state);
        true
    }

    /// As [`visit`](Self::visit) but pushes even when the relation is the current one: a
    /// foreign key that points back into the same table is a different view of it.
    pub fn visit_always(&mut self, schema: &str, name: &str, state: S) {
        if !self.entries.is_empty() {
            self.entries.truncate(self.cursor + 1);
        }
        self.entries.push(NavEntry {
            schema: schema.to_owned(),
            name: name.to_owned(),
            state,
        });
        if self.entries.len() > CAP {
            self.entries.remove(0);
        }
        self.cursor = self.entries.len() - 1;
    }

    /// Replaces what the current entry will restore: called before leaving it.
    pub fn save(&mut self, state: S) {
        if let Some(e) = self.entries.get_mut(self.cursor) {
            e.state = state;
        }
    }

    pub fn can_back(&self) -> bool {
        self.cursor > 0
    }

    pub fn can_forward(&self) -> bool {
        self.cursor + 1 < self.entries.len()
    }

    /// Moves to the previous entry and returns it, or `None` at the start.
    pub fn back(&mut self) -> Option<&NavEntry<S>> {
        if !self.can_back() {
            return None;
        }
        self.cursor -= 1;
        self.current()
    }

    pub fn forward(&mut self) -> Option<&NavEntry<S>> {
        if !self.can_forward() {
            return None;
        }
        self.cursor += 1;
        self.current()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.cursor = 0;
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }
}

/// One filter rule spelt by column name, so that it survives the column list being fetched
/// again and can be written before that list is known (a foreign-key jump).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedRule {
    pub column: String,
    pub op: FilterOp,
    pub value: String,
    pub second: String,
}

/// What an entry restores: filter rules or the Custom text, the order, the selected cell.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ViewState {
    pub rules: Vec<NamedRule>,
    pub custom: String,
    /// Column and whether descending.
    pub sort: Option<(String, bool)>,
    pub selected: Option<(usize, usize)>,
    /// What the navigator calls the relation, so that selecting it again is a faithful select.
    pub kind: Option<dbconn::RelationKind>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(h: &NavHistory<u32>) -> Vec<String> {
        h.entries.iter().map(|e| e.name.clone()).collect()
    }

    #[test]
    fn back_and_forward_walk_the_stack() {
        let mut h = NavHistory::<u32>::default();
        assert!(!h.can_back() && !h.can_forward());
        assert!(h.back().is_none() && h.forward().is_none());
        h.visit("public", "a", 1);
        h.visit("public", "b", 2);
        h.visit("public", "c", 3);
        assert_eq!(h.current().unwrap().name, "c");
        assert!(h.can_back() && !h.can_forward());
        assert_eq!(h.back().unwrap().name, "b");
        assert_eq!(h.back().unwrap().name, "a");
        assert!(h.back().is_none(), "the start stops it");
        assert_eq!(h.current().unwrap().name, "a");
        assert_eq!(h.forward().unwrap().name, "b");
        assert_eq!(h.forward().unwrap().name, "c");
        assert!(h.forward().is_none());
    }

    #[test]
    fn a_new_visit_in_the_middle_drops_the_forward_entries() {
        let mut h = NavHistory::<u32>::default();
        for n in ["a", "b", "c"] {
            h.visit("s", n, 0);
        }
        h.back();
        h.back();
        assert!(h.visit("s", "x", 9));
        assert_eq!(names(&h), ["a", "x"]);
        assert!(!h.can_forward());
        assert_eq!(h.back().unwrap().name, "a");
    }

    #[test]
    fn visiting_the_current_relation_pushes_nothing_unless_forced() {
        let mut h = NavHistory::<u32>::default();
        assert!(h.visit("s", "a", 1));
        assert!(!h.visit("s", "a", 2));
        assert_eq!(h.len(), 1);
        assert_eq!(h.current().unwrap().state, 1, "the state was not replaced");
        // Same name in another schema is another relation.
        assert!(h.visit("t", "a", 3));
        h.visit_always("t", "a", 4);
        assert_eq!(h.len(), 3);
        assert_eq!(h.back().unwrap().state, 3);
    }

    #[test]
    fn the_state_saved_before_leaving_is_what_comes_back() {
        let mut h = NavHistory::<ViewState>::default();
        h.visit("s", "orders", ViewState::default());
        let view = ViewState {
            rules: vec![NamedRule {
                column: "id".into(),
                op: FilterOp::Equals,
                value: "7".into(),
                second: String::new(),
            }],
            custom: String::new(),
            sort: Some(("id".into(), true)),
            selected: Some((3, 1)),
            kind: None,
        };
        h.save(view.clone());
        h.visit("s", "customers", ViewState::default());
        let back = h.back().unwrap();
        assert_eq!(back.name, "orders");
        assert_eq!(back.state, view);
        assert!(h.forward().unwrap().state == ViewState::default());
    }

    #[test]
    fn the_oldest_entries_go_past_the_cap() {
        let mut h = NavHistory::<u32>::default();
        for i in 0..CAP + 5 {
            h.visit("s", &format!("t{i}"), 0);
        }
        assert_eq!(h.len(), CAP);
        assert_eq!(h.current().unwrap().name, format!("t{}", CAP + 4));
        let mut n = 0;
        while h.back().is_some() {
            n += 1;
        }
        assert_eq!(n, CAP - 1);
        assert_eq!(h.current().unwrap().name, "t5");
    }

    #[test]
    fn clear_forgets_everything() {
        let mut h = NavHistory::<u32>::default();
        h.visit("s", "a", 0);
        h.visit("s", "b", 0);
        h.clear();
        assert!(h.current().is_none() && !h.can_back());
        assert!(h.visit("s", "b", 0), "a cleared history starts again");
    }
}
