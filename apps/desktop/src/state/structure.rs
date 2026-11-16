//! The Structure tab as plain data: what each section holds while it loads, and the text of its
//! rows once it has. No Slint types; `structure.rs` loads, `structure.slint` draws.

use dbconn::{
    ColumnInfo, Computed, ConstraintInfo, ConstraintKind, IndexInfo, InfoField, RelationshipInfo,
    RoutineInfo, RoutineKind, SequenceInfo, TriggerInfo,
};

/// What `SequenceInfo::last_value == None` means, said without claiming either cause.
pub const LAST_VALUE_UNKNOWN: &str = "not taken from yet, or not readable by this login";
/// Shown in an empty table section.
pub const NONE: &str = "none";
pub const LOADING: &str = "Loading…";

/// One section's answer: not here yet, here, or refused.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Loaded<T> {
    #[default]
    Loading,
    Ready(T),
    Failed(String),
}

impl<T> Loaded<T> {
    pub fn from_result(r: Result<T, String>) -> Self {
        match r {
            Ok(v) => Loaded::Ready(v),
            Err(e) => Loaded::Failed(e),
        }
    }
}

/// Everything the Structure tab knows about one relation. Each field fills in as the loader
/// gets to it.
#[derive(Debug, Clone, Default)]
pub struct RelationData {
    pub info: Loaded<Vec<InfoField>>,
    pub columns: Loaded<Vec<ColumnInfo>>,
    pub indexes: Loaded<Vec<IndexInfo>>,
    pub foreign_keys: Loaded<Vec<RelationshipInfo>>,
    pub referenced_by: Loaded<Vec<RelationshipInfo>>,
    pub constraints: Loaded<Vec<ConstraintInfo>>,
    pub triggers: Loaded<Vec<TriggerInfo>>,
    pub definition: Loaded<Option<String>>,
    pub ddl: Loaded<String>,
}

#[derive(Debug, Clone, Default)]
pub struct RoutineData {
    /// The listing entry for the selected id, if the schema still has it.
    pub info: Loaded<Option<RoutineInfo>>,
    pub source: Loaded<Option<String>>,
}

#[derive(Debug, Clone, Default)]
pub struct SequenceData {
    pub info: Loaded<Option<SequenceInfo>>,
}

/// What is loaded (or loading) for the selected object.
#[derive(Debug, Clone)]
pub enum Data {
    Relation(RelationData),
    Routine(RoutineData),
    Sequence(SequenceData),
}

/// One block of the pane. A table (`headers` + `rows`) or a text block (`text`); `message`
/// stands in for whichever is not available yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SectionView {
    /// Stable key for callbacks: "columns", "indexes", "ddl", …
    pub id: &'static str,
    pub title: String,
    pub headers: Vec<String>,
    pub rows: Vec<Vec<String>>,
    /// Monospace, read-only text (view definition, DDL, routine source).
    pub text: Option<String>,
    /// "Loading…", an error, or "none"; empty when the table or text is there.
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct View {
    pub heading: String,
    /// Under the heading: the routine's kind / returns / language line, a relation's kind.
    pub subheading: String,
    pub sections: Vec<SectionView>,
}

fn strs(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

fn table<T>(
    id: &'static str,
    title: &str,
    headers: &[&str],
    data: &Loaded<Vec<T>>,
    row: impl Fn(&T) -> Vec<String>,
) -> SectionView {
    let (rows, message) = match data {
        Loaded::Loading => (Vec::new(), LOADING.to_string()),
        Loaded::Failed(e) => (Vec::new(), e.clone()),
        Loaded::Ready(items) if items.is_empty() => (Vec::new(), NONE.to_string()),
        Loaded::Ready(items) => (items.iter().map(row).collect(), String::new()),
    };
    SectionView {
        id,
        title: title.to_string(),
        headers: strs(headers),
        rows,
        text: None,
        message,
    }
}

fn text_block(id: &'static str, title: &str, text: Option<String>, message: &str) -> SectionView {
    SectionView {
        id,
        title: title.to_string(),
        headers: Vec::new(),
        rows: Vec::new(),
        text,
        message: message.to_string(),
    }
}

/// Info fields with a repeated label dropped (the first wins) and rows that say nothing left
/// out. The second list is the labels that were dropped as repeats, for the caller to log: the
/// Swift app used the label as the row id, so two of the same would have been one row.
pub fn clean_info(fields: &[InfoField]) -> (Vec<InfoField>, Vec<String>) {
    let mut seen = std::collections::HashSet::new();
    let mut kept = Vec::new();
    let mut duplicates = Vec::new();
    for f in fields {
        if !seen.insert(f.label.clone()) {
            duplicates.push(f.label.clone());
            continue;
        }
        // A value the database did not give is the whole row omitted, not a dash.
        if f.value.trim().is_empty() {
            continue;
        }
        kept.push(f.clone());
    }
    (kept, duplicates)
}

pub fn column_row(c: &ColumnInfo) -> Vec<String> {
    let mut default = c.default_value.clone().unwrap_or_default();
    match c.computed {
        Some(Computed::Stored) => default = join_nonempty(&[&default, "(generated, stored)"]),
        Some(Computed::Virtual) => default = join_nonempty(&[&default, "(generated, virtual)"]),
        None => {}
    }
    vec![
        if c.is_primary_key { "PK" } else { "" }.to_string(),
        c.name.clone(),
        c.data_type.clone(),
        if c.nullable { "yes" } else { "no" }.to_string(),
        default,
    ]
}

fn join_nonempty(parts: &[&str]) -> String {
    parts
        .iter()
        .filter(|p| !p.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn index_row(i: &IndexInfo) -> Vec<String> {
    vec![
        i.name.clone(),
        i.columns.join(", "),
        if i.is_primary {
            "primary"
        } else if i.is_unique {
            "unique"
        } else {
            ""
        }
        .to_string(),
        i.method.clone(),
        i.predicate.clone().unwrap_or_default(),
    ]
}

pub fn relationship_row(r: &RelationshipInfo) -> Vec<String> {
    vec![
        r.name.clone(),
        r.local_columns.join(", "),
        format!(
            "{}.{} ({})",
            r.other_schema,
            r.other_table,
            r.other_columns.join(", ")
        ),
        r.on_update.clone(),
        r.on_delete.clone(),
    ]
}

/// CHECK and UNIQUE only; the other kinds are not a section of this tab.
pub fn constraint_rows(all: &[ConstraintInfo]) -> Vec<ConstraintInfo> {
    all.iter()
        .filter(|c| matches!(c.kind, ConstraintKind::Check | ConstraintKind::Unique))
        .cloned()
        .collect()
}

pub fn constraint_row(c: &ConstraintInfo) -> Vec<String> {
    vec![
        c.name.clone(),
        match c.kind {
            ConstraintKind::Check => "CHECK",
            ConstraintKind::Unique => "UNIQUE",
            ConstraintKind::Exclude => "EXCLUDE",
            ConstraintKind::Other => "",
        }
        .to_string(),
        c.definition.clone(),
    ]
}

pub fn trigger_row(t: &TriggerInfo) -> Vec<String> {
    vec![
        t.name.clone(),
        t.timing.clone().unwrap_or_default(),
        t.events.join(", "),
        t.level.clone().unwrap_or_default(),
        t.function.clone().unwrap_or_default(),
        if t.enabled { "yes" } else { "disabled" }.to_string(),
    ]
}

/// The sections for a relation, in the product's order. `has_dialect` is `conn.dialect().is_some()`.
pub fn relation_view(name: &str, kind: &str, data: &RelationData, has_dialect: bool) -> View {
    let mut sections = Vec::new();

    // Info: only when there is something to say, so not while loading, and not when failed.
    if let Loaded::Ready(fields) = &data.info {
        let (kept, _) = clean_info(fields);
        if !kept.is_empty() {
            sections.push(SectionView {
                id: "info",
                title: "Info".into(),
                headers: Vec::new(),
                rows: kept.into_iter().map(|f| vec![f.label, f.value]).collect(),
                text: None,
                message: String::new(),
            });
        }
    }
    sections.push(table(
        "columns",
        "Columns",
        &["", "Name", "Type", "Nullable", "Default"],
        &data.columns,
        column_row,
    ));
    sections.push(table(
        "indexes",
        "Indexes",
        &["Name", "Columns", "Unique", "Method", "Where"],
        &data.indexes,
        index_row,
    ));
    sections.push(table(
        "foreign_keys",
        "Foreign Keys",
        &["Name", "Columns", "References", "On update", "On delete"],
        &data.foreign_keys,
        relationship_row,
    ));
    sections.push(table(
        "referenced_by",
        "Referenced By",
        &["Name", "Columns", "Referenced by", "On update", "On delete"],
        &data.referenced_by,
        relationship_row,
    ));
    let constraints = match &data.constraints {
        Loaded::Ready(all) => Loaded::Ready(constraint_rows(all)),
        Loaded::Loading => Loaded::Loading,
        Loaded::Failed(e) => Loaded::Failed(e.clone()),
    };
    sections.push(table(
        "constraints",
        "Constraints",
        &["Name", "Kind", "Definition"],
        &constraints,
        constraint_row,
    ));
    sections.push(table(
        "triggers",
        "Triggers",
        &["Name", "Timing", "Events", "Level", "Function", "Enabled"],
        &data.triggers,
        trigger_row,
    ));
    // Definition: a view's text. Not a section for a table, or while it is on its way.
    if let Loaded::Ready(Some(text)) = &data.definition {
        sections.push(text_block(
            "definition",
            "Definition",
            Some(text.clone()),
            "",
        ));
    }
    if has_dialect {
        sections.push(match &data.ddl {
            Loaded::Loading => text_block("ddl", "DDL", None, LOADING),
            Loaded::Failed(e) => text_block("ddl", "DDL", None, e),
            Loaded::Ready(t) => text_block("ddl", "DDL", Some(t.clone()), ""),
        });
    }
    View {
        heading: name.to_string(),
        subheading: kind.to_string(),
        sections,
    }
}

fn fact(label: &str, value: String) -> Vec<String> {
    vec![label.to_string(), value]
}

fn facts_section(id: &'static str, title: &str, rows: Vec<Vec<String>>) -> SectionView {
    SectionView {
        id,
        title: title.to_string(),
        headers: Vec::new(),
        rows,
        text: None,
        message: String::new(),
    }
}

/// A routine's signature, then what the database said about it, then its source.
pub fn routine_view(fallback_id: &str, data: &RoutineData) -> View {
    let info = match &data.info {
        Loaded::Ready(Some(i)) => Some(i),
        _ => None,
    };
    let heading = match info {
        Some(i) => format!("{}({})", i.name, i.arguments),
        None => fallback_id.to_string(),
    };
    let mut sections = Vec::new();
    match &data.info {
        Loaded::Loading => sections.push(text_block("routine", "Routine", None, LOADING)),
        Loaded::Failed(e) => sections.push(text_block("routine", "Routine", None, e)),
        Loaded::Ready(None) => sections.push(text_block(
            "routine",
            "Routine",
            None,
            "not in the schema any more",
        )),
        Loaded::Ready(Some(i)) => {
            let mut rows = vec![fact(
                "Kind",
                match i.kind {
                    RoutineKind::Function => "function",
                    RoutineKind::Procedure => "procedure",
                }
                .to_string(),
            )];
            if let Some(r) = i.returns.as_deref().filter(|r| !r.trim().is_empty()) {
                rows.push(fact("Returns", r.to_string()));
            }
            if let Some(l) = i.language.as_deref().filter(|l| !l.trim().is_empty()) {
                rows.push(fact("Language", l.to_string()));
            }
            sections.push(facts_section("routine", "Routine", rows));
        }
    }
    sections.push(match &data.source {
        Loaded::Loading => text_block("source", "Source", None, LOADING),
        Loaded::Failed(e) => text_block("source", "Source", None, e),
        Loaded::Ready(None) => text_block(
            "source",
            "Source",
            None,
            "the database has no source for this",
        ),
        Loaded::Ready(Some(t)) => text_block("source", "Source", Some(t.clone()), ""),
    });
    View {
        heading,
        subheading: String::new(),
        sections,
    }
}

/// The six facts of a sequence.
pub fn sequence_rows(s: &SequenceInfo) -> Vec<Vec<String>> {
    let mut rows = vec![
        fact(
            "Last value",
            s.last_value
                .clone()
                .filter(|v| !v.trim().is_empty())
                .unwrap_or_else(|| LAST_VALUE_UNKNOWN.to_string()),
        ),
        fact("Increment", s.increment.clone()),
        fact("Minimum", s.min_value.clone()),
        fact("Maximum", s.max_value.clone()),
        fact("Cycles", if s.cycles { "yes" } else { "no" }.to_string()),
    ];
    // The sixth fact is one some engines do not have.
    if let Some(c) = s.cache.as_deref().filter(|c| !c.trim().is_empty()) {
        rows.push(fact("Cache", c.to_string()));
    }
    rows
}

pub fn sequence_view(fallback: &str, data: &SequenceData) -> View {
    let (heading, section) = match &data.info {
        Loaded::Loading => (
            fallback.to_string(),
            text_block("sequence", "Sequence", None, LOADING),
        ),
        Loaded::Failed(e) => (
            fallback.to_string(),
            text_block("sequence", "Sequence", None, e),
        ),
        Loaded::Ready(None) => (
            fallback.to_string(),
            text_block("sequence", "Sequence", None, "not in the schema any more"),
        ),
        Loaded::Ready(Some(s)) => (
            s.name.clone(),
            facts_section("sequence", "Sequence", sequence_rows(s)),
        ),
    };
    View {
        heading,
        subheading: "sequence".into(),
        sections: vec![section],
    }
}

pub fn view_of(data: &Data, heading: &str, kind: &str, has_dialect: bool) -> View {
    match data {
        Data::Relation(d) => relation_view(heading, kind, d, has_dialect),
        Data::Routine(d) => routine_view(heading, d),
        Data::Sequence(d) => sequence_view(heading, d),
    }
}

/// The row selected in each selectable section. Kept in state so Phase 14's context menus
/// can ask which row they were opened on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Selection {
    pub column: Option<usize>,
    pub index: Option<usize>,
    pub constraint: Option<usize>,
    pub foreign_key: Option<usize>,
}

impl Selection {
    /// A click on row `row` of section `id`. Only Columns, Indexes, Constraints and Foreign Keys
    /// keep a selection (the four tables that have a menu); a row
    /// past the end (a click that raced a reload) selects nothing.
    pub fn click(&mut self, id: &str, row: usize, rows: usize) {
        let value = (row < rows).then_some(row);
        match id {
            "columns" => self.column = value,
            "indexes" => self.index = value,
            "constraints" => self.constraint = value,
            "foreign_keys" => self.foreign_key = value,
            _ => {}
        }
    }

    pub fn of(&self, id: &str) -> Option<usize> {
        match id {
            "columns" => self.column,
            "indexes" => self.index,
            "constraints" => self.constraint,
            "foreign_keys" => self.foreign_key,
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(l: &str, v: &str) -> InfoField {
        InfoField {
            label: l.into(),
            value: v.into(),
        }
    }

    fn ids(v: &View) -> Vec<&'static str> {
        v.sections.iter().map(|s| s.id).collect()
    }

    fn seq(last: Option<&str>) -> SequenceInfo {
        SequenceInfo {
            schema: "public".into(),
            name: "s".into(),
            last_value: last.map(str::to_owned),
            increment: "1".into(),
            min_value: "1".into(),
            max_value: "9".into(),
            cycles: false,
            cache: Some("1".into()),
        }
    }

    #[test]
    fn info_is_hidden_while_loading_and_when_empty() {
        let mut d = RelationData::default();
        assert!(!ids(&relation_view("t", "table", &d, false)).contains(&"info"));
        d.info = Loaded::Ready(Vec::new());
        assert!(!ids(&relation_view("t", "table", &d, false)).contains(&"info"));
        d.info = Loaded::Ready(vec![field("Owner", "me")]);
        let v = relation_view("t", "table", &d, false);
        assert_eq!(ids(&v)[0], "info");
        assert_eq!(v.sections[0].rows, vec![vec!["Owner", "me"]]);
    }

    #[test]
    fn a_row_with_no_value_is_omitted_not_dashed() {
        let (kept, dups) = clean_info(&[field("Engine", ""), field("Owner", "me")]);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].label, "Owner");
        assert!(dups.is_empty());
    }

    #[test]
    fn duplicate_info_labels_keep_the_first() {
        let (kept, dups) = clean_info(&[field("Size", "1 MB"), field("Size", "2 MB")]);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].value, "1 MB");
        assert_eq!(dups, vec!["Size"]);
    }

    #[test]
    fn ddl_is_hidden_without_a_dialect() {
        let d = RelationData::default();
        assert!(!ids(&relation_view("t", "table", &d, false)).contains(&"ddl"));
        assert_eq!(
            *ids(&relation_view("t", "table", &d, true)).last().unwrap(),
            "ddl"
        );
    }

    #[test]
    fn sections_come_in_the_product_order() {
        let d = RelationData {
            info: Loaded::Ready(vec![field("a", "b")]),
            definition: Loaded::Ready(Some("SELECT 1".into())),
            ..RelationData::default()
        };
        assert_eq!(
            ids(&relation_view("v", "view", &d, true)),
            [
                "info",
                "columns",
                "indexes",
                "foreign_keys",
                "referenced_by",
                "constraints",
                "triggers",
                "definition",
                "ddl"
            ]
        );
    }

    #[test]
    fn empty_sections_say_none_and_loading_ones_say_so() {
        let mut d = RelationData::default();
        let v = relation_view("t", "table", &d, false);
        assert_eq!(v.sections[0].message, LOADING);
        d.columns = Loaded::Ready(Vec::new());
        d.indexes = Loaded::Failed("boom".into());
        let v = relation_view("t", "table", &d, false);
        assert_eq!(v.sections[0].message, NONE);
        assert_eq!(v.sections[1].message, "boom");
    }

    #[test]
    fn sequence_empty_last_value_reads_as_the_sentence() {
        let rows = sequence_rows(&seq(None));
        assert_eq!(rows[0], vec!["Last value", LAST_VALUE_UNKNOWN]);
        assert_eq!(rows.len(), 6);
        let rows = sequence_rows(&seq(Some("42")));
        assert_eq!(rows[0], vec!["Last value", "42"]);
    }

    #[test]
    fn routine_omits_what_the_database_did_not_say() {
        let info = RoutineInfo {
            schema: "s".into(),
            name: "f".into(),
            kind: RoutineKind::Procedure,
            id: "f".into(),
            arguments: "a int".into(),
            returns: None,
            language: Some("sql".into()),
        };
        let v = routine_view(
            "f",
            &RoutineData {
                info: Loaded::Ready(Some(info)),
                source: Loaded::Ready(Some("BEGIN END".into())),
            },
        );
        assert_eq!(v.heading, "f(a int)");
        let labels: Vec<&str> = v.sections[0].rows.iter().map(|r| r[0].as_str()).collect();
        assert_eq!(labels, ["Kind", "Language"]);
        assert_eq!(v.sections[1].text.as_deref(), Some("BEGIN END"));
    }

    #[test]
    fn primary_key_columns_carry_the_pk_badge() {
        let c = ColumnInfo {
            name: "id".into(),
            data_type: "integer".into(),
            nullable: false,
            position: 1,
            is_primary_key: true,
            default_value: None,
            computed: None,
        };
        let row = column_row(&c);
        assert_eq!(row[0], "PK");
        assert_eq!(row[3], "no");
    }

    #[test]
    fn selection_is_kept_only_for_the_four_menu_tables() {
        let mut s = Selection::default();
        s.click("columns", 1, 3);
        s.click("indexes", 0, 1);
        s.click("triggers", 0, 1);
        s.click("constraints", 2, 3);
        s.click("foreign_keys", 0, 1);
        assert_eq!((s.column, s.index), (Some(1), Some(0)));
        assert_eq!((s.constraint, s.foreign_key), (Some(2), Some(0)));
        s.click("columns", 5, 3);
        assert_eq!(s.column, None);
        assert_eq!(s.of("triggers"), None);
    }
}
