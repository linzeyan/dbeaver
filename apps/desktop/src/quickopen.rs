//! QuickOpen (⇧⌘O): one palette over the whole window.
//!
//! Items come from what is already in memory — the relations each tab's navigator has loaded,
//! the other tabs, the favorites for the front tab's scheme — and nothing is fetched. A schema
//! nobody has expanded has no relations here, and that is the answer, not a gap to fill with a
//! query per keystroke. Ranking is `state::quickopen`.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use slint::{ComponentHandle, ModelRc, Timer, VecModel};

use crate::app::{AppWindow, QoRow, QuickOpenUi, Shell};
use crate::page::badge;
use crate::state::TabId;
use crate::state::navigator::SelectedObject;
use crate::state::quickopen::{self, Item, ItemKind};

#[derive(Default)]
pub(crate) struct Controller {
    items: RefCell<Vec<Item>>,
    shown: RefCell<Vec<Item>>,
    needle: RefCell<String>,
    serial: std::cell::Cell<i32>,
}

/// Every item the palette can offer right now.
fn collect(shell: &Shell) -> Vec<Item> {
    let state = shell.state.borrow();
    let show_system = state.show_system;
    let front = state.tabs.active();
    let mut out = Vec::new();
    // A session shared by several tabs is listed once, under the first of them.
    let mut seen = std::collections::HashSet::new();
    for (tab, session) in state.tabs_with_sessions() {
        if !seen.insert(session.id) {
            continue;
        }
        let is_front = session.id == front.session;
        let scheme = session
            .conn
            .as_ref()
            .map(|c| c.scheme().to_owned())
            .unwrap_or_default();
        // Empty for the front tab: that is what sorts its rows first.
        let connection = if is_front {
            String::new()
        } else {
            session.title.clone()
        };
        for r in session.nav.loaded_relations(show_system) {
            out.push(Item {
                kind: ItemKind::Relation,
                // The tab in front stays in front; another connection is brought to its first tab.
                tab: Some(if is_front { front.id.0 } else { tab.id.0 }),
                schema: r.schema.clone(),
                name: r.name.clone(),
                sql: String::new(),
                id: String::new(),
                connection: connection.clone(),
                scheme: scheme.clone(),
                relation_kind: Some(r.kind),
            });
        }
        // The front tab is not itself an item: selecting it would do nothing.
        if !is_front {
            out.push(Item {
                kind: ItemKind::Connection,
                tab: Some(tab.id.0),
                schema: String::new(),
                name: session.title.clone(),
                sql: String::new(),
                id: String::new(),
                connection: session.title.clone(),
                scheme: scheme.clone(),
                relation_kind: None,
            });
        }
    }
    if let Some(conn) = &state.active_session().conn {
        for f in shell.favorites.borrow().for_scheme(conn.scheme()) {
            out.push(Item {
                kind: ItemKind::Favorite,
                tab: None,
                schema: String::new(),
                name: f.name.clone(),
                sql: f.text.clone(),
                id: f.id.clone(),
                connection: String::new(),
                scheme: String::new(),
                relation_kind: None,
            });
        }
    }
    out
}

fn row(item: &Item, needle: &str) -> QoRow {
    let chars: Vec<char> = item.name.chars().collect();
    let (pre, hit, post) = match quickopen::matched(&item.name, needle) {
        Some((a, b)) if b <= chars.len() => (
            chars[..a].iter().collect::<String>(),
            chars[a..b].iter().collect::<String>(),
            chars[b..].iter().collect::<String>(),
        ),
        _ => (item.name.clone(), String::new(), String::new()),
    };
    QoRow {
        pre: pre.into(),
        hit: hit.into(),
        post: post.into(),
        detail: match item.kind {
            ItemKind::Relation => item.schema.clone(),
            ItemKind::Connection => String::new(),
            ItemKind::Favorite => item.sql.split_whitespace().collect::<Vec<_>>().join(" "),
        }
        .into(),
        tag: if item.kind == ItemKind::Favorite {
            "Favorite"
        } else {
            ""
        }
        .into(),
        // Rows in the front tab and favorites name no connection.
        connection: if item.kind == ItemKind::Relation {
            item.connection.clone()
        } else {
            String::new()
        }
        .into(),
        badge: if item.scheme.is_empty()
            || (item.kind == ItemKind::Relation && item.connection.is_empty())
        {
            String::new()
        } else {
            badge(&item.scheme)
        }
        .into(),
    }
}

fn footer(count: usize) -> String {
    format!(
        "{count} item{}   ↑↓ move · Enter open · Esc close",
        if count == 1 { "" } else { "s" }
    )
}

fn refilter(shell: &Shell) {
    let Some(ui) = shell.ui.upgrade() else { return };
    let c = &shell.quickopen;
    let needle = c.needle.borrow().clone();
    let shown = quickopen::ranked(&c.items.borrow(), &needle);
    let g = ui.global::<QuickOpenUi>();
    g.set_rows(ModelRc::new(VecModel::from(
        shown.iter().map(|i| row(i, &needle)).collect::<Vec<_>>(),
    )));
    g.set_footer(footer(shown.len()).into());
    g.set_selected(if shown.is_empty() { -1 } else { 0 });
    *c.shown.borrow_mut() = shown;
}

fn open(shell: &Rc<Shell>) {
    let Some(ui) = shell.ui.upgrade() else { return };
    let c = &shell.quickopen;
    *c.items.borrow_mut() = collect(shell);
    c.needle.borrow_mut().clear();
    c.serial.set(c.serial.get() + 1);
    refilter(shell);
    let g = ui.global::<QuickOpenUi>();
    g.set_serial(c.serial.get());
    g.set_open(true);
}

fn close(shell: &Shell) {
    if let Some(ui) = shell.ui.upgrade() {
        ui.global::<QuickOpenUi>().set_open(false);
    }
}

fn accept(shell: &Rc<Shell>, index: i32) {
    let Some(item) = usize::try_from(index)
        .ok()
        .and_then(|i| shell.quickopen.shown.borrow().get(i).cloned())
    else {
        return;
    };
    close(shell);
    match item.kind {
        ItemKind::Connection => {
            if let Some(tab) = item.tab {
                shell.update(|s| s.tabs.activate(TabId(tab)));
            }
        }
        ItemKind::Relation => {
            let (Some(tab), Some(kind)) = (item.tab, item.relation_kind) else {
                return;
            };
            shell.update(|s| s.tabs.activate(TabId(tab)));
            let object = SelectedObject::Relation {
                schema: item.schema,
                name: item.name,
                kind,
            };
            shell.update(|s| {
                let session = s.tabs.active().session;
                s.open_object(session, object);
            });
        }
        ItemKind::Favorite => {
            shell.update(|s| {
                s.show_query();
            });
            let text = item.sql;
            // After the render that builds the editor, which only exists on the Query view.
            let shell = shell.clone();
            Timer::single_shot(Duration::ZERO, move || {
                crate::editor_ui::insert_at_caret(&shell, &text)
            });
        }
    }
}

pub fn wire(ui: &AppWindow, shell: &Rc<Shell>) {
    let g = ui.global::<QuickOpenUi>();
    g.on_show({
        let shell = shell.clone();
        move || open(&shell)
    });
    g.on_query_edited({
        let shell = shell.clone();
        move |t| {
            *shell.quickopen.needle.borrow_mut() = t.to_string();
            refilter(&shell);
        }
    });
    g.on_move({
        let shell = shell.clone();
        move |delta| {
            let Some(ui) = shell.ui.upgrade() else { return };
            let g = ui.global::<QuickOpenUi>();
            let n = shell.quickopen.shown.borrow().len() as i32;
            if n > 0 {
                g.set_selected((g.get_selected() + delta).clamp(0, n - 1));
            }
        }
    });
    g.on_accept({
        let shell = shell.clone();
        move |i| accept(&shell, i)
    });
    g.on_close({
        let shell = shell.clone();
        move || close(&shell)
    });
}
