//! New Index and Drop Index.

use dbengine::Connection;
use dbengine::ops::ddl::{self, IndexChangeRequest, NewIndexRequest};

use super::{KeyRows, qualified};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IndexOp {
    Create {
        name: String,
        unique: bool,
        /// Offered only where the dialect names methods (`index_methods` non-empty).
        methods: Vec<String>,
        /// Index into `methods`; unused when there are none.
        method: usize,
        keys: KeyRows,
    },
    Drop {
        name: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexSheet {
    pub schema: String,
    pub relation: String,
    /// The table's columns, in table order: what the key rows choose from.
    pub columns: Vec<String>,
    pub op: IndexOp,
}

/// Drop Index is drawn disabled on the primary-key index; it is dropped by dropping the key.
pub fn can_drop(index: &dbconn::IndexInfo) -> bool {
    !index.is_primary
}

impl IndexSheet {
    pub fn create(schema: &str, relation: &str, columns: Vec<String>, methods: &[&str]) -> Self {
        let keys = KeyRows::new(columns.len());
        IndexSheet {
            schema: schema.into(),
            relation: relation.into(),
            columns,
            op: IndexOp::Create {
                name: String::new(),
                unique: false,
                methods: methods.iter().map(|m| m.to_string()).collect(),
                method: 0,
                keys,
            },
        }
    }

    pub fn drop(schema: &str, relation: &str, index: &dbconn::IndexInfo) -> Option<Self> {
        can_drop(index).then(|| IndexSheet {
            schema: schema.into(),
            relation: relation.into(),
            columns: Vec::new(),
            op: IndexOp::Drop {
                name: index.name.clone(),
            },
        })
    }

    pub fn title(&self) -> String {
        match self.op {
            IndexOp::Create { .. } => "New Index",
            IndexOp::Drop { .. } => "Drop Index",
        }
        .into()
    }

    pub fn what(&self) -> (String, String) {
        let table = qualified(&self.schema, &self.relation);
        match &self.op {
            IndexOp::Create { name, .. } => (
                if name.trim().is_empty() {
                    format!("{table} (unnamed)")
                } else {
                    format!("{table}.{}", name.trim())
                },
                "index (new)".into(),
            ),
            IndexOp::Drop { name } => (format!("{table}.{name}"), "index".into()),
        }
    }

    pub fn consequence(&self) -> String {
        match &self.op {
            IndexOp::Create { .. } => format!(
                "Builds the index by reading all of {}; on a large table that takes a while.",
                self.relation
            ),
            IndexOp::Drop { name } => format!(
                "Dropping {name} removes it for good; queries that used it get slower, and rebuilding it reads the whole table."
            ),
        }
    }

    pub fn destructive(&self) -> bool {
        matches!(self.op, IndexOp::Drop { .. })
    }

    pub fn apply_label(&self) -> &'static str {
        match self.op {
            IndexOp::Create { .. } => "Create",
            IndexOp::Drop { .. } => "Drop",
        }
    }

    /// Empty name and an unchosen column are answered here; a column chosen twice is the core's.
    pub fn form_refusal(&self) -> Option<String> {
        match &self.op {
            IndexOp::Create { name, keys, .. } => {
                if name.trim().is_empty() {
                    Some("The index needs a name.".into())
                } else {
                    keys.names(&self.columns).err()
                }
            }
            IndexOp::Drop { .. } => None,
        }
    }

    pub fn request(&self) -> Result<IndexChangeRequest, String> {
        if let Some(refusal) = self.form_refusal() {
            return Err(refusal);
        }
        Ok(match &self.op {
            IndexOp::Create {
                name,
                unique,
                methods,
                method,
                keys,
            } => IndexChangeRequest::Create {
                index: NewIndexRequest {
                    name: name.trim().to_owned(),
                    columns: keys.names(&self.columns)?,
                    unique: *unique,
                    method: methods.get(*method).cloned(),
                },
            },
            IndexOp::Drop { name } => IndexChangeRequest::Drop { name: name.clone() },
        })
    }

    pub async fn write(&self, conn: &Connection) -> dbconn::DbResult<String> {
        let request = self.request().map_err(dbconn::DbError::new)?;
        ddl::index_change(conn, &self.schema, &self.relation, &request).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index(name: &str, primary: bool) -> dbconn::IndexInfo {
        dbconn::IndexInfo {
            name: name.into(),
            columns: vec!["id".into()],
            is_unique: primary,
            is_primary: primary,
            method: "btree".into(),
            predicate: None,
        }
    }

    #[test]
    fn dropping_the_primary_key_index_is_not_offered() {
        assert!(!can_drop(&index("pk", true)));
        assert!(IndexSheet::drop("s", "t", &index("pk", true)).is_none());
        assert!(IndexSheet::drop("s", "t", &index("by_name", false)).is_some());
    }

    #[test]
    fn the_form_answers_name_and_unchosen_column() {
        let mut sheet = IndexSheet::create("s", "t", vec!["a".into(), "b".into()], &[]);
        assert_eq!(
            sheet.form_refusal().as_deref(),
            Some("The index needs a name.")
        );
        let IndexOp::Create { name, .. } = &mut sheet.op else {
            panic!()
        };
        *name = "ix".into();
        assert_eq!(
            sheet.form_refusal().as_deref(),
            Some("Choose a column for row 1.")
        );
        let IndexOp::Create { keys, .. } = &mut sheet.op else {
            panic!()
        };
        keys.set(0, Some(1));
        keys.add();
        keys.set(1, Some(1));
        // The same column twice is the core's to answer, not the form's.
        assert_eq!(sheet.form_refusal(), None);
        let IndexChangeRequest::Create { index } = sheet.request().unwrap() else {
            panic!()
        };
        assert_eq!(index.columns, vec!["b", "b"]);
        assert_eq!(index.method, None);
    }
}
