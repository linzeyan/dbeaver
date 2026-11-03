//! `<config dir>/dbclient/favorites.json`: statements saved under a name, each for one
//! connection scheme.

use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{set_aside, write_atomic};

const VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Favorite {
    pub id: String,
    pub name: String,
    pub scheme: String,
    pub text: String,
}

#[derive(Serialize, Deserialize)]
struct File {
    version: u32,
    favorites: Vec<Favorite>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Favorites {
    items: Vec<Favorite>,
}

impl Favorites {
    pub fn all(&self) -> &[Favorite] {
        &self.items
    }

    /// The favorites written for `scheme`, in the order they were saved.
    pub fn for_scheme(&self, scheme: &str) -> Vec<&Favorite> {
        self.items.iter().filter(|f| f.scheme == scheme).collect()
    }

    /// Saves `text` as `name` (trimmed). `None` for a blank name or blank text.
    pub fn add(&mut self, name: &str, scheme: &str, text: &str) -> Option<String> {
        let name = name.trim();
        if name.is_empty() || text.trim().is_empty() {
            return None;
        }
        let id = uuid::Uuid::new_v4().to_string();
        self.items.push(Favorite {
            id: id.clone(),
            name: name.into(),
            scheme: scheme.into(),
            text: text.into(),
        });
        Some(id)
    }

    /// False for a blank name or an id that is gone.
    pub fn rename(&mut self, id: &str, name: &str) -> bool {
        let name = name.trim();
        if name.is_empty() {
            return false;
        }
        match self.items.iter_mut().find(|f| f.id == id) {
            Some(f) => {
                f.name = name.into();
                true
            }
            None => false,
        }
    }

    pub fn delete(&mut self, id: &str) -> bool {
        let before = self.items.len();
        self.items.retain(|f| f.id != id);
        self.items.len() != before
    }
}

pub fn file_path(dir: &Path) -> PathBuf {
    dir.join("dbclient").join("favorites.json")
}

pub fn load(dir: &Path) -> Favorites {
    let path = file_path(dir);
    let Ok(bytes) = std::fs::read(&path) else {
        return Favorites::default();
    };
    match serde_json::from_slice::<File>(&bytes) {
        Ok(file) if file.version <= VERSION => Favorites {
            items: file.favorites,
        },
        Ok(_) => Favorites::default(),
        Err(_) => {
            set_aside(&path);
            Favorites::default()
        }
    }
}

pub fn save(dir: &Path, favorites: &Favorites) -> io::Result<()> {
    let file = File {
        version: VERSION,
        favorites: favorites.items.clone(),
    };
    let mut bytes = serde_json::to_vec_pretty(&file).map_err(io::Error::other)?;
    bytes.push(b'\n');
    write_atomic(&file_path(dir), &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_is_filtered_by_scheme() {
        let mut f = Favorites::default();
        f.add("a", "sqlite", "SELECT 1").unwrap();
        f.add("b", "postgres", "SELECT 2").unwrap();
        f.add("c", "sqlite", "SELECT 3").unwrap();
        let names: Vec<_> = f
            .for_scheme("sqlite")
            .iter()
            .map(|f| f.name.as_str())
            .collect();
        assert_eq!(names, ["a", "c"]);
        assert!(f.for_scheme("mysql").is_empty());
    }

    #[test]
    fn blank_names_and_texts_are_refused() {
        let mut f = Favorites::default();
        assert!(f.add("  ", "sqlite", "SELECT 1").is_none());
        assert!(f.add("x", "sqlite", " \n").is_none());
        let id = f.add("  x  ", "sqlite", "SELECT 1").unwrap();
        assert_eq!(f.all()[0].name, "x");
        assert!(!f.rename(&id, " "));
        assert!(f.rename(&id, "y"));
        assert!(!f.rename("nope", "z"));
        assert_eq!(f.all()[0].name, "y");
        assert!(f.delete(&id));
        assert!(!f.delete(&id));
        assert!(f.all().is_empty());
    }

    #[test]
    fn it_survives_a_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let mut f = Favorites::default();
        f.add("fr", "sqlite", "SELECT 'é 😀'").unwrap();
        save(dir.path(), &f).unwrap();
        assert_eq!(load(dir.path()), f);
        std::fs::write(file_path(dir.path()), "[").unwrap();
        assert!(load(dir.path()).all().is_empty());
        assert!(dir.path().join("dbclient/favorites.json.corrupt").exists());
    }
}
