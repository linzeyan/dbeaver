//! QuickOpen's items and their ranking, as plain data.
//!
//! The rule is `GoTo.swift`'s (`apps/macos/Sources/DbClient/GoTo.swift`), which copies
//! `dbcatalog::rank`'s: keep what contains the text, prefix matches first, then the kind
//! (relation → connection → favorite), then the connection's name (the front tab's rows carry
//! none and so come first), then the qualified name. There is no `pub fn rank` in
//! `crates/catalog` to call — its `rank` is a private helper over completion suggestions — so
//! this is a port, not a second matcher invented here.

/// What selecting a row does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemKind {
    /// Open a relation, in whichever tab holds it.
    Relation,
    /// Switch to another tab.
    Connection,
    /// Insert the statement into the active query buffer.
    Favorite,
}

impl ItemKind {
    fn order(self) -> u8 {
        match self {
            ItemKind::Relation => 0,
            ItemKind::Connection => 1,
            ItemKind::Favorite => 2,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub kind: ItemKind,
    /// The tab the row is in (a connection row: the tab it switches to). `None` for a favorite.
    pub tab: Option<u64>,
    pub schema: String,
    pub name: String,
    /// The statement of a favorite; the favorite's id is in `id`.
    pub sql: String,
    pub id: String,
    /// The tab's title; empty for the front tab and for favorites.
    pub connection: String,
    /// The driver scheme, empty for favorites.
    pub scheme: String,
    /// The relation's kind word, for the Content tab's open call.
    pub relation_kind: Option<dbconn::RelationKind>,
}

impl Item {
    pub fn qualified(&self) -> String {
        if self.schema.is_empty() {
            self.name.clone()
        } else {
            format!("{}.{}", self.schema, self.name)
        }
    }
}

fn split(needle: &str) -> (&str, &str) {
    match needle.rfind('.') {
        Some(i) => (&needle[..i], &needle[i + 1..]),
        None => ("", needle),
    }
}

fn precedes(a: &Item, b: &Item) -> std::cmp::Ordering {
    a.kind
        .order()
        .cmp(&b.kind.order())
        .then_with(|| a.connection.cmp(&b.connection))
        .then_with(|| a.qualified().cmp(&b.qualified()))
}

/// The items `needle` names, best first. An empty needle is everything, in tie-break order.
pub fn ranked(items: &[Item], needle: &str) -> Vec<Item> {
    let text = needle.trim().to_lowercase();
    let mut out: Vec<Item> = Vec::new();
    if text.is_empty() {
        out.extend(items.iter().cloned());
        out.sort_by(precedes);
        return out;
    }
    let (schema, name) = split(&text);
    out.extend(
        items
            .iter()
            .filter(|i| {
                (name.is_empty() || i.name.to_lowercase().contains(name))
                    && (schema.is_empty() || i.schema.to_lowercase().contains(schema))
            })
            .cloned(),
    );
    out.sort_by(|a, b| {
        let first = a.name.to_lowercase().starts_with(name);
        let second = b.name.to_lowercase().starts_with(name);
        second.cmp(&first).then_with(|| precedes(a, b))
    });
    out
}

/// The character range of the item's name that `needle` matched, for the highlight.
pub fn matched(name: &str, needle: &str) -> Option<(usize, usize)> {
    let text = needle.trim().to_lowercase();
    let (_, part) = split(&text);
    if part.is_empty() {
        return None;
    }
    let lower = name.to_lowercase();
    // Lowercasing can change byte lengths; only trust the position when the char counts agree.
    if lower.chars().count() != name.chars().count() {
        return None;
    }
    let byte = lower.find(part)?;
    let start = lower[..byte].chars().count();
    Some((start, start + part.chars().count()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rel(tab: u64, connection: &str, schema: &str, name: &str) -> Item {
        Item {
            kind: ItemKind::Relation,
            tab: Some(tab),
            schema: schema.into(),
            name: name.into(),
            sql: String::new(),
            id: String::new(),
            connection: connection.into(),
            scheme: "sqlite".into(),
            relation_kind: None,
        }
    }

    fn conn(tab: u64, name: &str) -> Item {
        Item {
            kind: ItemKind::Connection,
            name: name.into(),
            connection: name.into(),
            ..rel(tab, name, "", name)
        }
    }

    fn fav(name: &str) -> Item {
        Item {
            kind: ItemKind::Favorite,
            tab: None,
            schema: String::new(),
            name: name.into(),
            sql: "select 1".into(),
            id: name.into(),
            connection: String::new(),
            scheme: String::new(),
            relation_kind: None,
        }
    }

    fn names(items: &[Item]) -> Vec<String> {
        items.iter().map(Item::qualified).collect()
    }

    #[test]
    fn a_prefix_beats_a_containing_match() {
        let items = [
            rel(1, "", "main", "customer_orders"),
            rel(1, "", "main", "orders_old"),
        ];
        assert_eq!(
            names(&ranked(&items, "orders")),
            ["main.orders_old", "main.customer_orders"]
        );
    }

    #[test]
    fn text_that_is_not_contained_is_dropped() {
        let items = [rel(1, "", "main", "users"), rel(1, "", "main", "orders")];
        assert_eq!(names(&ranked(&items, "ord")), ["main.orders"]);
    }

    #[test]
    fn kind_order_is_relation_then_connection_then_favorite() {
        let items = [
            fav("orders"),
            conn(2, "orders"),
            rel(1, "", "main", "orders"),
        ];
        let kinds: Vec<_> = ranked(&items, "orders").iter().map(|i| i.kind).collect();
        assert_eq!(
            kinds,
            [ItemKind::Relation, ItemKind::Connection, ItemKind::Favorite]
        );
    }

    #[test]
    fn the_front_tab_comes_first_among_equals() {
        let items = [
            rel(2, "prod", "public", "orders"),
            rel(3, "analytics", "public", "orders"),
            rel(1, "", "public", "orders"),
        ];
        let tabs: Vec<_> = ranked(&items, "orders").iter().map(|i| i.tab).collect();
        assert_eq!(tabs, [Some(1), Some(3), Some(2)]);
    }

    #[test]
    fn a_prefix_in_another_tab_still_beats_a_contain_in_the_front_tab() {
        let items = [
            rel(1, "", "main", "old_orders"),
            rel(2, "prod", "public", "orders"),
        ];
        assert_eq!(ranked(&items, "orders")[0].tab, Some(2));
    }

    #[test]
    fn an_empty_needle_lists_everything_in_order() {
        let items = [fav("f"), rel(2, "b", "s", "z"), rel(1, "", "s", "a")];
        assert_eq!(names(&ranked(&items, "  ")), ["s.a", "s.z", "f"]);
    }

    #[test]
    fn a_dot_splits_schema_from_name() {
        let items = [rel(1, "", "sales", "orders"), rel(1, "", "hr", "orders")];
        assert_eq!(names(&ranked(&items, "sales.")), ["sales.orders"]);
        assert_eq!(names(&ranked(&items, "hr.ord")), ["hr.orders"]);
    }

    #[test]
    fn matching_ignores_case_and_reports_the_range() {
        let items = [rel(1, "", "main", "Orders")];
        assert_eq!(ranked(&items, "ORD").len(), 1);
        assert_eq!(matched("Customer_Orders", "orders"), Some((9, 15)));
        assert_eq!(matched("x", ""), None);
        assert_eq!(matched("x", "y"), None);
    }
}
