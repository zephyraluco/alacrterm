//! 已保存会话记录的状态管理，入口 [`SessionsState`]，记录持久化到 `config/sessions.json`。

use std::sync::Arc;

use gpui::{Context, SharedString, Window};

use sessions::session::{SessionEntry, SessionTree};
pub(crate) use sessions::session::{SessionPath, SessionRecord};
use sessions::{StateWriter, session::ProfileWrite};

use views::sessions::SessionSummary;

const RECENT_SESSION_LIMIT: usize = 10;

/// 已保存会话记录的状态。
#[derive(Clone)]
pub(crate) struct SessionsState {
    tree: SessionTree,
    revision: u64,
    expanded: Vec<u64>,
    recent: Vec<u64>,
    recent_pending: bool,
    writer: Arc<std::sync::Mutex<StateWriter>>,
}

impl SessionsState {
    pub(crate) fn new() -> Self {
        let loaded = SessionTree::load();
        let tree = SessionTree::new(loaded.entries);
        let mut recent = Vec::new();
        for id in loaded.recent {
            if !recent.contains(&id) && Self::has_session(tree.entries(), id) {
                recent.push(id);
            }
        }
        recent.truncate(RECENT_SESSION_LIMIT);
        Self {
            tree,
            revision: loaded.revision,
            expanded: loaded.expanded,
            recent,
            recent_pending: false,
            writer: Default::default(),
        }
    }

    fn has_session(entries: &[SessionEntry], id: u64) -> bool {
        entries.iter().any(|entry| match entry {
            SessionEntry::Session(record) => record.id == id,
            SessionEntry::Folder(folder) => Self::has_session(&folder.children, id),
        })
    }

    // Recent-session metadata is best effort. Structural edits must propagate errors.
    fn persist(&self) {
        self.writer.lock().unwrap().enqueue(
            self.revision,
            self.tree.entries(),
            &self.expanded,
            &self.recent,
        );
    }

    fn try_persist(&mut self, write: &mut ProfileWrite) -> std::io::Result<()> {
        self.revision = write.commit(self.tree.entries(), &self.expanded, &self.recent)?;
        Ok(())
    }

    fn publish(&mut self, next: Self, result: anyhow::Result<()>, cx: &mut Context<Self>) -> bool {
        if let Err(error) = result {
            crate::app_config::report_error(format!("保存会话失败：{error}"), cx);
            return false;
        }
        *self = next;
        cx.notify();
        true
    }

    fn commit_tree(&mut self, mut next: Self, cx: &mut Context<Self>) -> bool {
        let result =
            ProfileWrite::begin(self.revision).and_then(|mut write| next.try_persist(&mut write));
        self.publish(next, result.map_err(Into::into), cx)
    }

    fn commit_record(
        &mut self,
        mut next: Self,
        mut record: SessionRecord,
        password: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let mut write = match ProfileWrite::begin(self.revision) {
            Ok(write) => write,
            Err(error) => return self.publish(next, Err(error.into()), cx),
        };
        let result = (|| -> anyhow::Result<()> {
            if !password.is_empty() {
                self.tree.encrypt_password(&mut record, password)?;
            }
            anyhow::ensure!(next.tree.update_record(record.id, &record), "会话不存在");
            next.try_persist(&mut write)?;
            Ok(())
        })();
        self.publish(next, result, cx)
    }

    fn entry(&self, path: &[usize]) -> Option<&SessionEntry> {
        self.tree.entry(path)
    }

    pub(crate) fn summaries(&self) -> Vec<SessionSummary> {
        SessionSummary::from_entries(self.tree.entries())
    }

    /// 返回最近打开过的已保存远程连接摘要（按最近打开先后排序，最多 `limit` 条）。
    pub(crate) fn recent_summaries(&self, limit: usize) -> Vec<SessionSummary> {
        if limit == 0 || self.recent.is_empty() {
            return Vec::new();
        }
        let all = self.summaries();
        self.recent
            .iter()
            .filter_map(|id| all.iter().find(|summary| summary.id == *id).cloned())
            .take(limit)
            .collect()
    }

    /// 记录最近打开的会话 ID，并持久化到 `config/sessions.state.json`。
    pub(crate) fn record_opened(&mut self, id: u64, cx: &mut Context<Self>) {
        if !self.record_recent(id) {
            return;
        }
        cx.notify();
        self.schedule_state_save(cx);
    }

    fn schedule_state_save(&mut self, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.recent_pending, true) {
            return;
        }
        // A fixed deadline prevents continuous activity from postponing the save.
        cx.spawn(async move |state, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(250))
                .await;
            let _ = state.update(cx, |state, _| state.flush_recent());
        })
        .detach();
    }

    pub(crate) fn flush_recent(&mut self) {
        if std::mem::take(&mut self.recent_pending) {
            self.persist();
        }
    }

    fn record_recent(&mut self, id: u64) -> bool {
        if self.recent.first() == Some(&id) || !Self::has_session(self.tree.entries(), id) {
            return false;
        }
        self.recent.retain(|existing| *existing != id);
        self.recent.insert(0, id);
        self.recent.truncate(RECENT_SESSION_LIMIT);
        true
    }

    fn prune_recent(&mut self) {
        let entries = self.tree.entries();
        self.recent.retain(|id| Self::has_session(entries, *id));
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

    pub(crate) fn record(&self, path: &[usize]) -> Option<SessionRecord> {
        match self.entry(path)? {
            SessionEntry::Session(record) => Some(record.clone()),
            SessionEntry::Folder(_) => None,
        }
    }

    pub(crate) fn save_login_password(
        &mut self,
        id: u64,
        prompt: &ssh::AuthPrompt,
        password: &str,
        cx: &mut Context<Self>,
    ) {
        if let Some(record) = self.login_record(id, prompt) {
            self.update_record(id, record, password, false, cx);
        }
    }

    pub(crate) fn login_record(&self, id: u64, prompt: &ssh::AuthPrompt) -> Option<SessionRecord> {
        self.tree
            .record_by_id(id)
            .filter(|r| {
                r.host == prompt.host
                    && r.port == prompt.port
                    && r.user == prompt.user
                    && r.password.is_none()
            })
            .cloned()
    }

    pub(crate) fn update_record(
        &mut self,
        id: u64,
        mut record: SessionRecord,
        password: &str,
        clear: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(existing) = self.tree.record_by_id(id) else {
            return false;
        };
        // 编辑名称/凭据等字段时保留已识别的系统图标；若主机或端口变了则重置以便重新探测。
        if record.system.is_none() && existing.host == record.host && existing.port == record.port {
            record.system = existing.system.clone();
        }
        record.id = id;
        if password.is_empty() && !clear && existing.password.is_some() {
            if existing.host != record.host
                || existing.port != record.port
                || existing.user != record.user
            {
                crate::app_config::report_error(
                    "连接目标已更改，请重新输入密码或选择清除已保存的密码".into(),
                    cx,
                );
                return false;
            }
            record.password = existing.password.clone();
        }
        self.commit_record(self.clone(), record, password, cx)
    }

    /// 记录连接探测到的远端系统标识（仅在变更时落盘并刷新 UI）。
    pub(crate) fn set_session_system(
        &mut self,
        id: u64,
        host: &str,
        port: u16,
        system: &str,
        cx: &mut Context<Self>,
    ) {
        if self.tree.set_record_system(id, host, port, system) {
            self.schedule_state_save(cx);
            cx.notify();
        }
    }

    /// 往列表里加一条记录。
    pub(crate) fn add_record(
        &mut self,
        mut record: SessionRecord,
        password: &str,
        folder: Option<SessionPath>,
        cx: &mut Context<Self>,
    ) -> bool {
        let target = folder.unwrap_or_default();
        let mut next = self.clone();
        let Some(id) = next.tree.add_record(record.clone(), &target) else {
            return false;
        };
        record.id = id;
        next.expand_folder(&target);
        self.commit_record(next, record, password, cx)
    }

    pub(crate) fn add_folder(
        &mut self,
        name: SharedString,
        parent: Option<SessionPath>,
        cx: &mut Context<Self>,
    ) {
        let target = parent.unwrap_or_default();
        let mut next = self.clone();
        if next.tree.add_folder(name.to_string(), &target) {
            next.expand_folder(&target);
            self.commit_tree(next, cx);
        }
    }

    /// 删除条目及其内嵌凭据。
    pub(crate) fn remove_entry(&mut self, path: &[usize], cx: &mut Context<Self>) {
        let mut next = self.clone();
        if next.tree.remove_entry(path).is_some() {
            next.prune_recent();
            self.commit_tree(next, cx);
        }
    }

    pub(crate) fn move_entry(&mut self, from: &[usize], into: &[usize], cx: &mut Context<Self>) {
        let mut next = self.clone();
        if let Some(path) = next.tree.move_entry(from, into) {
            next.expand_folder(&path);
            self.commit_tree(next, cx);
        }
    }

    fn expand_folder(&mut self, path: &[usize]) {
        if let Some(id) = self.entry(path).map(SessionEntry::id)
            && !self.expanded.contains(&id)
        {
            self.expanded.push(id);
        }
    }

    /// 按路径取会话 ID；非会话返回 `None`。
    pub(crate) fn session_id_at(&self, path: &[usize]) -> Option<u64> {
        match self.entry(path) {
            Some(SessionEntry::Session(record)) => Some(record.id),
            _ => None,
        }
    }
}

impl crate::AppRoot {
    /// 按稳定 ID 打开已保存的 SSH 会话，并记录到最近打开列表。
    pub(crate) fn open_session_by_id(
        &mut self,
        id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(record) = self.sessions.read(cx).tree.record_by_id(id).cloned() else {
            return;
        };
        if record.password.is_none() {
            let request = record.request_with_password(sessions::session::LoginPassword::Absent);
            self.sessions.update(cx, |s, cx| s.record_opened(id, cx));
            self.spawn_session(request, window, cx);
            return;
        }
        let revision = self.sessions.read(cx).revision;
        cx.spawn_in(window, async move |root, cx| {
            let (record, result) = cx
                .background_executor()
                .spawn(async move {
                    let result = record.request();
                    (record, result)
                })
                .await;
            let _ = root.update_in(cx, |root, window, cx| {
                if root.sessions.read(cx).revision != revision {
                    crate::app_config::report_error("会话配置已变更，请重新连接".into(), cx);
                    return;
                }
                let request = result.unwrap_or_else(|error| {
                    crate::app_config::report_error(
                        format!("无法使用保存的密码：{error:#}，请手动认证"),
                        cx,
                    );
                    record.request_with_password(sessions::session::LoginPassword::Unavailable)
                });
                root.sessions.update(cx, |s, cx| s.record_opened(id, cx));
                root.spawn_session(request, window, cx);
            });
        })
        .detach();
    }

    /// 按记录开一个终端。
    pub(crate) fn open_session_record(
        &mut self,
        path: &[usize],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self.sessions.read(cx).session_id_at(path) else {
            return;
        };
        self.open_session_by_id(id, window, cx);
    }
}

#[cfg(test)]
mod menu_tests {
    use super::*;
    use sessions::session::SessionFolder;

    fn record(id: u64, name: &str) -> SessionEntry {
        SessionEntry::Session(SessionRecord {
            id,
            name: name.into(),
            user: "test".into(),
            host: "example.invalid".into(),
            port: 22,
            password: None,
            key_file: None,
            system: None,
        })
    }

    #[test]
    fn summaries_include_collapsed_folders_and_resolve_ids_after_tree_changes() {
        let mut folder = SessionFolder::new(1, "Servers".into());
        folder.children.push(record(2, "Nested"));
        let mut state = SessionsState {
            tree: SessionTree::new(vec![SessionEntry::Folder(folder), record(3, "Root")]),
            revision: 0,
            expanded: vec![],
            recent: vec![],
            recent_pending: false,
            writer: Default::default(),
        };
        assert_eq!(
            state.summaries(),
            vec![
                SessionSummary {
                    id: 2,
                    name: "Nested".into(),
                    folder: Some("Servers".into()),
                    user: "test".into(),
                    host: "example.invalid".into(),
                    port: 22,
                    system: None,
                },
                SessionSummary {
                    id: 3,
                    name: "Root".into(),
                    folder: None,
                    user: "test".into(),
                    host: "example.invalid".into(),
                    port: 22,
                    system: None,
                },
            ]
        );
        assert!(state.record_recent(3));
        assert!(!state.record_recent(3));
        assert!(!state.record_recent(999));
        assert!(state.record_recent(2));
        assert!(state.record_recent(3));
        assert_eq!(
            state
                .recent_summaries(5)
                .into_iter()
                .map(|summary| summary.id)
                .collect::<Vec<_>>(),
            vec![3, 2]
        );
        assert!(state.tree.move_entry(&[0, 0], &[]).is_some());
        assert_eq!(state.tree.record_by_id(2).unwrap().name.as_str(), "Nested");
        assert_eq!(state.tree.record_by_id(3).unwrap().name.as_str(), "Root");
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
                    system: None,
                },
                SessionSummary {
                    id: 2,
                    name: "Nested".into(),
                    folder: None,
                    user: "test".into(),
                    host: "example.invalid".into(),
                    port: 22,
                    system: None,
                },
            ]
        );
        state.tree.remove(&[2]);
        state.prune_recent();
        assert_eq!(
            state
                .recent_summaries(5)
                .into_iter()
                .map(|summary| summary.id)
                .collect::<Vec<_>>(),
            vec![3]
        );
        assert!(state.tree.record_by_id(2).is_none());
        assert!(state.path_by_id(2).is_none());
        assert!(state.tree.record_by_id(1).is_none());
    }
}
