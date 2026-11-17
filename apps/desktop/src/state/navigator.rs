//! The sidebar tree as plain data: what was loaded, what is expanded, and the rows to draw.
//! No Slint types and no I/O — the loading lives in `crate::navigator`, the drawing in
//! `ui/navigator.slint`.
//!
//! One narrowing function ([`NavigatorState::visible_schemas`]) decides which schemas count,
//! and both [`NavigatorState::rows`] and [`NavigatorState::object_count`] go through it, so the
//! footer can never count something the tree would not draw.

use std::collections::{HashMap, HashSet};

use dbconn::{
    Capabilities, DatabaseInfo, RelationInfo, RelationKind, RoutineInfo, SchemaInfo, SequenceInfo,
};

/// Longest routine label, in characters. The sidebar is a fixed 240 px wide; a signature
/// longer than this loses its middle, because the end (the last arguments) and the start
/// (the name) are the two parts that tell overloads apart.
pub const MAX_LABEL_CHARS: usize = 34;

/// Group nodes have no name of their own; these stand in for it inside a [`NodePath`].
/// Control characters, so no real object can be called either.
const ROUTINES_GROUP: &str = "\u{1}routines";
const SEQUENCES_GROUP: &str = "\u{1}sequences";
const TABLES_GROUP: &str = "\u{1}tables";
const VIEWS_GROUP: &str = "\u{1}views";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeKind {
    Database {
        current: bool,
    },
    Schema,
    Relation(RelationKind),
    /// Tables (and anything that is not a view): open unless the user closed it.
    TableGroup,
    /// Views and materialized views: closed until opened.
    ViewGroup,
    RoutineGroup,
    Routine,
    SequenceGroup,
    Sequence,
}

/// Where a node sits. Which fields are set says what it is:
/// database only → a database row; schema only → a schema row; schema + name → an object
/// (a routine's `name` is its opaque id, because overloads share a name).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct NodePath {
    pub database: Option<String>,
    pub schema: Option<String>,
    pub name: Option<String>,
}

impl NodePath {
    fn database(name: &str) -> Self {
        NodePath {
            database: Some(name.to_owned()),
            ..Default::default()
        }
    }

    fn schema(database: Option<&str>, schema: &str) -> Self {
        NodePath {
            database: database.map(str::to_owned),
            schema: Some(schema.to_owned()),
            name: None,
        }
    }

    fn object(database: Option<&str>, schema: &str, name: &str) -> Self {
        NodePath {
            name: Some(name.to_owned()),
            ..Self::schema(database, schema)
        }
    }

    /// Which expansion this path toggles, if it names something that can expand.
    fn key(&self) -> Option<ExpandKey> {
        match (&self.database, &self.schema, &self.name) {
            (_, Some(s), None) => Some(ExpandKey::Schema(s.clone())),
            (_, Some(s), Some(n)) if n == ROUTINES_GROUP => Some(ExpandKey::Routines(s.clone())),
            (_, Some(s), Some(n)) if n == SEQUENCES_GROUP => Some(ExpandKey::Sequences(s.clone())),
            (_, Some(s), Some(n)) if n == TABLES_GROUP => Some(ExpandKey::TablesClosed(s.clone())),
            (_, Some(s), Some(n)) if n == VIEWS_GROUP => Some(ExpandKey::Views(s.clone())),
            (Some(d), None, None) => Some(ExpandKey::Database(d.clone())),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum ExpandKey {
    Database(String),
    Schema(String),
    Routines(String),
    Sequences(String),
    /// Present when the user closed the Tables group (it is open by default).
    TablesClosed(String),
    Views(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub kind: NodeKind,
    /// The object's own name (a routine's name without its arguments).
    pub name: String,
    /// What the row says. A routine's is its signature, middle-truncated.
    pub label: String,
    pub depth: u8,
    pub expanded: bool,
    pub path: NodePath,
    /// How many objects a kind group holds (0 on every other row).
    pub count: usize,
}

impl Node {
    /// Whether the row has a disclosure triangle. A database other than the current one
    /// has none: nothing is loaded under it.
    pub fn expandable(&self) -> bool {
        matches!(
            self.kind,
            NodeKind::Database { current: true }
                | NodeKind::Schema
                | NodeKind::TableGroup
                | NodeKind::ViewGroup
                | NodeKind::RoutineGroup
                | NodeKind::SequenceGroup
        )
    }

    /// What selecting this row records on the tab. Databases, schemas and groups are not
    /// objects and record nothing.
    pub fn object(&self) -> Option<SelectedObject> {
        let schema = self.path.schema.clone()?;
        let name = self.path.name.clone()?;
        match self.kind {
            NodeKind::Relation(kind) => Some(SelectedObject::Relation { schema, name, kind }),
            NodeKind::Routine => Some(SelectedObject::Routine {
                schema,
                id: name,
                name: self.name.clone(),
                signature: self.label.clone(),
            }),
            NodeKind::Sequence => Some(SelectedObject::Sequence { schema, name }),
            _ => None,
        }
    }
}

/// The one object a tab has selected in the tree. Phase 08 shows a relation's rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectedObject {
    Relation {
        schema: String,
        name: String,
        kind: RelationKind,
    },
    Routine {
        schema: String,
        /// What the driver finds it by (an oid on PostgreSQL): never shown.
        id: String,
        name: String,
        /// `name(args)`, which tells overloads apart where the name cannot.
        signature: String,
    },
    Sequence {
        schema: String,
        name: String,
    },
}

impl SelectedObject {
    pub fn schema(&self) -> &str {
        match self {
            SelectedObject::Relation { schema, .. }
            | SelectedObject::Routine { schema, .. }
            | SelectedObject::Sequence { schema, .. } => schema,
        }
    }

    /// What a tab calls it. A routine's is its name, not its id: overloads share the name and
    /// are told apart by `signature`, which goes in the subtitle.
    pub fn name(&self) -> &str {
        match self {
            SelectedObject::Relation { name, .. }
            | SelectedObject::Sequence { name, .. }
            | SelectedObject::Routine { name, .. } => name,
        }
    }

    /// The line under the name: `schema @ connection`, led by a routine's signature.
    pub fn scope(&self, connection: &str) -> String {
        match self {
            SelectedObject::Routine { signature, .. } if !signature.is_empty() => {
                format!("{signature} · {} @ {connection}", self.schema())
            }
            _ => format!("{} @ {connection}", self.schema()),
        }
    }
}

/// What a load was started under. A result is applied only if its ticket is still the
/// latest for what it loads: a newer expand of the same schema, a refresh, a reset (new
/// connection) or a closed tab all make it stale.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ticket {
    epoch: u64,
    load: u64,
}

/// The routines, relations and sequences one schema holds.
pub type Loaded = (Vec<RelationInfo>, Vec<RoutineInfo>, Vec<SequenceInfo>);

#[derive(Debug, Clone, Default)]
struct Children {
    relations: Vec<RelationInfo>,
    routines: Vec<RoutineInfo>,
    sequences: Vec<SequenceInfo>,
}

#[derive(Debug, Default)]
pub struct NavigatorState {
    /// The last failure, shown above the tree until the next load starts.
    pub error: Option<String>,
    databases: Option<Vec<DatabaseInfo>>,
    schemas: Vec<SchemaInfo>,
    /// Per-schema children, present once that schema has been loaded.
    children: HashMap<String, Children>,
    expanded: HashSet<ExpandKey>,
    roots_loaded: bool,
    roots_pending: bool,
    /// Bumped by every reset / refresh: tickets of an older epoch are stale.
    epoch: u64,
    /// Latest load number per schema.
    loads: HashMap<String, u64>,
    pending: HashSet<String>,
    /// Latest database switch; a switch result for an older number is dropped.
    redials: u64,
}

impl NavigatorState {
    // ---- loading ---------------------------------------------------------------------

    /// Forgets everything loaded — the connection behind the tree changed. Tickets from before
    /// are stale; the redial counter and epoch only ever go up.
    pub fn reset(&mut self) {
        let epoch = self.epoch + 1;
        let redials = self.redials;
        *self = NavigatorState {
            epoch,
            redials,
            ..Default::default()
        };
    }

    /// Starts a (re)load of the database and schema lists. Anything in flight becomes stale;
    /// what is already shown stays until the answer replaces it.
    pub fn begin_roots(&mut self) -> Ticket {
        self.epoch += 1;
        self.pending.clear();
        self.loads.clear();
        self.error = None;
        self.roots_pending = true;
        Ticket {
            epoch: self.epoch,
            load: 0,
        }
    }

    /// Applies the database and schema lists if `ticket` is still the latest. Returns whether
    /// it was applied.
    pub fn finish_roots(
        &mut self,
        ticket: Ticket,
        dbs: Option<Vec<DatabaseInfo>>,
        schemas: Vec<SchemaInfo>,
    ) -> bool {
        if ticket.epoch != self.epoch {
            return false;
        }
        self.roots_pending = false;
        self.set_databases(dbs);
        self.set_schemas(schemas);
        true
    }

    pub fn fail_roots(&mut self, ticket: Ticket, message: String) -> bool {
        if ticket.epoch != self.epoch {
            return false;
        }
        self.roots_pending = false;
        self.error = Some(message);
        true
    }

    /// Starts loading `schema`'s children, superseding any load of it still in flight.
    pub fn begin_load(&mut self, schema: &str) -> Ticket {
        let load = self.loads.entry(schema.to_owned()).or_insert(0);
        *load += 1;
        let load = *load;
        self.pending.insert(schema.to_owned());
        self.error = None;
        Ticket {
            epoch: self.epoch,
            load,
        }
    }

    fn is_current(&self, ticket: Ticket, schema: &str) -> bool {
        ticket.epoch == self.epoch && self.loads.get(schema) == Some(&ticket.load)
    }

    /// Applies a schema's children if `ticket` is still the latest for it. Returns whether it
    /// was applied; a stale result changes nothing.
    pub fn finish_load(&mut self, ticket: Ticket, schema: &str, loaded: Loaded) -> bool {
        if !self.is_current(ticket, schema) {
            return false;
        }
        self.pending.remove(schema);
        let (rel, rout, seq) = loaded;
        self.set_children(schema, rel, rout, seq);
        true
    }

    /// A schema's load failed. The schema stays expanded and unloaded, so expanding it
    /// again retries.
    pub fn fail_load(&mut self, ticket: Ticket, schema: &str, message: String) -> bool {
        if !self.is_current(ticket, schema) {
            return false;
        }
        self.pending.remove(schema);
        self.error = Some(message);
        true
    }

    /// Whether anything is still being asked of the server.
    pub fn busy(&self) -> bool {
        self.roots_pending || !self.pending.is_empty()
    }

    /// Starts a database switch and returns its number.
    pub fn begin_redial(&mut self) -> u64 {
        self.redials += 1;
        self.redials
    }

    pub fn redial_is_current(&self, number: u64) -> bool {
        self.redials == number
    }

    // ---- data ------------------------------------------------------------------------

    pub fn set_databases(&mut self, dbs: Option<Vec<DatabaseInfo>>) {
        let before = self.current_database().map(str::to_owned);
        self.databases = dbs;
        let after = self.current_database().map(str::to_owned);
        // The database the session is on starts open; once the user has closed it, a
        // refresh does not open it again.
        if after != before
            && let Some(name) = after
        {
            self.expanded.insert(ExpandKey::Database(name));
        }
    }

    pub fn set_schemas(&mut self, schemas: Vec<SchemaInfo>) {
        self.schemas = schemas;
        self.roots_loaded = true;
        let known: HashSet<&str> = self.schemas.iter().map(|s| s.name.as_str()).collect();
        self.children
            .retain(|name, _| known.contains(name.as_str()));
        self.expanded.retain(|key| match key {
            ExpandKey::Database(_) => true,
            ExpandKey::Schema(s)
            | ExpandKey::Routines(s)
            | ExpandKey::Sequences(s)
            | ExpandKey::TablesClosed(s)
            | ExpandKey::Views(s) => known.contains(s.as_str()),
        });
    }

    pub fn set_children(
        &mut self,
        schema: &str,
        rel: Vec<RelationInfo>,
        rout: Vec<RoutineInfo>,
        seq: Vec<SequenceInfo>,
    ) {
        self.children.insert(
            schema.to_owned(),
            Children {
                relations: rel,
                routines: rout,
                sequences: seq,
            },
        );
    }

    pub fn current_database(&self) -> Option<&str> {
        self.databases
            .as_ref()?
            .iter()
            .find(|d| d.is_current)
            .map(|d| d.name.as_str())
    }

    /// Whether `schema`'s children have been loaded.
    pub fn is_loaded(&self, schema: &str) -> bool {
        self.children.contains_key(schema)
    }

    /// Opens `schema`'s row, so an object just made in it is visible.
    pub fn expand_schema(&mut self, schema: &str) {
        self.expanded.insert(ExpandKey::Schema(schema.to_owned()));
    }

    /// The schemas whose rows are open, for Refresh to reload.
    pub fn expanded_schemas(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .expanded
            .iter()
            .filter_map(|k| match k {
                ExpandKey::Schema(s) => Some(s.clone()),
                _ => None,
            })
            .collect();
        out.sort();
        out
    }

    /// Flips the expansion of the node `path` names; returns whether it is expanded now.
    /// A path that names nothing expandable (a relation, a database other than the current
    /// one) changes nothing and returns `false`.
    pub fn toggle(&mut self, path: &NodePath) -> bool {
        let Some(key) = path.key() else { return false };
        if let ExpandKey::Database(name) = &key
            && self.current_database() != Some(name.as_str())
        {
            return false;
        }
        // The Tables group is open by default, so there its key means "closed".
        let inverted = matches!(key, ExpandKey::TablesClosed(_));
        if self.expanded.remove(&key) {
            inverted
        } else {
            self.expanded.insert(key);
            !inverted
        }
    }

    // ---- what to draw ----------------------------------------------------------------

    /// The one place that decides which schemas count: system ones only when asked for.
    fn visible_schemas(&self, show_system: bool) -> impl Iterator<Item = &SchemaInfo> {
        self.schemas
            .iter()
            .filter(move |s| show_system || !s.is_system)
    }

    /// Names of the schemas the tree would draw, for pickers outside the tree.
    pub fn visible_schema_names(&self, show_system: bool) -> Vec<String> {
        self.visible_schemas(show_system)
            .map(|s| s.name.clone())
            .collect()
    }

    /// Every relation already loaded under a schema the tree would draw. Nothing is fetched:
    /// a schema nobody has expanded contributes nothing, which is what QuickOpen promises.
    pub fn loaded_relations(&self, show_system: bool) -> Vec<&RelationInfo> {
        self.visible_schemas(show_system)
            .filter_map(|s| self.children.get(&s.name))
            .flat_map(|c| c.relations.iter())
            .collect()
    }

    /// The kind of a loaded relation, for jumping to one by name (a foreign key knows the name only).
    pub fn relation_kind(&self, schema: &str, name: &str) -> Option<RelationKind> {
        self.children
            .get(schema)?
            .relations
            .iter()
            .find(|r| r.name == name)
            .map(|r| r.kind)
    }

    /// The first schema the tree would draw, for the probe and for "expand the only one".
    pub fn first_visible_schema(&self, show_system: bool) -> Option<&str> {
        self.visible_schemas(show_system)
            .next()
            .map(|s| s.name.as_str())
    }

    pub fn visible_schema_count(&self, show_system: bool) -> usize {
        self.visible_schemas(show_system).count()
    }

    /// Relations, routines and sequences that are loaded in a visible schema.
    #[cfg(test)]
    pub fn object_count(&self, show_system: bool) -> usize {
        self.visible_schemas(show_system)
            .filter_map(|s| self.children.get(&s.name))
            .map(|c| c.relations.len() + c.routines.len() + c.sequences.len())
            .sum()
    }

    /// The rows to draw, in order, after visibility (system) and filter.
    ///
    /// The filter is a case-insensitive "contains" over relation and routine names, and over
    /// database names. Only loaded schemas can be searched, so an unloaded one is hidden
    /// while a filter is active. A schema is kept when something in it matches; the current
    /// database is kept when its name matches or something under it does. While a filter is
    /// active the rows that lead to a match (database, schema, routine group) are drawn open;
    /// that is done here, per call, and never written to the expansion set.
    pub fn rows(
        &self,
        filter: &str,
        show_system: bool,
        caps: &Capabilities,
        grouped: bool,
    ) -> Vec<Node> {
        let needle = filter.trim().to_lowercase();
        let filtering = !needle.is_empty();
        let matches = |text: &str| text.to_lowercase().contains(&needle);
        let mut out = Vec::new();

        let Some(databases) = &self.databases else {
            self.schema_rows(&needle, show_system, caps, grouped, None, 0, &mut out);
            return out;
        };
        for db in databases {
            if !db.is_current {
                if !filtering || matches(&db.name) {
                    out.push(Node {
                        kind: NodeKind::Database { current: false },
                        name: db.name.clone(),
                        label: db.name.clone(),
                        depth: 0,
                        expanded: false,
                        path: NodePath::database(&db.name),
                        count: 0,
                    });
                }
                continue;
            }
            let mut below = Vec::new();
            self.schema_rows(
                &needle,
                show_system,
                caps,
                grouped,
                Some(&db.name),
                1,
                &mut below,
            );
            if filtering && !matches(&db.name) && below.is_empty() {
                continue;
            }
            let expanded = filtering
                || self
                    .expanded
                    .contains(&ExpandKey::Database(db.name.clone()));
            out.push(Node {
                kind: NodeKind::Database { current: true },
                name: db.name.clone(),
                label: db.name.clone(),
                depth: 0,
                expanded,
                path: NodePath::database(&db.name),
                count: 0,
            });
            if expanded {
                out.extend(below);
            }
        }
        out
    }

    // One walk with the view's settings spelt out: a struct for them would be used once.
    #[allow(clippy::too_many_arguments)]
    fn schema_rows(
        &self,
        needle: &str,
        show_system: bool,
        caps: &Capabilities,
        grouped: bool,
        database: Option<&str>,
        depth: u8,
        out: &mut Vec<Node>,
    ) {
        let filtering = !needle.is_empty();
        let matches = |text: &str| text.to_lowercase().contains(needle);
        for schema in self.visible_schemas(show_system) {
            let name = schema.name.as_str();
            let schema_node = |expanded: bool| Node {
                kind: NodeKind::Schema,
                name: name.to_owned(),
                label: name.to_owned(),
                depth,
                expanded,
                path: NodePath::schema(database, name),
                count: 0,
            };
            // Under a filter a schema with a match is shown open, so the match is visible;
            // the expansion the user chose is untouched.
            let schema_open =
                filtering || self.expanded.contains(&ExpandKey::Schema(name.to_owned()));
            let Some(children) = self.children.get(name) else {
                // Nothing to search in a schema nobody has opened.
                if !filtering {
                    out.push(schema_node(schema_open));
                }
                continue;
            };

            let relations: Vec<&RelationInfo> = children
                .relations
                .iter()
                .filter(|r| !filtering || matches(&r.name))
                .collect();
            let routines: Vec<&RoutineInfo> = children
                .routines
                .iter()
                .filter(|r| !filtering || matches(&r.name))
                .collect();
            // Sequences are not searched: the filter is over relations and routines.
            let sequences: Vec<&SequenceInfo> = if filtering {
                Vec::new()
            } else {
                children.sequences.iter().collect()
            };
            if filtering && relations.is_empty() && routines.is_empty() {
                continue;
            }

            out.push(schema_node(schema_open));
            if !schema_open {
                continue;
            }
            let relation_node = |r: &RelationInfo, depth: u8| Node {
                kind: NodeKind::Relation(r.kind),
                name: r.name.clone(),
                label: r.name.clone(),
                depth,
                expanded: false,
                path: NodePath::object(database, name, &r.name),
                count: 0,
            };
            if grouped {
                let (views, tables): (Vec<&RelationInfo>, Vec<&RelationInfo>) =
                    relations.iter().partition(|r| {
                        matches!(r.kind, RelationKind::View | RelationKind::MaterializedView)
                    });
                for (kind, label, marker, items, open) in [
                    (
                        NodeKind::TableGroup,
                        "Tables",
                        TABLES_GROUP,
                        tables,
                        filtering
                            || !self
                                .expanded
                                .contains(&ExpandKey::TablesClosed(name.to_owned())),
                    ),
                    (
                        NodeKind::ViewGroup,
                        "Views",
                        VIEWS_GROUP,
                        views,
                        filtering || self.expanded.contains(&ExpandKey::Views(name.to_owned())),
                    ),
                ] {
                    if items.is_empty() {
                        continue;
                    }
                    out.push(Node {
                        kind,
                        name: label.into(),
                        label: label.into(),
                        depth: depth + 1,
                        expanded: open,
                        path: NodePath::object(database, name, marker),
                        count: items.len(),
                    });
                    if open {
                        out.extend(items.into_iter().map(|r| relation_node(r, depth + 2)));
                    }
                }
            } else {
                out.extend(relations.into_iter().map(|r| relation_node(r, depth + 1)));
            }
            if caps.reports_routines && !routines.is_empty() {
                let open = filtering
                    || self
                        .expanded
                        .contains(&ExpandKey::Routines(name.to_owned()));
                out.push(Node {
                    kind: NodeKind::RoutineGroup,
                    name: "Routines".into(),
                    label: "Routines".into(),
                    depth: depth + 1,
                    expanded: open,
                    path: NodePath::object(database, name, ROUTINES_GROUP),
                    count: 0,
                });
                if open {
                    for r in routines {
                        out.push(Node {
                            kind: NodeKind::Routine,
                            name: r.name.clone(),
                            label: middle_truncate(&signature(r), MAX_LABEL_CHARS),
                            depth: depth + 2,
                            expanded: false,
                            path: NodePath::object(database, name, &r.id),
                            count: 0,
                        });
                    }
                }
            }
            if caps.reports_sequences && !sequences.is_empty() {
                let open = self
                    .expanded
                    .contains(&ExpandKey::Sequences(name.to_owned()));
                out.push(Node {
                    kind: NodeKind::SequenceGroup,
                    name: "Sequences".into(),
                    label: "Sequences".into(),
                    depth: depth + 1,
                    expanded: open,
                    path: NodePath::object(database, name, SEQUENCES_GROUP),
                    count: 0,
                });
                if open {
                    for s in sequences {
                        out.push(Node {
                            kind: NodeKind::Sequence,
                            name: s.name.clone(),
                            label: middle_truncate(&s.name, MAX_LABEL_CHARS),
                            depth: depth + 2,
                            expanded: false,
                            path: NodePath::object(database, name, &s.name),
                            count: 0,
                        });
                    }
                }
            }
        }
    }

    /// What to say instead of an empty tree: "No matches" under a filter, "No schemas" (or
    /// "No databases", per [`container_noun`]) when the server has none to show. `None` while
    /// there are rows, and while the first answer has not arrived.
    pub fn empty_message(
        &self,
        filter: &str,
        show_system: bool,
        caps: &Capabilities,
        shown: usize,
    ) -> Option<String> {
        if shown > 0 || !self.roots_loaded {
            return None;
        }
        if !filter.trim().is_empty() {
            return Some("No matches".into());
        }
        if self.visible_schema_count(show_system) == 0 {
            return Some(format!("No {}", container_noun(caps, true)));
        }
        None
    }
}

/// What the schema level is called for this connection: where the engine's schema *is* its
/// database (MySQL), that is what it says, in every sentence.
pub fn container_noun(caps: &Capabilities, plural: bool) -> &'static str {
    match (caps.schema_is_the_database, plural) {
        (true, true) => "databases",
        (true, false) => "database",
        (false, true) => "schemas",
        (false, false) => "schema",
    }
}

pub fn load_failed(caps: &Capabilities, name: &str, message: &str) -> String {
    format!(
        "Could not load {} {name}: {message}",
        container_noun(caps, false)
    )
}

/// `name(args)` on one line.
pub fn signature(r: &RoutineInfo) -> String {
    let args = r.arguments.split_whitespace().collect::<Vec<_>>().join(" ");
    format!("{}({args})", r.name)
}

/// Shortens `text` to at most `max` characters by replacing its middle with `…`.
pub fn middle_truncate(text: &str, max: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max || max < 3 {
        return text.to_owned();
    }
    let keep = max - 1;
    let tail = keep / 2;
    let head = keep - tail;
    let mut out: String = chars[..head].iter().collect();
    out.push('…');
    out.extend(&chars[chars.len() - tail..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbconn::{RoutineKind, ServerProcesses};

    fn caps() -> Capabilities {
        Capabilities {
            transactional: true,
            cancel_stops_the_statement: true,
            switches_database: false,
            schema_is_the_database: false,
            reports_routines: true,
            reports_sequences: true,
            server_processes: ServerProcesses::Unreported,
            reports_variables: false,
            writes_rows: true,
        }
    }

    fn schema(name: &str, is_system: bool) -> SchemaInfo {
        SchemaInfo {
            name: name.into(),
            is_system,
        }
    }

    fn table(schema: &str, name: &str) -> RelationInfo {
        RelationInfo {
            schema: schema.into(),
            name: name.into(),
            kind: RelationKind::Table,
            estimated_rows: None,
        }
    }

    fn routine(schema: &str, name: &str, args: &str) -> RoutineInfo {
        RoutineInfo {
            schema: schema.into(),
            name: name.into(),
            kind: RoutineKind::Function,
            id: format!("{name}({args})"),
            arguments: args.into(),
            returns: None,
            language: None,
        }
    }

    fn sequence(schema: &str, name: &str) -> SequenceInfo {
        SequenceInfo {
            schema: schema.into(),
            name: name.into(),
            last_value: None,
            increment: "1".into(),
            min_value: "1".into(),
            max_value: "9".into(),
            cycles: false,
            cache: None,
        }
    }

    fn db(name: &str, is_current: bool) -> DatabaseInfo {
        DatabaseInfo {
            name: name.into(),
            is_current,
        }
    }

    fn path_of(schema: &str) -> NodePath {
        NodePath::schema(Some("bench"), schema)
    }

    /// bench (current) and other; schemas pg_catalog (system) and public; `public` loaded
    /// and open with two tables, one routine and one sequence; `pg_catalog` loaded, one table.
    fn loaded() -> NavigatorState {
        let mut nav = NavigatorState::default();
        nav.set_databases(Some(vec![db("bench", true), db("other", false)]));
        nav.set_schemas(vec![schema("pg_catalog", true), schema("public", false)]);
        nav.set_children(
            "public",
            vec![table("public", "users"), table("public", "orders")],
            vec![routine("public", "Add_Items", "a integer, b integer")],
            vec![sequence("public", "users_id_seq")],
        );
        nav.set_children(
            "pg_catalog",
            vec![table("pg_catalog", "pg_class")],
            vec![],
            vec![],
        );
        assert!(nav.toggle(&path_of("public")));
        nav
    }

    fn labels(rows: &[Node]) -> Vec<&str> {
        rows.iter().map(|n| n.label.as_str()).collect()
    }

    #[test]
    fn current_database_starts_open_and_the_other_has_no_triangle() {
        let nav = loaded();
        let rows = nav.rows("", false, &caps(), false);
        assert_eq!(
            labels(&rows),
            [
                "bench",
                "public",
                "users",
                "orders",
                "Routines",
                "Sequences",
                "other"
            ]
        );
        let other = rows.last().unwrap();
        assert_eq!(other.kind, NodeKind::Database { current: false });
        assert!(!other.expandable());
        assert!(rows[0].expandable());
        // Toggling a non-current database does nothing.
        let mut nav = loaded();
        assert!(!nav.toggle(&other.path));
        assert_eq!(nav.rows("", false, &caps(), false), rows);
    }

    #[test]
    fn no_database_level_when_the_backend_has_none() {
        let mut nav = loaded();
        nav.set_databases(None);
        let rows = nav.rows("", false, &caps(), false);
        assert_eq!(rows[0].kind, NodeKind::Schema);
        assert_eq!(rows[0].depth, 0);
        assert_eq!(rows[0].path.database, None);
        assert!(rows.iter().all(|n| n.path.database.is_none()));
    }

    #[test]
    fn system_schemas_are_hidden_by_default_and_counted_consistently() {
        let nav = loaded();
        let hidden = nav.rows("", false, &caps(), false);
        assert!(!labels(&hidden).contains(&"pg_catalog"));
        // users, orders, one routine, one sequence.
        assert_eq!(nav.object_count(false), 4);
        assert_eq!(nav.visible_schema_count(false), 1);

        let shown = nav.rows("", true, &caps(), false);
        assert!(labels(&shown).contains(&"pg_catalog"));
        assert_eq!(nav.object_count(true), 5);
        assert_eq!(nav.visible_schema_count(true), 2);
        assert_eq!(nav.first_visible_schema(false), Some("public"));
        assert_eq!(nav.first_visible_schema(true), Some("pg_catalog"));
    }

    #[test]
    fn the_filter_ignores_system_schemas_unless_shown() {
        let nav = loaded();
        assert!(nav.rows("pg_class", false, &caps(), false).is_empty());
        assert!(!nav.rows("pg_class", true, &caps(), false).is_empty());
    }

    #[test]
    fn filter_keeps_the_current_database_when_a_child_matches() {
        let nav = loaded();
        let rows = nav.rows("ORD", false, &caps(), false);
        assert_eq!(labels(&rows), ["bench", "public", "orders"]);
        // `other` does not match and is not current: gone.
        assert!(!labels(&rows).contains(&"other"));
    }

    #[test]
    fn filter_keeps_a_database_row_whose_own_name_matches() {
        let nav = loaded();
        let rows = nav.rows("oth", false, &caps(), false);
        assert_eq!(labels(&rows), ["other"]);
    }

    #[test]
    fn an_empty_result_says_no_matches() {
        let nav = loaded();
        let rows = nav.rows("zzz", false, &caps(), false);
        assert!(rows.is_empty());
        assert_eq!(
            nav.empty_message("zzz", false, &caps(), rows.len())
                .as_deref(),
            Some("No matches")
        );
        assert_eq!(nav.empty_message("", false, &caps(), 3), None);
    }

    #[test]
    fn a_routine_match_expands_its_group_without_touching_the_expansion_set() {
        let nav = loaded();
        let before = nav.expanded.clone();

        let plain = nav.rows("", false, &caps(), false);
        let group = plain
            .iter()
            .find(|n| n.kind == NodeKind::RoutineGroup)
            .unwrap();
        assert!(!group.expanded, "collapsed by default");
        assert!(!plain.iter().any(|n| n.kind == NodeKind::Routine));

        let filtered = nav.rows("add_", false, &caps(), false);
        assert_eq!(
            labels(&filtered),
            [
                "bench",
                "public",
                "Routines",
                "Add_Items(a integer, b integer)"
            ]
        );
        assert!(
            filtered
                .iter()
                .any(|n| n.kind == NodeKind::RoutineGroup && n.expanded)
        );
        assert_eq!(
            nav.expanded, before,
            "rows() must not remember the expansion"
        );

        // Clear the filter: the group is collapsed again.
        let again = nav.rows("", false, &caps(), false);
        assert!(!again.iter().any(|n| n.kind == NodeKind::Routine));
    }

    #[test]
    fn a_filter_match_in_a_collapsed_schema_is_still_shown() {
        let mut nav = loaded();
        assert!(!nav.toggle(&path_of("public")));
        let rows = nav.rows("users", false, &caps(), false);
        assert_eq!(labels(&rows), ["bench", "public", "users"]);
        assert!(!nav.expanded.contains(&ExpandKey::Schema("public".into())));
    }

    #[test]
    fn empty_groups_are_not_drawn() {
        let mut nav = loaded();
        nav.set_children("public", vec![table("public", "users")], vec![], vec![]);
        let rows = nav.rows("", false, &caps(), false);
        assert_eq!(labels(&rows), ["bench", "public", "users", "other"]);
    }

    fn with_a_view() -> NavigatorState {
        let mut nav = loaded();
        let mut v = table("public", "recent_orders");
        v.kind = RelationKind::View;
        nav.set_children(
            "public",
            vec![table("public", "users"), table("public", "orders"), v],
            vec![],
            vec![],
        );
        nav
    }

    #[test]
    fn relations_sit_under_tables_and_views_groups_with_counts() {
        let mut nav = with_a_view();
        let rows = nav.rows("", false, &caps(), true);
        assert_eq!(
            labels(&rows),
            [
                "bench", "public", "Tables", "users", "orders", "Views", "other"
            ]
        );
        let counts: Vec<usize> = rows.iter().map(|n| n.count).collect();
        assert_eq!(counts, [0, 0, 2, 0, 0, 1, 0]);
        // Views is closed until opened; closing Tables hides its rows and keeps the group.
        let views = rows.iter().find(|n| n.kind == NodeKind::ViewGroup).unwrap();
        assert!(nav.toggle(&views.path));
        let tables = rows
            .iter()
            .find(|n| n.kind == NodeKind::TableGroup)
            .unwrap();
        assert!(
            !nav.toggle(&tables.path),
            "Tables was open, so a toggle closes it"
        );
        assert_eq!(
            labels(&nav.rows("", false, &caps(), true)),
            [
                "bench",
                "public",
                "Tables",
                "Views",
                "recent_orders",
                "other"
            ]
        );
    }

    #[test]
    fn a_filter_opens_the_group_that_holds_a_match_without_remembering_it() {
        let mut nav = with_a_view();
        let rows = nav.rows("recent", false, &caps(), true);
        assert_eq!(labels(&rows), ["bench", "public", "Views", "recent_orders"]);
        // Nothing was written to the expansion set: cleared, Views is closed again.
        let rows = nav.rows("", false, &caps(), true);
        assert!(!labels(&rows).contains(&"recent_orders"));
        // A closed Tables group is also opened by a match inside it.
        let tables = rows
            .iter()
            .find(|n| n.kind == NodeKind::TableGroup)
            .unwrap();
        nav.toggle(&tables.path);
        assert!(labels(&nav.rows("users", false, &caps(), true)).contains(&"users"));
    }

    #[test]
    fn an_empty_group_is_not_drawn_and_non_sql_trees_stay_flat() {
        let nav = loaded();
        let rows = nav.rows("", false, &caps(), true);
        assert!(!labels(&rows).contains(&"Views"));
        let flat = nav.rows("", false, &caps(), false);
        assert!(!labels(&flat).contains(&"Tables"));
    }

    #[test]
    fn groups_follow_the_capabilities() {
        let nav = loaded();
        let mut c = caps();
        c.reports_routines = false;
        c.reports_sequences = false;
        let rows = nav.rows("", false, &c, false);
        assert_eq!(
            labels(&rows),
            ["bench", "public", "users", "orders", "other"]
        );
    }

    #[test]
    fn groups_are_collapsed_by_default_and_toggle_independently() {
        let mut nav = loaded();
        let rows = nav.rows("", false, &caps(), false);
        let routines = rows
            .iter()
            .find(|n| n.kind == NodeKind::RoutineGroup)
            .unwrap()
            .path
            .clone();
        assert!(nav.toggle(&routines));
        let rows = nav.rows("", false, &caps(), false);
        assert!(labels(&rows).contains(&"Add_Items(a integer, b integer)"));
        assert!(!labels(&rows).contains(&"users_id_seq"));
        assert_eq!(
            rows.iter()
                .find(|n| n.kind == NodeKind::Routine)
                .unwrap()
                .depth,
            3
        );
    }

    #[test]
    fn schema_is_the_database_changes_the_labels() {
        let mut c = caps();
        assert_eq!(container_noun(&c, true), "schemas");
        assert_eq!(container_noun(&c, false), "schema");
        assert_eq!(
            load_failed(&c, "public", "boom"),
            "Could not load schema public: boom"
        );
        c.schema_is_the_database = true;
        assert_eq!(container_noun(&c, true), "databases");
        assert_eq!(container_noun(&c, false), "database");
        assert_eq!(
            load_failed(&c, "shop", "boom"),
            "Could not load database shop: boom"
        );

        let mut nav = NavigatorState::default();
        nav.set_databases(None);
        nav.set_schemas(vec![]);
        assert_eq!(
            nav.empty_message("", false, &c, 0).as_deref(),
            Some("No databases")
        );
        c.schema_is_the_database = false;
        assert_eq!(
            nav.empty_message("", false, &c, 0).as_deref(),
            Some("No schemas")
        );
    }

    #[test]
    fn no_message_before_the_first_answer() {
        let nav = NavigatorState::default();
        assert_eq!(nav.empty_message("", false, &caps(), 0), None);
    }

    #[test]
    fn routine_rows_show_the_signature_truncated_in_the_middle() {
        let r = routine("s", "f", "a   integer,\n b text");
        assert_eq!(signature(&r), "f(a integer, b text)");
        let long = "x".repeat(60);
        let t = middle_truncate(&long, 20);
        assert_eq!(t.chars().count(), 20);
        assert_eq!(t.chars().filter(|c| *c == '…').count(), 1);
        assert_eq!(middle_truncate("short", 20), "short");
        // Multi-byte characters are cut on character boundaries.
        let wide = "é".repeat(40);
        assert_eq!(middle_truncate(&wide, 10).chars().count(), 10);
        // Keeps both ends.
        let t = middle_truncate("abcdefghijklmnopqrstuvwxyz", 11);
        assert_eq!(t, "abcde…vwxyz");
    }

    #[test]
    fn selection_names_only_objects() {
        let nav = loaded();
        let rows = nav.rows("", false, &caps(), false);
        let users = rows.iter().find(|n| n.label == "users").unwrap();
        assert_eq!(
            users.object(),
            Some(SelectedObject::Relation {
                schema: "public".into(),
                name: "users".into(),
                kind: RelationKind::Table
            })
        );
        assert_eq!(rows[0].object(), None, "a database is not an object");
        assert_eq!(rows[1].object(), None, "nor is a schema");
        let group = rows
            .iter()
            .find(|n| n.kind == NodeKind::RoutineGroup)
            .unwrap();
        assert_eq!(group.object(), None);
    }

    #[test]
    fn a_routine_is_selected_by_its_id_not_its_name() {
        let mut nav = loaded();
        nav.set_children(
            "public",
            vec![],
            vec![
                routine("public", "f", "integer"),
                routine("public", "f", "text"),
            ],
            vec![],
        );
        let filtered = nav.rows("f", false, &caps(), false);
        let ids: Vec<_> = filtered
            .iter()
            .filter_map(|n| match n.object() {
                Some(SelectedObject::Routine { id, .. }) => Some(id),
                _ => None,
            })
            .collect();
        assert_eq!(ids, ["f(integer)", "f(text)"]);
    }

    #[test]
    fn generation_counter_drops_a_stale_schema_load() {
        let mut nav = loaded();
        let first = nav.begin_load("public");
        let second = nav.begin_load("public");
        // The older answer arrives last and must not be applied.
        assert!(nav.finish_load(
            second,
            "public",
            (vec![table("public", "new")], vec![], vec![])
        ));
        assert!(!nav.finish_load(
            first,
            "public",
            (vec![table("public", "old")], vec![], vec![])
        ));
        let rows = nav.rows("", false, &caps(), false);
        assert!(labels(&rows).contains(&"new"));
        assert!(!labels(&rows).contains(&"old"));
        assert!(!nav.busy());
    }

    #[test]
    fn an_older_result_arriving_first_is_dropped_too() {
        let mut nav = loaded();
        let first = nav.begin_load("public");
        let second = nav.begin_load("public");
        assert!(!nav.finish_load(
            first,
            "public",
            (vec![table("public", "old")], vec![], vec![])
        ));
        assert!(nav.busy(), "the newer load is still pending");
        assert!(nav.finish_load(
            second,
            "public",
            (vec![table("public", "new")], vec![], vec![])
        ));
    }

    #[test]
    fn loads_of_different_schemas_do_not_supersede_each_other() {
        let mut nav = loaded();
        let a = nav.begin_load("public");
        let b = nav.begin_load("pg_catalog");
        assert!(nav.finish_load(a, "public", (vec![], vec![], vec![])));
        assert!(nav.finish_load(b, "pg_catalog", (vec![], vec![], vec![])));
    }

    #[test]
    fn reset_and_refresh_make_in_flight_loads_stale() {
        let mut nav = loaded();
        let ticket = nav.begin_load("public");
        nav.reset();
        assert!(!nav.finish_load(
            ticket,
            "public",
            (vec![table("public", "x")], vec![], vec![])
        ));
        assert_eq!(nav.object_count(true), 0, "reset forgot everything");

        let mut nav = loaded();
        let ticket = nav.begin_load("public");
        let _roots = nav.begin_roots();
        assert!(!nav.finish_load(ticket, "public", (vec![], vec![], vec![])));
    }

    #[test]
    fn a_stale_roots_answer_is_dropped() {
        let mut nav = NavigatorState::default();
        let first = nav.begin_roots();
        let second = nav.begin_roots();
        assert!(!nav.finish_roots(first, None, vec![schema("old", false)]));
        assert!(nav.finish_roots(second, None, vec![schema("new", false)]));
        assert_eq!(nav.first_visible_schema(false), Some("new"));
        assert!(!nav.fail_roots(first, "late".into()));
        assert_eq!(nav.error, None);
    }

    #[test]
    fn a_failed_load_keeps_the_schema_unloaded_and_says_why() {
        let mut nav = loaded();
        let t = nav.begin_load("pg_catalog");
        nav.children.remove("pg_catalog");
        assert!(nav.fail_load(t, "pg_catalog", "denied".into()));
        assert!(!nav.is_loaded("pg_catalog"));
        assert_eq!(nav.error.as_deref(), Some("denied"));
        assert!(!nav.busy());
    }

    #[test]
    fn refresh_keeps_expansion_of_schemas_that_still_exist() {
        let mut nav = loaded();
        assert_eq!(nav.expanded_schemas(), ["public"]);
        let _ = nav.begin_roots();
        nav.set_schemas(vec![schema("pg_catalog", true)]);
        assert!(nav.expanded_schemas().is_empty(), "public is gone");
    }

    #[test]
    fn a_closed_current_database_stays_closed_across_a_refresh() {
        let mut nav = loaded();
        let bench = NodePath::database("bench");
        assert!(!nav.toggle(&bench));
        nav.set_databases(Some(vec![db("bench", true), db("other", false)]));
        let rows = nav.rows("", false, &caps(), false);
        assert_eq!(labels(&rows), ["bench", "other"]);
        assert!(nav.toggle(&bench));
    }

    #[test]
    fn redial_numbers_survive_a_reset() {
        let mut nav = NavigatorState::default();
        let first = nav.begin_redial();
        let second = nav.begin_redial();
        assert!(!nav.redial_is_current(first));
        assert!(nav.redial_is_current(second));
        nav.reset();
        assert!(nav.redial_is_current(second));
        assert!(nav.begin_redial() > second);
    }
}
