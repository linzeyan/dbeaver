//! The DDL sheets as plain data (Phase 13): what each form holds, which sentences it refuses
//! with, and the rule that the SQL on screen is only ever sent for the input it was written from.
//! No Slint types; `ddl_ui.rs` drives it and `ui/sheet.slint` draws it.

use dbconn::RelationKind;
use dbengine::Connection;
use dbengine::ops::ddl::NewColumnRequest;

use super::tabs::TabId;
use crate::ddl::columns::ColumnSheet;
use crate::ddl::constraints::ConstraintSheet;
use crate::ddl::indexes::IndexSheet;

/// The SQL the core wrote, stored **with the full input it was written from** (the Swift
/// `*Plan.Written` rule). Apply sends the SQL only while the form still equals that input; the
/// moment it differs the SQL on screen describes something else, and Apply waits for the rewrite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Written<I: PartialEq> {
    pub input: I,
    pub sql: String,
}

impl<I: PartialEq> Written<I> {
    pub fn new(input: I, sql: String) -> Self {
        Written { input, sql }
    }

    /// The SQL, if it was written from exactly `current`.
    pub fn sql_for(&self, current: &I) -> Option<&str> {
        (self.input == *current).then_some(self.sql.as_str())
    }
}

// ---- New Table form -------------------------------------------------------------------------

/// The seven kinds the form offers, in the order of the ComboBox.
pub const KIND_NAMES: [&str; 7] = [
    "Text",
    "Integer",
    "Float",
    "Decimal",
    "Boolean",
    "Date",
    "Timestamp",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnDraft {
    pub name: String,
    /// Index into [`KIND_NAMES`].
    pub kind: usize,
    /// Typed text, so a half-typed number is still the user's to finish. Used by Decimal only.
    pub precision: String,
    pub scale: String,
    pub nullable: bool,
    pub default: String,
    pub primary_key: bool,
}

impl ColumnDraft {
    pub fn blank() -> Self {
        ColumnDraft {
            name: String::new(),
            kind: 0,
            precision: "18".into(),
            scale: "2".into(),
            nullable: true,
            default: String::new(),
            primary_key: false,
        }
    }

    fn kind_word(&self, position: usize) -> Result<String, String> {
        kind_word_for(
            self.kind,
            &self.precision,
            &self.scale,
            &format!("Column {position}"),
        )
    }
}

/// The [`dbddl::ColumnKind::word`] of the kind at `kind` in [`KIND_NAMES`]. `who` starts the
/// sentence when a Decimal's precision or scale is not a number.
pub fn kind_word_for(
    kind: usize,
    precision: &str,
    scale: &str,
    who: &str,
) -> Result<String, String> {
    use dbddl::ColumnKind as K;
    let kind = match kind {
        0 => K::Text,
        1 => K::Int,
        2 => K::Float,
        3 => {
            let p: u8 = precision
                .trim()
                .parse()
                .map_err(|_| format!("{who}: precision must be a whole number."))?;
            let s: i8 = scale
                .trim()
                .parse()
                .map_err(|_| format!("{who}: scale must be a whole number."))?;
            K::Decimal(p, s)
        }
        4 => K::Bool,
        5 => K::Date,
        6 => K::Timestamp,
        _ => return Err(format!("{who}: unknown kind.")),
    };
    Ok(kind.word())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewTableForm {
    pub schema: String,
    pub name: String,
    pub columns: Vec<ColumnDraft>,
}

impl NewTableForm {
    /// A form with one column, `id`, an integer primary key — the usual start, and editable.
    pub fn new(schema: &str) -> Self {
        let mut id = ColumnDraft::blank();
        id.name = "id".into();
        id.kind = 1;
        let mut form = NewTableForm {
            schema: schema.to_owned(),
            name: String::new(),
            columns: vec![id],
        };
        form.set_primary_key(0, true);
        form
    }

    pub fn add_column(&mut self) {
        self.columns.push(ColumnDraft::blank());
    }

    pub fn remove_column(&mut self, index: usize) {
        if index < self.columns.len() {
            self.columns.remove(index);
        }
    }

    /// Checking PK clears nullable **in the model**: a primary key column is NOT NULL, and the
    /// server would make it so silently, leaving the form saying otherwise.
    pub fn set_primary_key(&mut self, index: usize, on: bool) {
        if let Some(c) = self.columns.get_mut(index) {
            c.primary_key = on;
            if on {
                c.nullable = false;
            }
        }
    }

    /// A primary key column stays NOT NULL: the request is ignored rather than contradicting the key.
    pub fn set_nullable(&mut self, index: usize, on: bool) {
        if let Some(c) = self.columns.get_mut(index)
            && !(on && c.primary_key)
        {
            c.nullable = on;
        }
    }

    /// What the form itself answers, before the core is asked.
    fn refusal(&self) -> Option<String> {
        if self.name.trim().is_empty() {
            return Some("The table needs a name.".into());
        }
        if let Some(i) = self.columns.iter().position(|c| c.name.trim().is_empty()) {
            return Some(format!("Column {} needs a name.", i + 1));
        }
        self.requests().err()
    }

    pub fn requests(&self) -> Result<Vec<NewColumnRequest>, String> {
        self.columns
            .iter()
            .enumerate()
            .map(|(i, c)| {
                Ok(NewColumnRequest {
                    name: c.name.clone(),
                    kind: c.kind_word(i + 1)?,
                    nullable: c.nullable,
                    default: (!c.default.trim().is_empty()).then(|| c.default.clone()),
                    primary_key: c.primary_key,
                })
            })
            .collect()
    }
}

// ---- every sheet's input --------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelationChange {
    Drop,
    Empty,
    Rename { to: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    NewTable(NewTableForm),
    Relation {
        schema: String,
        name: String,
        kind: RelationKind,
        change: RelationChange,
    },
    NewDatabase {
        name: String,
    },
    DropDatabase {
        name: String,
    },
    /// Phase 14: the Structure tab's menus.
    Column(ColumnSheet),
    Index(IndexSheet),
    Constraint(ConstraintSheet),
}

pub fn kind_noun(kind: RelationKind) -> &'static str {
    match kind {
        RelationKind::Table => "table",
        RelationKind::View => "view",
        RelationKind::MaterializedView => "materialized view",
        RelationKind::ForeignTable => "foreign table",
        RelationKind::PartitionedTable => "partitioned table",
        RelationKind::Virtual => "virtual table",
        RelationKind::Unknown => "relation",
    }
}

impl Input {
    pub fn title(&self) -> String {
        match self {
            Input::NewTable(_) => "New Table".into(),
            Input::Relation { kind, change, .. } => {
                let noun = kind_noun(*kind);
                match change {
                    RelationChange::Drop => format!("Drop {}", cap(noun)),
                    RelationChange::Empty => "Empty Table".into(),
                    RelationChange::Rename { .. } => format!("Rename {}", cap(noun)),
                }
            }
            Input::NewDatabase { .. } => "New Database".into(),
            Input::DropDatabase { .. } => "Drop Database".into(),
            Input::Column(c) => c.title(),
            Input::Index(i) => i.title(),
            Input::Constraint(c) => c.title(),
        }
    }

    /// The "what" block: the object's name and its kind. A new table has no name yet.
    pub fn what(&self) -> (String, String) {
        match self {
            Input::NewTable(f) => {
                let name = f.name.trim();
                (
                    if name.is_empty() {
                        "(unnamed)".into()
                    } else if f.schema.is_empty() {
                        name.to_owned()
                    } else {
                        format!("{}.{}", f.schema, name)
                    },
                    "table (new)".into(),
                )
            }
            Input::Relation {
                schema, name, kind, ..
            } => (
                if schema.is_empty() {
                    name.clone()
                } else {
                    format!("{schema}.{name}")
                },
                kind_noun(*kind).into(),
            ),
            Input::NewDatabase { name } => (
                if name.trim().is_empty() {
                    "(unnamed)".into()
                } else {
                    name.clone()
                },
                "database (new)".into(),
            ),
            Input::DropDatabase { name } => (name.clone(), "database".into()),
            Input::Column(c) => c.what(),
            Input::Index(i) => i.what(),
            Input::Constraint(c) => c.what(),
        }
    }

    /// One sentence saying what will be lost or changed.
    pub fn consequence(&self) -> String {
        match self {
            Input::NewTable(_) => "Creates the table. Nothing that exists is changed.".into(),
            Input::Relation {
                name, kind, change, ..
            } => match change {
                RelationChange::Drop => format!(
                    "Dropping the {} {name} removes it{} for good; anything that depends on it may stop working.",
                    kind_noun(*kind),
                    if matches!(kind, RelationKind::View | RelationKind::MaterializedView) {
                        ""
                    } else {
                        " and all its rows"
                    }
                ),
                RelationChange::Empty => {
                    format!("Every row of {name} is deleted; the table itself stays.")
                }
                RelationChange::Rename { .. } => format!(
                    "Views, queries and code that use the name {name} will stop finding it."
                ),
            },
            Input::NewDatabase { .. } => "Creates an empty database.".into(),
            Input::DropDatabase { name } => format!(
                "Dropping the database {name} removes every table and all data in it, for good."
            ),
            Input::Column(c) => c.consequence(),
            Input::Index(i) => i.consequence(),
            Input::Constraint(c) => c.consequence(),
        }
    }

    /// Destructive sheets have no default action: Return does nothing on them.
    pub fn destructive(&self) -> bool {
        matches!(
            self,
            Input::Relation {
                change: RelationChange::Drop | RelationChange::Empty,
                ..
            } | Input::DropDatabase { .. }
        ) || match self {
            Input::Column(c) => c.destructive(),
            Input::Index(i) => i.destructive(),
            Input::Constraint(c) => c.destructive(),
            _ => false,
        }
    }

    pub fn apply_label(&self) -> &'static str {
        match self {
            Input::NewTable(_) | Input::NewDatabase { .. } => "Create",
            Input::Relation {
                change: RelationChange::Drop,
                ..
            }
            | Input::DropDatabase { .. } => "Drop",
            Input::Relation {
                change: RelationChange::Empty,
                ..
            } => "Empty",
            Input::Relation {
                change: RelationChange::Rename { .. },
                ..
            } => "Rename",
            Input::Column(c) => c.apply_label(),
            Input::Index(i) => i.apply_label(),
            Input::Constraint(c) => c.apply_label(),
        }
    }

    /// The Structure tab's sheets: the ones that name `TxState.open` and ask a production
    /// connection to confirm.
    pub fn is_structure(&self) -> bool {
        matches!(
            self,
            Input::Column(_) | Input::Index(_) | Input::Constraint(_)
        )
    }

    /// Statements that cannot run inside a transaction (PostgreSQL refuses; MySQL would commit).
    pub fn needs_no_transaction(&self) -> bool {
        matches!(self, Input::NewDatabase { .. } | Input::DropDatabase { .. })
    }

    /// What the form answers by itself, shown in the form. `None` means the core may be asked.
    pub fn form_refusal(&self) -> Option<String> {
        match self {
            Input::NewTable(f) => f.refusal(),
            Input::Relation {
                name,
                change: RelationChange::Rename { to },
                ..
            } => {
                if to.trim().is_empty() {
                    Some("Type the new name.".into())
                } else if to == name {
                    Some("That is already its name; type a different one.".into())
                } else {
                    None
                }
            }
            Input::NewDatabase { name } if name.trim().is_empty() => {
                Some("The database needs a name.".into())
            }
            Input::Column(c) => c.form_refusal(),
            Input::Index(i) => i.form_refusal(),
            Input::Constraint(c) => c.form_refusal(),
            _ => None,
        }
    }

    /// Asks the core for the statement. The caller holds the lane where it reads the server.
    pub async fn write(&self, conn: &Connection) -> Result<String, String> {
        use dbengine::ops::ddl;
        let written = match self {
            Input::NewTable(f) => match f.requests() {
                Ok(columns) => ddl::new_table(conn, &f.schema, f.name.trim(), columns),
                Err(e) => Err(dbconn::DbError::new(e)),
            },
            Input::Relation {
                schema,
                name,
                change,
                ..
            } => match change {
                RelationChange::Drop => ddl::table_change(conn, schema, name, "drop", None).await,
                RelationChange::Empty => {
                    ddl::table_change(conn, schema, name, "truncate", None).await
                }
                RelationChange::Rename { to } => {
                    ddl::table_change(conn, schema, name, "rename", Some(to)).await
                }
            },
            Input::NewDatabase { name } => ddl::database_change(conn, "create", name.trim()),
            Input::DropDatabase { name } => ddl::database_change(conn, "drop", name),
            Input::Column(c) => c.write(conn).await,
            Input::Index(i) => i.write(conn).await,
            Input::Constraint(c) => c.write(conn).await,
        };
        written.map_err(|e| e.to_string())
    }
}

fn cap(word: &str) -> String {
    let mut chars = word.chars();
    chars
        .next()
        .map(|c| c.to_uppercase().collect::<String>() + chars.as_str())
        .unwrap_or_default()
}

// ---- refusals that depend on the tab --------------------------------------------------------

/// A database change is refused while a transaction is open: PostgreSQL rejects both statements
/// inside one, and MySQL would commit it implicitly.
pub fn transaction_refusal(open: bool) -> Option<String> {
    open.then(|| {
        "This tab has an open transaction, and creating or dropping a database cannot run inside \
         one (MySQL would commit it silently). Commit or roll back first, then try again."
            .to_string()
    })
}

/// The database this tab is connected to cannot be dropped from it.
pub fn drop_current_refusal(target: &str, connected: Option<&str>) -> Option<String> {
    (connected == Some(target)).then(|| {
        format!(
            "This tab is connected to the database {target}, and a database cannot be dropped \
             while it is in use. Switch this tab to another database, or connect to {target} \
             from a different tab, and drop it from there."
        )
    })
}

// ---- the sheet's life -----------------------------------------------------------------------

/// One open sheet: the current input, the SQL written for some earlier or the same input, and
/// where the apply stands.
#[derive(Debug)]
pub struct Plan {
    pub tab: TabId,
    pub input: Input,
    pub written: Option<Written<Input>>,
    /// The core's refusal for the input it names; shown where the SQL would be.
    pub refused: Option<(Input, String)>,
    pub applying: bool,
    /// What the server said to the apply, if it failed.
    pub failure: Option<String>,
    /// The production question, once Apply has asked it; the next Apply answers yes. Any edit
    /// of the form withdraws it, because the question named the statement as it was.
    pub confirm: Option<String>,
    ticket: u64,
}

impl Plan {
    pub fn new(tab: TabId, input: Input) -> Self {
        Plan {
            tab,
            input,
            written: None,
            refused: None,
            applying: false,
            failure: None,
            confirm: None,
            ticket: 0,
        }
    }

    /// Whether the SQL or refusal on hand was made for the current input.
    fn answered(&self) -> bool {
        self.written.as_ref().is_some_and(|w| w.input == self.input)
            || self.refused.as_ref().is_some_and(|(i, _)| *i == self.input)
    }

    /// Whether the core should be asked now: the form is not refusing and nothing current is on hand.
    pub fn needs_rewrite(&self) -> bool {
        self.input.form_refusal().is_none() && !self.answered()
    }

    /// Starts a rewrite for the current input; the number comes back with the answer.
    pub fn begin_rewrite(&mut self) -> u64 {
        self.ticket += 1;
        self.ticket
    }

    /// Whether an answer started under `ticket` is still the latest.
    pub fn ticket_is_current(&self, ticket: u64) -> bool {
        ticket == self.ticket
    }

    /// Stores the core's answer for the input it was asked about. A later edit has already
    /// moved `self.input`, so this answer is kept but does not satisfy [`Plan::answered`].
    pub fn finish_rewrite(&mut self, ticket: u64, asked: Input, result: Result<String, String>) {
        if !self.ticket_is_current(ticket) {
            return;
        }
        match result {
            Ok(sql) => {
                self.written = Some(Written::new(asked, sql));
                self.refused = None;
            }
            Err(message) => {
                self.written = None;
                self.refused = Some((asked, message));
            }
        }
    }

    /// The SQL to show: for a stale one, the last that was written (greyed by `can_apply`).
    pub fn sql_text(&self) -> String {
        if let Some((_, message)) = self.refused.as_ref().filter(|(i, _)| *i == self.input) {
            return message.clone();
        }
        self.written
            .as_ref()
            .map(|w| w.sql.clone())
            .unwrap_or_default()
    }

    /// The statement Apply would send, only when it was written from the current input.
    pub fn apply_sql(&self) -> Option<String> {
        if self.applying || self.input.form_refusal().is_some() {
            return None;
        }
        self.written
            .as_ref()?
            .sql_for(&self.input)
            .map(str::to_owned)
    }

    pub fn can_apply(&self) -> bool {
        self.apply_sql().is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbengine::ConnectRequest;

    #[test]
    fn written_is_only_current_for_the_input_it_was_written_from() {
        let w = Written::new(("t".to_string(), 1), "DROP TABLE t".to_string());
        assert_eq!(w.sql_for(&("t".to_string(), 1)), Some("DROP TABLE t"));
        assert_eq!(w.sql_for(&("t".to_string(), 2)), None);
        assert_eq!(w.sql_for(&("u".to_string(), 1)), None);
    }

    #[test]
    fn apply_waits_for_the_rewrite_after_an_edit() {
        let mut form = NewTableForm::new("main");
        form.name = "a".into();
        let mut plan = Plan::new(TabId(1), Input::NewTable(form.clone()));
        assert!(plan.needs_rewrite());
        let ticket = plan.begin_rewrite();
        plan.finish_rewrite(ticket, plan.input.clone(), Ok("CREATE TABLE a".into()));
        assert!(plan.can_apply());
        assert!(!plan.needs_rewrite());

        // The user types again: the SQL on screen belongs to the old name.
        form.name = "ab".into();
        plan.input = Input::NewTable(form);
        assert!(!plan.can_apply(), "stale SQL must not be applicable");
        assert!(plan.needs_rewrite());

        // A late answer for the old ticket changes nothing.
        let newer = plan.begin_rewrite();
        plan.finish_rewrite(ticket, plan.input.clone(), Ok("CREATE TABLE zzz".into()));
        assert!(!plan.can_apply());
        plan.finish_rewrite(newer, plan.input.clone(), Ok("CREATE TABLE ab".into()));
        assert_eq!(plan.apply_sql().as_deref(), Some("CREATE TABLE ab"));

        plan.applying = true;
        assert!(!plan.can_apply(), "no second Apply while one is running");
    }

    #[test]
    fn an_answer_for_an_older_input_does_not_unlock_apply() {
        let mut form = NewTableForm::new("main");
        form.name = "a".into();
        let mut plan = Plan::new(TabId(1), Input::NewTable(form.clone()));
        let ticket = plan.begin_rewrite();
        let asked = plan.input.clone();
        form.name = "b".into();
        plan.input = Input::NewTable(form);
        // Same ticket (no newer rewrite started yet), but the input moved on.
        plan.finish_rewrite(ticket, asked, Ok("CREATE TABLE a".into()));
        assert!(!plan.can_apply());
        assert!(plan.needs_rewrite());
    }

    #[test]
    fn checking_pk_clears_nullable_in_the_model() {
        let mut form = NewTableForm::new("");
        form.add_column();
        assert!(form.columns[1].nullable);
        form.set_primary_key(1, true);
        assert!(!form.columns[1].nullable, "PK must clear nullable");
        form.set_nullable(1, true);
        assert!(!form.columns[1].nullable, "a key column stays NOT NULL");
        form.set_primary_key(1, false);
        form.set_nullable(1, true);
        assert!(form.columns[1].nullable);
        // And the request the core gets says so too.
        let mut f = NewTableForm::new("");
        f.name = "t".into();
        let req = f.requests().unwrap();
        assert!(req[0].primary_key && !req[0].nullable);
    }

    #[test]
    fn empty_names_are_answered_in_the_form() {
        let mut form = NewTableForm::new("main");
        assert_eq!(
            Input::NewTable(form.clone()).form_refusal().as_deref(),
            Some("The table needs a name.")
        );
        form.name = "t".into();
        form.add_column();
        assert_eq!(
            Input::NewTable(form.clone()).form_refusal().as_deref(),
            Some("Column 2 needs a name.")
        );
        form.columns[1].name = "x".into();
        assert_eq!(Input::NewTable(form).form_refusal(), None);
    }

    #[test]
    fn renaming_to_the_same_name_is_refused_in_the_form() {
        let rename = |to: &str| Input::Relation {
            schema: "main".into(),
            name: "orders".into(),
            kind: RelationKind::Table,
            change: RelationChange::Rename { to: to.into() },
        };
        assert!(rename("orders").form_refusal().unwrap().contains("already"));
        assert!(rename("  ").form_refusal().is_some());
        assert_eq!(rename("orders2").form_refusal(), None);
        // A refusing form is never rewritten and never applicable.
        let plan = Plan::new(TabId(1), rename("orders"));
        assert!(!plan.needs_rewrite() && !plan.can_apply());
    }

    #[test]
    fn destructive_sheets_are_the_drops_and_the_empty() {
        let rel = |change| Input::Relation {
            schema: "s".into(),
            name: "t".into(),
            kind: RelationKind::Table,
            change,
        };
        assert!(rel(RelationChange::Drop).destructive());
        assert!(rel(RelationChange::Empty).destructive());
        assert!(!rel(RelationChange::Rename { to: "u".into() }).destructive());
        assert!(Input::DropDatabase { name: "d".into() }.destructive());
        assert!(!Input::NewDatabase { name: "d".into() }.destructive());
    }

    #[test]
    fn database_refusals_say_what_to_do() {
        assert!(
            transaction_refusal(true)
                .unwrap()
                .contains("Commit or roll back")
        );
        assert!(transaction_refusal(false).is_none());
        let said = drop_current_refusal("shop", Some("shop")).unwrap();
        assert!(said.contains("Switch this tab"), "{said}");
        assert!(drop_current_refusal("shop", Some("other")).is_none());
        assert!(drop_current_refusal("shop", None).is_none());
    }

    async fn sqlite(dir: &tempfile::TempDir) -> Connection {
        let path = dir.path().join("ddl.db");
        std::fs::File::create(&path).unwrap();
        Connection::open(ConnectRequest {
            url: format!("sqlite://{}", path.display()),
            bastion: None,
            timeout: None,
        })
        .await
        .expect("sqlite opens")
    }

    #[test]
    fn sqlite_new_table_rename_drop_through_the_sheet_inputs() {
        dbengine::runtime().block_on(async {
            let dir = tempfile::tempdir().unwrap();
            let conn = sqlite(&dir).await;
            assert!(
                !conn.surface().changes_databases,
                "no database sheet on SQLite"
            );
            assert!(conn.surface().changes_relations && conn.surface().writes_statements);

            let listed = |conn: &Connection| {
                let driver = conn.driver().clone();
                async move {
                    driver
                        .relations("main")
                        .await
                        .unwrap()
                        .into_iter()
                        .map(|r| r.name)
                        .collect::<Vec<_>>()
                }
            };
            let run = |input: Input| {
                let conn = &conn;
                async move {
                    let sql = input.write(conn).await.expect("core writes it");
                    dbengine::ops::ddl::apply(conn, &sql, true)
                        .await
                        .expect("applies");
                }
            };

            let mut form = NewTableForm::new("main");
            form.name = "orders".into();
            form.columns[0].name = "id".into();
            form.add_column();
            form.columns[1].name = "total".into();
            form.columns[1].kind = 3;
            form.add_column();
            form.columns[2].name = "placed".into();
            form.columns[2].kind = 6;
            run(Input::NewTable(form)).await;
            assert_eq!(listed(&conn).await, vec!["orders"]);

            let rel = |name: &str, change| Input::Relation {
                schema: "main".into(),
                name: name.into(),
                kind: RelationKind::Table,
                change,
            };
            run(rel("orders", RelationChange::Rename { to: "sales".into() })).await;
            assert_eq!(listed(&conn).await, vec!["sales"]);
            // SQLite has no TRUNCATE; the core says so where the SQL would be shown.
            let empty = rel("sales", RelationChange::Empty).write(&conn).await;
            assert!(empty.unwrap_err().contains("TRUNCATE"));
            run(rel("sales", RelationChange::Drop)).await;
            assert!(listed(&conn).await.is_empty());

            // The database sheet's statement is refused by the core on SQLite, in words.
            let refused = Input::NewDatabase { name: "x".into() }.write(&conn).await;
            assert!(refused.is_err(), "{refused:?}");
        });
    }
}
