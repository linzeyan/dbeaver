//! New Foreign Key, New Check, New Unique and Drop Constraint.

use dbddl::ReferentialAction;
use dbengine::Connection;
use dbengine::ops::ddl::{
    self, ConstraintChangeRequest, ConstraintSortRequest, NewConstraintRequest,
};

use super::{KeyRows, qualified};

/// The five rules, in the order of the ON DELETE / ON UPDATE pickers.
pub const ACTIONS: [(ReferentialAction, &str); 5] = [
    (ReferentialAction::NoAction, "NO ACTION"),
    (ReferentialAction::Restrict, "RESTRICT"),
    (ReferentialAction::Cascade, "CASCADE"),
    (ReferentialAction::SetNull, "SET NULL"),
    (ReferentialAction::SetDefault, "SET DEFAULT"),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConstraintOp {
    ForeignKey {
        name: String,
        /// This table's columns, in order.
        keys: KeyRows,
        /// The referenced column typed beside each key row; same length as `keys.rows`.
        other_columns: Vec<String>,
        other_schema: String,
        other_table: String,
        /// Indexes into [`ACTIONS`].
        on_delete: usize,
        on_update: usize,
    },
    Check {
        name: String,
        /// Sent as typed.
        expression: String,
    },
    Unique {
        name: String,
        keys: KeyRows,
    },
    Drop {
        name: String,
        sort: ConstraintSortRequest,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConstraintSheet {
    pub schema: String,
    pub relation: String,
    pub columns: Vec<String>,
    pub op: ConstraintOp,
}

impl ConstraintSheet {
    fn of(schema: &str, relation: &str, columns: Vec<String>, op: ConstraintOp) -> Self {
        ConstraintSheet {
            schema: schema.into(),
            relation: relation.into(),
            columns,
            op,
        }
    }

    pub fn foreign_key(schema: &str, relation: &str, columns: Vec<String>) -> Self {
        let keys = KeyRows::new(columns.len());
        Self::of(
            schema,
            relation,
            columns,
            ConstraintOp::ForeignKey {
                name: String::new(),
                keys,
                other_columns: vec![String::new()],
                // Prefilled with this table's schema: the usual place the other table lives.
                other_schema: schema.into(),
                other_table: String::new(),
                on_delete: 0,
                on_update: 0,
            },
        )
    }

    pub fn check(schema: &str, relation: &str, columns: Vec<String>) -> Self {
        Self::of(
            schema,
            relation,
            columns,
            ConstraintOp::Check {
                name: String::new(),
                expression: String::new(),
            },
        )
    }

    pub fn unique(schema: &str, relation: &str, columns: Vec<String>) -> Self {
        let keys = KeyRows::new(columns.len());
        Self::of(
            schema,
            relation,
            columns,
            ConstraintOp::Unique {
                name: String::new(),
                keys,
            },
        )
    }

    pub fn drop(schema: &str, relation: &str, name: &str, sort: ConstraintSortRequest) -> Self {
        Self::of(
            schema,
            relation,
            Vec::new(),
            ConstraintOp::Drop {
                name: name.into(),
                sort,
            },
        )
    }

    /// Add a key row (and, for a foreign key, the referenced-column box beside it).
    pub fn add_row(&mut self) {
        match &mut self.op {
            ConstraintOp::ForeignKey {
                keys,
                other_columns,
                ..
            } => {
                keys.add();
                other_columns.resize(keys.rows.len(), String::new());
            }
            ConstraintOp::Unique { keys, .. } => keys.add(),
            _ => {}
        }
    }

    pub fn remove_row(&mut self, index: usize) {
        match &mut self.op {
            ConstraintOp::ForeignKey {
                keys,
                other_columns,
                ..
            } => {
                let before = keys.rows.len();
                keys.remove(index);
                if keys.rows.len() < before {
                    other_columns.remove(index);
                }
            }
            ConstraintOp::Unique { keys, .. } => keys.remove(index),
            _ => {}
        }
    }

    pub fn keys(&self) -> Option<&KeyRows> {
        match &self.op {
            ConstraintOp::ForeignKey { keys, .. } | ConstraintOp::Unique { keys, .. } => Some(keys),
            _ => None,
        }
    }

    pub fn title(&self) -> String {
        match &self.op {
            ConstraintOp::ForeignKey { .. } => "New Foreign Key",
            ConstraintOp::Check { .. } => "New Check Constraint",
            ConstraintOp::Unique { .. } => "New Unique Constraint",
            ConstraintOp::Drop { .. } => "Drop Constraint",
        }
        .into()
    }

    fn name(&self) -> &str {
        match &self.op {
            ConstraintOp::ForeignKey { name, .. }
            | ConstraintOp::Check { name, .. }
            | ConstraintOp::Unique { name, .. }
            | ConstraintOp::Drop { name, .. } => name,
        }
    }

    pub fn what(&self) -> (String, String) {
        let table = qualified(&self.schema, &self.relation);
        let name = self.name().trim();
        match &self.op {
            ConstraintOp::Drop { .. } => (format!("{table}.{name}"), "constraint".into()),
            _ => (
                if name.is_empty() {
                    format!("{table} (unnamed)")
                } else {
                    format!("{table}.{name}")
                },
                "constraint (new)".into(),
            ),
        }
    }

    pub fn consequence(&self) -> String {
        match &self.op {
            ConstraintOp::ForeignKey { .. } => format!(
                "Adds the key to {}; the server checks every row already there, and refuses if one has no match.",
                self.relation
            ),
            ConstraintOp::Check { .. } => format!(
                "Adds the check to {}; the server checks every row already there, and refuses if one fails it.",
                self.relation
            ),
            ConstraintOp::Unique { .. } => format!(
                "Adds the constraint to {} and builds the index behind it; the server refuses if rows already repeat.",
                self.relation
            ),
            ConstraintOp::Drop { name, .. } => format!(
                "Dropping {name} stops it being enforced at once; rows that arrive while it is gone may stop it being added back."
            ),
        }
    }

    pub fn destructive(&self) -> bool {
        matches!(self.op, ConstraintOp::Drop { .. })
    }

    pub fn apply_label(&self) -> &'static str {
        match self.op {
            ConstraintOp::Drop { .. } => "Drop",
            _ => "Add",
        }
    }

    pub fn form_refusal(&self) -> Option<String> {
        if !self.destructive() && self.name().trim().is_empty() {
            return Some("The constraint needs a name.".into());
        }
        match &self.op {
            ConstraintOp::ForeignKey {
                keys,
                other_columns,
                other_table,
                ..
            } => {
                if let Err(e) = keys.names(&self.columns) {
                    return Some(e);
                }
                if other_table.trim().is_empty() {
                    return Some("Name the table the key points at.".into());
                }
                other_columns
                    .iter()
                    .position(|c| c.trim().is_empty())
                    .map(|i| format!("Name the referenced column for row {}.", i + 1))
            }
            ConstraintOp::Check { expression, .. } => expression
                .trim()
                .is_empty()
                .then(|| "Type the condition the check enforces.".into()),
            ConstraintOp::Unique { keys, .. } => keys.names(&self.columns).err(),
            ConstraintOp::Drop { .. } => None,
        }
    }

    pub fn request(&self) -> Result<ConstraintChangeRequest, String> {
        if let Some(refusal) = self.form_refusal() {
            return Err(refusal);
        }
        Ok(match &self.op {
            ConstraintOp::ForeignKey {
                name,
                keys,
                other_columns,
                other_schema,
                other_table,
                on_delete,
                on_update,
            } => ConstraintChangeRequest::Create {
                constraint: NewConstraintRequest::ForeignKey {
                    name: name.trim().to_owned(),
                    columns: keys.names(&self.columns)?,
                    other_schema: other_schema.trim().to_owned(),
                    other_table: other_table.trim().to_owned(),
                    other_columns: other_columns.iter().map(|c| c.trim().to_owned()).collect(),
                    on_delete: Some(ACTIONS[*on_delete.min(&4)].0.word().to_owned()),
                    on_update: Some(ACTIONS[*on_update.min(&4)].0.word().to_owned()),
                },
            },
            ConstraintOp::Check { name, expression } => ConstraintChangeRequest::Create {
                constraint: NewConstraintRequest::Check {
                    name: name.trim().to_owned(),
                    // As typed.
                    expression: expression.clone(),
                },
            },
            ConstraintOp::Unique { name, keys } => ConstraintChangeRequest::Create {
                constraint: NewConstraintRequest::Unique {
                    name: name.trim().to_owned(),
                    columns: keys.names(&self.columns)?,
                },
            },
            ConstraintOp::Drop { name, sort } => ConstraintChangeRequest::Drop {
                name: name.clone(),
                sort: *sort,
            },
        })
    }

    pub async fn write(&self, conn: &Connection) -> dbconn::DbResult<String> {
        let request = self.request().map_err(dbconn::DbError::new)?;
        ddl::constraint_change(conn, &self.schema, &self.relation, &request).await
    }
}

/// The sort a listed constraint is dropped as; `None` for the kinds this build cannot drop.
pub fn sort_of(kind: dbconn::ConstraintKind) -> Option<ConstraintSortRequest> {
    match kind {
        dbconn::ConstraintKind::Check => Some(ConstraintSortRequest::Check),
        dbconn::ConstraintKind::Unique => Some(ConstraintSortRequest::Unique),
        dbconn::ConstraintKind::Exclude | dbconn::ConstraintKind::Other => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cols() -> Vec<String> {
        vec!["a".into(), "b".into()]
    }

    #[test]
    fn a_check_is_sent_as_typed() {
        let mut sheet = ConstraintSheet::check("s", "t", cols());
        assert!(sheet.form_refusal().is_some());
        let ConstraintOp::Check { name, expression } = &mut sheet.op else {
            panic!()
        };
        *name = "pos".into();
        *expression = "  a > 0 ".into();
        let ConstraintChangeRequest::Create {
            constraint: NewConstraintRequest::Check { expression, .. },
        } = sheet.request().unwrap()
        else {
            panic!()
        };
        assert_eq!(expression, "  a > 0 ");
    }

    #[test]
    fn foreign_key_rows_stay_paired_and_the_last_stays() {
        let mut sheet = ConstraintSheet::foreign_key("s", "t", cols());
        sheet.add_row();
        let ConstraintOp::ForeignKey {
            keys,
            other_columns,
            ..
        } = &sheet.op
        else {
            panic!()
        };
        assert_eq!((keys.rows.len(), other_columns.len()), (2, 2));
        assert!(!keys.can_add());
        sheet.remove_row(0);
        sheet.remove_row(0);
        let ConstraintOp::ForeignKey {
            keys,
            other_columns,
            ..
        } = &sheet.op
        else {
            panic!()
        };
        assert_eq!((keys.rows.len(), other_columns.len()), (1, 1));
    }

    #[test]
    fn a_foreign_key_names_its_rules_in_the_core_spelling() {
        let mut sheet = ConstraintSheet::foreign_key("s", "t", cols());
        let ConstraintOp::ForeignKey {
            name,
            keys,
            other_columns,
            other_table,
            on_delete,
            ..
        } = &mut sheet.op
        else {
            panic!()
        };
        *name = "fk".into();
        keys.set(0, Some(0));
        other_columns[0] = "id".into();
        *other_table = "parent".into();
        *on_delete = 2;
        let ConstraintChangeRequest::Create {
            constraint:
                NewConstraintRequest::ForeignKey {
                    on_delete,
                    on_update,
                    columns,
                    ..
                },
        } = sheet.request().unwrap()
        else {
            panic!()
        };
        assert_eq!(on_delete.as_deref(), Some("cascade"));
        assert_eq!(on_update.as_deref(), Some("no_action"));
        assert_eq!(columns, vec!["a"]);
        for (action, _) in ACTIONS {
            assert_eq!(ReferentialAction::parse(action.word()).unwrap(), action);
        }
    }

    #[test]
    fn drop_is_destructive_and_needs_no_form() {
        let sheet = ConstraintSheet::drop("s", "t", "u", ConstraintSortRequest::Unique);
        assert!(sheet.destructive());
        assert_eq!(sheet.form_refusal(), None);
        assert_eq!(sort_of(dbconn::ConstraintKind::Exclude), None);
    }
}
