//! Add, Rename, Drop and Edit Column.

use dbengine::Connection;
use dbengine::ops::ddl::{self, ColumnChangeRequest, DefaultRequest, NewColumnRequest};

use super::qualified;
use crate::state::ddl::{ColumnDraft, KIND_NAMES, kind_word_for};

/// The "Unchanged" first option of each Edit picker.
pub const UNCHANGED: &str = "Unchanged";

/// The kind picker's options on the Edit sheet: "Unchanged", then the seven kinds.
pub fn edit_kind_options() -> Vec<&'static str> {
    std::iter::once(UNCHANGED)
        .chain(KIND_NAMES.iter().copied())
        .collect()
}

pub const NULLABLE_OPTIONS: [&str; 3] = [UNCHANGED, "NULL", "NOT NULL"];
pub const DEFAULT_OPTIONS: [&str; 3] = [UNCHANGED, "No default", "Set to…"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditColumn {
    pub name: String,
    /// The current shape, written once above the pickers.
    pub shape: String,
    /// What "Set to…" opens on.
    pub current_default: Option<String>,
    /// 0 is Unchanged; `n` is `KIND_NAMES[n - 1]`.
    pub kind: usize,
    pub precision: String,
    pub scale: String,
    /// 0 Unchanged, 1 NULL, 2 NOT NULL.
    pub nullable: usize,
    /// 0 Unchanged, 1 No default, 2 Set to….
    pub default: usize,
    pub default_text: String,
}

impl EditColumn {
    pub fn new(info: &dbconn::ColumnInfo) -> Self {
        EditColumn {
            name: info.name.clone(),
            shape: shape_of(info),
            current_default: info.default_value.clone(),
            kind: 0,
            precision: "18".into(),
            scale: "2".into(),
            nullable: 0,
            default: 0,
            default_text: String::new(),
        }
    }

    /// Choosing "Set to…" opens the text on the current default, not on nothing.
    pub fn pick_default(&mut self, index: usize) {
        let was_set = self.default == 2;
        self.default = index.min(2);
        if self.default == 2 && !was_set {
            self.default_text = self.current_default.clone().unwrap_or_default();
        }
    }
}

/// `character varying(64) · NULL · default 'x'`
pub fn shape_of(info: &dbconn::ColumnInfo) -> String {
    format!(
        "{} · {} · {}",
        info.data_type,
        if info.nullable { "NULL" } else { "NOT NULL" },
        match &info.default_value {
            Some(d) => format!("default {d}"),
            None => "no default".to_string(),
        }
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ColumnOp {
    Add(ColumnDraft),
    Rename { name: String, to: String },
    Drop { name: String },
    Edit(EditColumn),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnSheet {
    pub schema: String,
    pub relation: String,
    pub op: ColumnOp,
}

impl ColumnSheet {
    pub fn add(schema: &str, relation: &str) -> Self {
        let mut draft = ColumnDraft::blank();
        draft.primary_key = false;
        Self::of(schema, relation, ColumnOp::Add(draft))
    }

    pub fn rename(schema: &str, relation: &str, name: &str) -> Self {
        Self::of(
            schema,
            relation,
            ColumnOp::Rename {
                name: name.into(),
                to: name.into(),
            },
        )
    }

    pub fn drop(schema: &str, relation: &str, name: &str) -> Self {
        Self::of(schema, relation, ColumnOp::Drop { name: name.into() })
    }

    pub fn edit(schema: &str, relation: &str, info: &dbconn::ColumnInfo) -> Self {
        Self::of(schema, relation, ColumnOp::Edit(EditColumn::new(info)))
    }

    fn of(schema: &str, relation: &str, op: ColumnOp) -> Self {
        ColumnSheet {
            schema: schema.into(),
            relation: relation.into(),
            op,
        }
    }

    pub fn title(&self) -> String {
        match &self.op {
            ColumnOp::Add(_) => "Add Column",
            ColumnOp::Rename { .. } => "Rename Column",
            ColumnOp::Drop { .. } => "Drop Column",
            ColumnOp::Edit(_) => "Edit Column",
        }
        .into()
    }

    pub fn what(&self) -> (String, String) {
        let table = qualified(&self.schema, &self.relation);
        match &self.op {
            ColumnOp::Add(d) => (
                if d.name.trim().is_empty() {
                    format!("{table} (unnamed)")
                } else {
                    format!("{table}.{}", d.name.trim())
                },
                "column (new)".into(),
            ),
            ColumnOp::Rename { name, .. } | ColumnOp::Drop { name } => {
                (format!("{table}.{name}"), "column".into())
            }
            ColumnOp::Edit(e) => (format!("{table}.{}", e.name), "column".into()),
        }
    }

    pub fn consequence(&self) -> String {
        let table = &self.relation;
        match &self.op {
            ColumnOp::Add(_) => {
                format!("Adds the column to {table}. Existing rows get its default, or NULL.")
            }
            ColumnOp::Rename { name, .. } => format!(
                "Views, queries and code that use the column name {name} will stop finding it."
            ),
            ColumnOp::Drop { name } => format!(
                "Dropping {name} removes the column and everything in it, for good; anything that depends on it may stop working."
            ),
            ColumnOp::Edit(e) => format!(
                "Changes how {} is defined; the rows already in {table} are converted or checked against the new definition.",
                e.name
            ),
        }
    }

    pub fn destructive(&self) -> bool {
        matches!(self.op, ColumnOp::Drop { .. })
    }

    pub fn apply_label(&self) -> &'static str {
        match self.op {
            ColumnOp::Add(_) => "Add",
            ColumnOp::Rename { .. } => "Rename",
            ColumnOp::Drop { .. } => "Drop",
            ColumnOp::Edit(_) => "Alter",
        }
    }

    pub fn form_refusal(&self) -> Option<String> {
        match &self.op {
            ColumnOp::Add(d) => {
                if d.name.trim().is_empty() {
                    return Some("The column needs a name.".into());
                }
                kind_word_for(d.kind, &d.precision, &d.scale, "The column").err()
            }
            ColumnOp::Rename { name, to } => {
                if to.trim().is_empty() {
                    Some("Type the new name.".into())
                } else if to == name {
                    Some("That is already its name; type a different one.".into())
                } else {
                    None
                }
            }
            ColumnOp::Drop { .. } => None,
            ColumnOp::Edit(e) => {
                if e.kind == 0 && e.nullable == 0 && e.default == 0 {
                    return Some("Choose at least one thing to change.".into());
                }
                if e.default == 2 && e.default_text.trim().is_empty() {
                    return Some(
                        "The new default cannot be empty; pick \"No default\" to remove it.".into(),
                    );
                }
                if e.kind > 0 {
                    return kind_word_for(e.kind - 1, &e.precision, &e.scale, "The column").err();
                }
                None
            }
        }
    }

    /// What the core is asked. An "Unchanged" picker leaves its field absent.
    pub fn request(&self) -> Result<ColumnChangeRequest, String> {
        if let Some(refusal) = self.form_refusal() {
            return Err(refusal);
        }
        Ok(match &self.op {
            ColumnOp::Add(d) => ColumnChangeRequest::Add {
                column: NewColumnRequest {
                    name: d.name.trim().to_owned(),
                    kind: kind_word_for(d.kind, &d.precision, &d.scale, "The column")?,
                    nullable: d.nullable,
                    default: (!d.default.trim().is_empty()).then(|| d.default.clone()),
                    // The core refuses a key column on add; the form has no checkbox for it.
                    primary_key: false,
                },
            },
            ColumnOp::Rename { name, to } => ColumnChangeRequest::Rename {
                name: name.clone(),
                to: to.trim().to_owned(),
            },
            ColumnOp::Drop { name } => ColumnChangeRequest::Drop { name: name.clone() },
            ColumnOp::Edit(e) => ColumnChangeRequest::Alter {
                name: e.name.clone(),
                kind: match e.kind {
                    0 => None,
                    n => Some(kind_word_for(n - 1, &e.precision, &e.scale, "The column")?),
                },
                nullable: match e.nullable {
                    1 => Some(true),
                    2 => Some(false),
                    _ => None,
                },
                default: match e.default {
                    1 => DefaultRequest::Drop,
                    2 => DefaultRequest::Set(e.default_text.clone()),
                    _ => DefaultRequest::Keep,
                },
            },
        })
    }

    pub async fn write(&self, conn: &Connection) -> dbconn::DbResult<String> {
        let request = self.request().map_err(dbconn::DbError::new)?;
        ddl::column_change(conn, &self.schema, &self.relation, &request).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(name: &str, ty: &str, nullable: bool, default: Option<&str>) -> dbconn::ColumnInfo {
        dbconn::ColumnInfo {
            name: name.into(),
            data_type: ty.into(),
            nullable,
            position: 1,
            is_primary_key: false,
            default_value: default.map(str::to_owned),
            computed: None,
        }
    }

    #[test]
    fn unchanged_means_the_field_is_absent_from_the_change() {
        let mut sheet = ColumnSheet::edit("s", "t", &info("c", "text", true, None));
        assert!(sheet.request().is_err(), "all three Unchanged is no change");
        let ColumnOp::Edit(e) = &mut sheet.op else {
            panic!()
        };
        e.nullable = 2;
        let ColumnChangeRequest::Alter {
            kind,
            nullable,
            default,
            ..
        } = sheet.request().unwrap()
        else {
            panic!()
        };
        assert_eq!(kind, None);
        assert_eq!(nullable, Some(false));
        assert_eq!(default, DefaultRequest::Keep);
    }

    #[test]
    fn set_to_opens_on_the_current_default_and_refuses_empty() {
        let mut sheet = ColumnSheet::edit("s", "t", &info("c", "text", true, Some("'x'")));
        let ColumnOp::Edit(e) = &mut sheet.op else {
            panic!()
        };
        e.pick_default(2);
        assert_eq!(e.default_text, "'x'");
        e.default_text = "  ".into();
        assert!(sheet.form_refusal().unwrap().contains("empty"));
    }

    #[test]
    fn the_shape_is_written_once() {
        assert_eq!(
            shape_of(&info("c", "character varying(64)", true, Some("'x'"))),
            "character varying(64) · NULL · default 'x'"
        );
        assert_eq!(
            shape_of(&info("c", "int", false, None)),
            "int · NOT NULL · no default"
        );
        assert_eq!(edit_kind_options()[0], "Unchanged");
        assert_eq!(edit_kind_options().len(), 8);
    }

    #[test]
    fn add_sends_no_key_and_rename_to_the_same_name_is_refused() {
        let mut sheet = ColumnSheet::add("s", "t");
        assert!(sheet.form_refusal().is_some(), "name needed");
        let ColumnOp::Add(d) = &mut sheet.op else {
            panic!()
        };
        d.name = "n".into();
        d.primary_key = true;
        let ColumnChangeRequest::Add { column } = sheet.request().unwrap() else {
            panic!()
        };
        assert!(!column.primary_key);
        let rename = ColumnSheet::rename("s", "t", "n");
        assert!(rename.form_refusal().unwrap().contains("already"));
        assert!(!ColumnSheet::add("s", "t").destructive());
        assert!(ColumnSheet::drop("s", "t", "n").destructive());
    }
}
