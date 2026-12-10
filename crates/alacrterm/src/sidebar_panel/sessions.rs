//! 已保存会话记录的状态管理，入口 [`SessionsState`]，记录持久化到 `config/sessions.json`。

use gpui::{Context, SharedString, Window};

use crate::terminal_panel::SessionRequest;

use session::{SessionEntry, SessionTree};
pub(crate) use session::{SessionPath, SessionRecord};

/// Command palette search metadata (intentionally excludes connection credentials).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SessionSummary {
    pub(crate) id: u64,
    pub(crate) name: String,
    pub(crate) folder: Option<String>,
    pub(crate) user: String,
    pub(crate) host: String,
    pub(crate) port: u16,
}

impl SessionSummary {
    fn collect(entries: &[SessionEntry], folders: &mut Vec<String>, out: &mut Vec<Self>) {
        for entry in entries {
            match entry {
                SessionEntry::Folder(folder) => {
                    folders.push(folder.name.clone());
                    Self::collect(&folder.children, folders, out);
                    folders.pop();
                }
                SessionEntry::Session(record) => out.push(Self {
                    id: record.id,
                    name: record.name.clone(),
                    folder: (!folders.is_empty()).then(|| folders.join(" / ")),
                    user: record.user.clone(),
                    host: record.host.clone(),
                    port: record.port,
                }),
            }
        }
    }

    pub(crate) fn endpoint(&self) -> String {
        if self.port == 22 {
            format!("{}@{}", self.user, self.host)
        } else {
            format!("{}@{}:{}", self.user, self.host, self.port)
        }
    }
}

/// Menu metadata intentionally excludes connection credentials.
#[derive(Clone)]
pub(crate) enum SessionMenuEntry {
    Folder {
        name: String,
        children: Vec<SessionMenuEntry>,
    },
    Session {
        id: u64,
        name: String,
    },
}

impl SessionMenuEntry {
    fn from_entries(entries: &[SessionEntry]) -> Vec<Self> {
        entries
            .iter()
            .map(|entry| match entry {
                SessionEntry::Folder(folder) => Self::Folder {
                    name: folder.name.clone(),
                    children: Self::from_entries(&folder.children),
                },
                SessionEntry::Session(record) => Self::Session {
                    id: record.id,
                    name: record.name.clone(),
                },
            })
            .collect()
    }
}

/// 已保存会话记录的状态。
pub(crate) struct SessionsState {
    tree: SessionTree,
    expanded: Vec<u64>,
}

impl SessionsState {
    pub(crate) fn new() -> Self {
        let (entries, expanded) = SessionTree::load();
        Self {
            tree: SessionTree::new(entries),
            expanded,
        }
    }

    fn persist(&self) {
        if let Err(error) = SessionTree::persist(self.tree.entries(), &self.expanded) {
            eprintln!("[sessions] 保存会话记录失败：{error}");
        }
    }

    fn entry(&self, path: &[usize]) -> Option<&SessionEntry> {
        self.tree.entry(path)
    }

    pub(crate) fn menu_entries(&self) -> Vec<SessionMenuEntry> {
        SessionMenuEntry::from_entries(self.tree.entries())
    }

    pub(crate) fn summaries(&self) -> Vec<SessionSummary> {
        let mut folders = Vec::new();
        let mut out = Vec::new();
        SessionSummary::collect(self.tree.entries(), &mut folders, &mut out);
        out
    }

    pub(crate) fn path_by_id(&self, id: u64) -> Option<SessionPath> {
        fn find(entries: &[SessionEntry], id: u64, path: &mut SessionPath) -> bool {
            for (ix, entry) in entries.iter().enumerate() {
                path.push(ix);
                match entry {
                    SessionEntry::Session(record) if record.id == id => return true,
                    SessionEntry::Folder(folder) if find(&folder.children, id, path) => {
                        return true;
                    }
                    _ => {}
                }
                path.pop();
            }
            false
        }
        let mut path = SessionPath::new();
        find(self.tree.entries(), id, &mut path).then_some(path)
    }

    pub(crate) fn request_by_id(&self, id: u64) -> Option<SessionRequest> {
        fn find(entries: &[SessionEntry], id: u64) -> Option<SessionRequest> {
            entries.iter().find_map(|entry| match entry {
                SessionEntry::Session(record) if record.id == id => Some(record.request()),
                SessionEntry::Folder(folder) => find(&folder.children, id),
                _ => None,
            })
        }
        find(self.tree.entries(), id)
    }

    pub(crate) fn record(&self, path: &[usize]) -> Option<SessionRecord> {
        match self.entry(path)? {
            SessionEntry::Session(record) => Some(record.clone()),
            SessionEntry::Folder(_) => None,
        }
    }

    pub(crate) fn update_record(
        &mut self,
        id: u64,
        record: SessionRecord,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.tree.update_record(id, &record) {
            return false;
        }
        self.persist();
        cx.notify();
        true
    }

    /// 往列表里加一条记录。
    pub(crate) fn add_record(
        &mut self,
        record: SessionRecord,
        folder: Option<SessionPath>,
        cx: &mut Context<Self>,
    ) {
        let target = folder.unwrap_or_default();
        if self.tree.add_record(record, &target) {
            self.expand_folder(&target);
            self.persist();
        }
        cx.notify();
    }

    pub(crate) fn add_folder(
        &mut self,
        name: SharedString,
        parent: Option<SessionPath>,
        cx: &mut Context<Self>,
    ) {
        let target = parent.unwrap_or_default();
        if self.tree.add_folder(name.to_string(), &target) {
            self.expand_folder(&target);
            self.persist();
        }
        cx.notify();
    }

    /// 删除一个条目(文件夹连带内容)。
    pub(crate) fn remove_entry(&mut self, path: &[usize], cx: &mut Context<Self>) {
        if self.tree.remove(path) {
            self.persist();
        }
        cx.notify();
    }

    /// 把条目挪到 `into` 文件夹下。
    pub(crate) fn move_entry(&mut self, from: &[usize], into: &[usize], cx: &mut Context<Self>) {
        let Some(removed) = self.tree.move_entry(from, into) else {
            return;
        };
        self.expand_folder(&removed);
        self.persist();
        cx.notify();
    }

    fn expand_folder(&mut self, path: &[usize]) {
        if let Some(id) = self.entry(path).map(SessionEntry::id)
            && !self.expanded.contains(&id)
        {
            self.expanded.push(id);
        }
    }

    /// 按记录生成开终端参数;非会话返回 `None`。
    pub(crate) fn record_request(&self, path: &[usize]) -> Option<SessionRequest> {
        match self.entry(path) {
            Some(SessionEntry::Session(record)) => Some(record.request()),
            _ => None,
        }
    }
}

impl crate::AppRoot {
    /// 按记录开一个终端。
    pub(crate) fn open_session_record(
        &mut self,
        path: &[usize],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(request) = self.sessions.read(cx).record_request(path) else {
            return;
        };
        self.spawn_session(request, window, cx);
    }
}

#[cfg(test)]
mod menu_tests {
    use super::*;
    use session::SessionFolder;

    fn record(id: u64, name: &str) -> SessionEntry {
        SessionEntry::Session(SessionRecord {
            id,
            name: name.into(),
            user: "test".into(),
            host: "example.invalid".into(),
            port: 22,
            password: None,
        })
    }

    #[test]
    fn menu_includes_collapsed_folders_and_resolves_ids_after_tree_changes() {
        let mut folder = SessionFolder::new(1, "Servers".into());
        folder.children.push(record(2, "Nested"));
        let mut state = SessionsState {
            tree: SessionTree::new(vec![SessionEntry::Folder(folder), record(3, "Root")]),
            expanded: vec![],
        };
        let entries = state.menu_entries();
        let SessionMenuEntry::Folder { name, children } = &entries[0] else {
            panic!("missing folder");
        };
        assert_eq!(name, "Servers");
        assert!(
            matches!(&children[0], SessionMenuEntry::Session { id: 2, name } if name == "Nested")
        );
        assert!(state.tree.move_entry(&[0, 0], &[]).is_some());
        assert_eq!(
            state.request_by_id(2).unwrap().name.as_deref(),
            Some("Nested")
        );
        assert_eq!(
            state.request_by_id(3).unwrap().name.as_deref(),
            Some("Root")
        );
        assert_eq!(state.tree.entry(&[2]).unwrap().id(), 2);
        assert_eq!(state.path_by_id(2), Some(vec![2]));
        assert_eq!(
            state.summaries(),
            vec![
                SessionSummary {
                    id: 3,
                    name: "Root".into(),
                    folder: None,
                    user: "test".into(),
                    host: "example.invalid".into(),
                    port: 22,
                },
                SessionSummary {
                    id: 2,
                    name: "Nested".into(),
                    folder: None,
                    user: "test".into(),
                    host: "example.invalid".into(),
                    port: 22,
                },
            ]
        );
        state.tree.remove(&[2]);
        assert!(state.request_by_id(2).is_none());
        assert!(state.path_by_id(2).is_none());
        assert!(state.request_by_id(1).is_none());
    }
}
