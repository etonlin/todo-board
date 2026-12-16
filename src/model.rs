use crate::codex::{Conversation, Status};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Theme {
    #[default]
    Glass,
    Graphite,
}

impl Theme {
    pub fn label(self) -> &'static str {
        match self {
            Self::Glass => "雾清玻璃",
            Self::Graphite => "石墨侧栏",
        }
    }
}

impl Theme {
    pub fn default_width(self) -> i32 {
        match self {
            Self::Glass => 335,
            Self::Graphite => 294,
        }
    }
}

pub const MIN_WIDTH: i32 = 208;
pub const MAX_WIDTH: i32 = 1200;
pub const MIN_FONT_SIZE: i32 = 12;
pub const MAX_FONT_SIZE: i32 = 28;
pub const MIN_ROW_SPACING: i32 = 0;
pub const MAX_ROW_SPACING: i32 = 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Typography {
    pub font_size: i32,
    pub row_spacing: i32,
}

impl Default for Typography {
    fn default() -> Self {
        Self {
            font_size: 14,
            row_spacing: 7,
        }
    }
}

impl Typography {
    pub fn new(font_size: i32, row_spacing: i32) -> Self {
        Self {
            font_size: font_size.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE),
            row_spacing: row_spacing.clamp(MIN_ROW_SPACING, MAX_ROW_SPACING),
        }
    }

    pub fn row_height(self) -> i32 {
        (self.font_size + 10).max(24) + self.row_spacing
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Todo {
    pub id: u64,
    pub text: String,
    pub attached: Vec<Conversation>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Archived {
    pub todo: Todo,
    pub archived_at: i64,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub todos: Vec<Todo>,
    pub archived: Vec<Archived>,
    pub theme: Theme,
    pub position: Option<(i32, i32)>,
    pub width: Option<i32>,
    pub typography: Typography,
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    acknowledged: HashMap<String, Option<String>>,
    next_id: u64,
}

pub fn state_path() -> io::Result<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .map(|v| PathBuf::from(v).join("TodoBoard").join("state.json"))
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "LOCALAPPDATA is not set"))
}

impl State {
    pub fn load(path: &Path) -> io::Result<Self> {
        let mut state: Self = match fs::read(path) {
            Ok(data) => serde_json::from_slice(&data).map_err(io::Error::other)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Self::default(),
            Err(e) => return Err(e),
        };
        state.width = state.width.map(|n| n.clamp(MIN_WIDTH, MAX_WIDTH));
        state.typography =
            Typography::new(state.typography.font_size, state.typography.row_spacing);
        // The archived values are historical; only live attachments need resetting.
        for conversation in state.todos.iter_mut().flat_map(|t| &mut t.attached) {
            conversation.status = Status::Unknown;
        }
        state.next_id = state.next_id.max(
            state
                .todos
                .iter()
                .chain(state.archived.iter().map(|x| &x.todo))
                .map(|x| x.id)
                .max()
                .unwrap_or_default(),
        );
        Ok(state)
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        let dir = path
            .parent()
            .ok_or_else(|| io::Error::other("missing parent"))?;
        fs::create_dir_all(dir)?;
        let temporary = path.with_extension("json.tmp");
        let mut handle = fs::File::create(&temporary)?;
        handle.write_all(&serde_json::to_vec(self).map_err(io::Error::other)?)?;
        handle.sync_all()?;
        drop(handle);
        // std uses replacement semantics on Windows as well; never delete the old file first.
        if let Err(e) = fs::rename(&temporary, path) {
            let _ = fs::remove_file(temporary);
            return Err(e);
        }
        Ok(())
    }

    pub fn add(&mut self, text: &str) -> bool {
        let text = text.trim();
        if text.is_empty() {
            return false;
        }
        self.next_id += 1;
        self.todos.insert(
            0,
            Todo {
                id: self.next_id,
                text: text.to_owned(),
                attached: vec![],
            },
        );
        true
    }

    pub fn rename(&mut self, id: u64, text: &str) -> bool {
        let text = text.trim();
        if text.is_empty() {
            return false;
        }
        let Some(todo) = self.todos.iter_mut().find(|todo| todo.id == id) else {
            return false;
        };
        if todo.text == text {
            return false;
        }
        todo.text = text.to_owned();
        true
    }

    pub fn detach(&mut self, conversation: &str) -> bool {
        let mut changed = false;
        for todo in &mut self.todos {
            let old_len = todo.attached.len();
            todo.attached.retain(|c| c.id != conversation);
            changed |= todo.attached.len() != old_len;
        }
        changed
    }

    pub fn attach(&mut self, destination: u64, conversation: Conversation) -> bool {
        let Some(target) = self.todos.iter().position(|t| t.id == destination) else {
            return false;
        };
        if self.todos[target]
            .attached
            .iter()
            .any(|c| c.id == conversation.id)
        {
            return false;
        }
        self.detach(&conversation.id);
        self.todos[target].attached.push(conversation);
        true
    }

    pub fn archive(&mut self, id: u64) -> bool {
        let Some(index) = self.todos.iter().position(|t| t.id == id) else {
            return false;
        };
        self.archived.insert(
            0,
            Archived {
                todo: self.todos.remove(index),
                archived_at: SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs() as i64,
            },
        );
        true
    }

    pub fn restore(&mut self, id: u64) -> bool {
        let Some(index) = self.archived.iter().position(|a| a.todo.id == id) else {
            return false;
        };
        let mut todo = self.archived.remove(index).todo;
        todo.attached.clear();
        self.todos.insert(0, todo);
        true
    }

    pub fn acknowledge(&mut self, conversation: &Conversation) -> bool {
        if self.acknowledged.contains_key(&conversation.id) {
            return false;
        }
        self.acknowledged
            .insert(conversation.id.clone(), conversation.lifecycle.clone());
        true
    }

    pub fn display_status(&self, conversation: &Conversation) -> Status {
        if self.acknowledged.contains_key(&conversation.id) {
            Status::Unknown
        } else {
            conversation.status
        }
    }

    // Cache title updates while retaining attachments absent from the current feed.
    pub fn refresh(&mut self, feed: &[Conversation]) -> bool {
        let by_id: HashMap<_, _> = feed.iter().map(|c| (c.id.as_str(), c)).collect();
        let previous = self.acknowledged.len();
        self.acknowledged.retain(|id, acknowledged| {
            let current = by_id.get(id.as_str()).and_then(|c| c.lifecycle.as_ref());
            current.is_none() || current == acknowledged.as_ref()
        });
        let mut persistent_changed = self.acknowledged.len() != previous;
        for c in self.todos.iter_mut().flat_map(|t| &mut t.attached) {
            if let Some(&replacement) = by_id.get(c.id.as_str()) {
                persistent_changed |= c.title != replacement.title;
                c.clone_from(replacement);
            } else {
                c.status = Status::Unknown;
            }
        }
        persistent_changed
    }

    pub fn free_rows<'a>(&self, feed: &'a [Conversation]) -> Vec<&'a Conversation> {
        let attached: HashSet<_> = self
            .todos
            .iter()
            .flat_map(|t| &t.attached)
            .map(|c| c.id.as_str())
            .collect();
        let mut rows: Vec<_> = feed
            .iter()
            .filter(|c| !attached.contains(c.id.as_str()))
            .collect();
        let priority = |c: &Conversation| match self.display_status(c) {
            Status::Running => 0,
            Status::Finished => 1,
            Status::Unknown => 2,
        };
        rows.sort_unstable_by(|a, b| {
            priority(a)
                .cmp(&priority(b))
                .then_with(|| b.activity.cmp(&a.activity))
                .then_with(|| a.id.cmp(&b.id))
        });
        let unacknowledged = rows.iter().take_while(|c| priority(c) < 2).count();
        rows.truncate(unacknowledged.max(4));
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn c(id: u8, status: Status) -> Conversation {
        Conversation {
            id: id.to_string(),
            title: format!("对话 {id}"),
            status,
            activity: i64::from(id),
            lifecycle: Some(format!("{id}:start")),
        }
    }
    #[test]
    fn running_and_finished_are_not_capped() {
        let s = State::default();
        let mut feed: Vec<_> = (1..=5).map(|i| c(i, Status::Running)).collect();
        feed.extend((6..=10).map(|i| c(i, Status::Finished)));
        feed.push(c(11, Status::Unknown));
        let shown: Vec<_> = s
            .free_rows(&feed)
            .into_iter()
            .map(|c| c.id.as_str())
            .collect();
        assert_eq!(shown, ["5", "4", "3", "2", "1", "10", "9", "8", "7", "6"]);
    }

    #[test]
    fn acknowledged_rows_only_fill_vacancies_by_recency() {
        let mut s = State::default();
        s.add("first");
        let feed = [
            c(1, Status::Running),
            c(2, Status::Running),
            c(3, Status::Finished),
            c(4, Status::Finished),
            c(5, Status::Unknown),
            c(6, Status::Finished),
        ];
        let shown = |s: &State| -> Vec<&str> {
            s.free_rows(&feed)
                .into_iter()
                .map(|c| c.id.as_str())
                .collect()
        };
        assert_eq!(shown(&s), ["2", "1", "6", "4", "3"]);
        assert!(s.acknowledge(&feed[5]));
        assert_eq!(shown(&s), ["2", "1", "4", "3"]);
        assert!(s.acknowledge(&feed[2]));
        assert_eq!(shown(&s), ["2", "1", "4", "6"]);
        assert!(s.attach(s.todos[0].id, feed[3].clone()));
        assert_eq!(shown(&s), ["2", "1", "6", "5"]);
    }
    #[test]
    fn moves_archives_and_restores_without_reattaching() {
        let mut s = State::default();
        s.add("旧");
        s.add("新");
        let (a, b) = (s.todos[1].id, s.todos[0].id);
        let conversation = c(1, Status::Running);
        assert!(s.attach(a, conversation.clone()));
        assert!(s.attach(b, conversation.clone()));
        assert!(s.todos[1].attached.is_empty());
        assert!(s.archive(b));
        assert_eq!(s.archived[0].todo.attached[0].id, "1");
        assert_eq!(s.free_rows(std::slice::from_ref(&conversation)).len(), 1);
        assert!(s.attach(a, conversation));
        assert!(s.restore(b));
        assert!(s.todos[0].attached.is_empty());
        assert_eq!(s.todos[1].attached.len(), 1);
    }
    #[test]
    fn rename_keeps_id_order_and_attachment() {
        let mut s = State::default();
        s.add("修改前");
        let id = s.todos[0].id;
        s.attach(id, c(7, Status::Running));
        s.add("顶部");
        assert!(!s.rename(id, "  \t"));
        assert!(!s.rename(id + 900, "无效"));
        assert!(s.rename(id, " 修改后 "));
        assert_eq!(s.todos[1].id, id);
        assert_eq!(s.todos[1].text, "修改后");
        assert_eq!(s.todos[1].attached[0].id, "7");
    }

    #[test]
    fn legacy_layout_defaults_and_preference_limits() {
        let s: State = serde_json::from_str(r#"{"theme":"Graphite","todos":[]}"#).unwrap();
        assert_eq!(s.width, None);
        assert_eq!(s.theme.default_width(), 294);
        assert_eq!(s.typography, Typography::new(14, 7));
        assert_eq!(s.typography.row_height(), 31);
        assert_eq!(Typography::new(999, -5), Typography::new(28, 0));
    }

    #[test]
    fn acknowledgement_follows_the_lifecycle_not_progress_or_arrangement() {
        let mut s = State::default();
        let mut chat = c(3, Status::Running);
        let other = c(4, Status::Finished);
        assert!(s.acknowledge(&chat));
        assert!(!s.acknowledge(&chat));
        assert_eq!(s.display_status(&chat), Status::Unknown);
        assert_eq!(s.display_status(&other), Status::Finished);
        assert_eq!(chat.status, Status::Running);
        s.add("任务");
        let todo = s.todos[0].id;
        s.attach(todo, chat.clone());
        chat.title = "重命名".into();
        chat.activity += 100;
        s.refresh(&[chat.clone(), other.clone()]);
        assert_eq!(s.display_status(&s.todos[0].attached[0]), Status::Unknown);
        assert!(s.detach(&chat.id));
        let mut s: State = serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
        assert!(!s.refresh(&[]));
        assert!(!s.refresh(&[chat.clone(), other.clone()]));
        assert_eq!(s.display_status(&chat), Status::Unknown);
        chat.status = Status::Finished;
        chat.lifecycle = Some("3:end".into());
        assert!(s.refresh(&[chat.clone(), other]));
        assert_eq!(s.display_status(&chat), Status::Finished);
        assert!(s.acknowledge(&chat));
        chat.status = Status::Running;
        chat.lifecycle = Some("3:next-start".into());
        assert!(s.refresh(std::slice::from_ref(&chat)));
        assert_eq!(s.display_status(&chat), Status::Running);
    }

    #[test]
    fn round_trip_replaces_existing_state_and_keeps_attached_title() {
        let dir = std::env::temp_dir().join(format!(
            "todo-board-model-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = dir.join("state.json");
        let mut s = State::load(&path).unwrap();
        assert!(!s.add(" \t"));
        s.add(" 新待办 ");
        s.attach(s.todos[0].id, c(2, Status::Running));
        s.save(&path).unwrap();
        s.theme = Theme::Graphite;
        s.width = Some(450);
        s.typography = Typography::new(22, 12);
        s.save(&path).unwrap();
        let loaded = State::load(&path).unwrap();
        assert_eq!(loaded.theme, Theme::Graphite);
        assert_eq!(loaded.width, Some(450));
        assert_eq!(loaded.typography, Typography::new(22, 12));
        assert_eq!(loaded.todos[0].text, "新待办");
        assert_eq!(loaded.todos[0].attached[0].title, "对话 2");
        assert_eq!(loaded.todos[0].attached[0].status, Status::Unknown);
        fs::remove_dir_all(dir).unwrap();
    }
}
