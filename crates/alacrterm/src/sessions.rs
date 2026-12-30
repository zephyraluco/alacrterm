//! 已保存会话记录的状态管理，入口 [`SessionsState`]，记录持久化到 `config/sessions.json`。

use std::sync::Arc;

use gpui::{Context, SharedString, Task, Window};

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

    /// 在后台持有配置锁并完成加密、序列化和原子写入。成功后只在当前树上应用本次编辑。
    fn commit_record(
        &self,
        mut record: SessionRecord,
        password: &str,
        parent: Option<SessionPath>,
        repair: bool,
        cx: &mut Context<Self>,
    ) -> Task<bool> {
        let mut next = self.clone();
        let revision = self.revision;
        let password = foundation::secret::SecretString::from(password);
        let target = parent.clone();
        let job = cx.background_executor().spawn(async move {
            let mut write = ProfileWrite::begin(revision)?;
            if let Some(path) = target.as_deref() {
                record.id = next
                    .tree
                    .add_record(record.clone(), path)
                    .ok_or_else(|| anyhow::anyhow!("会话目录已变更"))?;
                next.expand_folder(path);
            }
            if repair {
                next.tree.repair_password(&mut record, password.expose())?;
            } else if !password.expose().is_empty() {
                next.tree.encrypt_password(&mut record, password.expose())?;
            }
            anyhow::ensure!(next.tree.update_record(record.id, &record), "会话不存在");
            next.try_persist(&mut write)?;
            Ok::<_, anyhow::Error>((record, next.revision))
        });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            this.update(cx, |state, cx| {
                let (mut record, new_revision) = match result {
                    Ok(saved) => saved,
                    Err(error) => {
                        crate::app_config::report_error(format!("保存会话失败：{error:#}"), cx);
                        return false;
                    }
                };
                // 同版本的结构写入只有一个能通过 ProfileWrite，保留等待期间更新的最近列表和系统标识。
                if state.revision != revision {
                    return false;
                }
                if let Some(path) = parent {
                    let id = state.tree.add_record(record.clone(), &path);
                    debug_assert_eq!(id, Some(record.id));
                    state.expand_folder(&path);
                } else {
                    if let Some(current) = state.tree.record_by_id(record.id)
                        && current.host == record.host
                        && current.port == record.port
                    {
                        record.system = current.system.clone();
                    }
                    state.tree.update_record(record.id, &record);
                }
                state.revision = new_revision;
                state.schedule_state_save(cx);
                cx.notify();
                true
            })
            .unwrap_or(false)
        })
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
        &self,
        expected: &SessionRecord,
        password: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(record) = self.current_connection(expected) else {
            crate::app_config::report_error("连接配置已变更，未保存密码".into(), cx);
            return;
        };
        self.commit_record(
            record.clone(),
            password,
            None,
            record.password.is_some(),
            cx,
        )
        .detach();
    }

    pub(crate) fn current_connection(&self, expected: &SessionRecord) -> Option<&SessionRecord> {
        self.tree
            .record_by_id(expected.id)
            .filter(|r| r.same_connection(expected))
    }

    pub(crate) fn login_candidate(
        &self,
        id: u64,
        params: &ssh::SshParams,
    ) -> Option<SessionRecord> {
        let r = self.tree.record_by_id(id)?;
        let matches = matches!(
            (&params.password, r.password.is_some()),
            (ssh::LoginPassword::Absent, false) | (ssh::LoginPassword::Unavailable, true)
        );
        (matches
            && r.host == params.host
            && r.port == params.port
            && r.user == params.user
            && r.key_file
                .iter()
                .map(std::path::Path::new)
                .eq(params.key_files.iter().map(|p| p.as_path())))
        .then(|| r.clone())
    }

    pub(crate) fn update_record(
        &mut self,
        id: u64,
        mut record: SessionRecord,
        password: &str,
        clear: bool,
        cx: &mut Context<Self>,
    ) -> Task<bool> {
        let Some(existing) = self.tree.record_by_id(id) else {
            return Task::ready(false);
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
                return Task::ready(false);
            }
            record.password = existing.password.clone();
        }
        self.commit_record(record, password, None, false, cx)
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
        &self,
        record: SessionRecord,
        password: &str,
        folder: Option<SessionPath>,
        cx: &mut Context<Self>,
    ) -> Task<bool> {
        self.commit_record(
            record,
            password,
            Some(folder.unwrap_or_default()),
            false,
            cx,
        )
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

        cx.spawn_in(window, async move |root, cx| {
            let (record, result) = cx
                .background_executor()
                .spawn(async move {
                    let result = record.request();
                    (record, result)
                })
                .await;
            let _ = root.update_in(cx, |root, window, cx| {
                let Some(current) = root.sessions.read(cx).current_connection(&record).cloned()
                else {
                    crate::app_config::report_error("会话配置已变更，请重新连接".into(), cx);
                    return;
                };
                let mut request = result.unwrap_or_else(|error| {
                    crate::app_config::report_error(
                        format!("无法使用保存的密码：{error:#}，请手动认证"),
                        cx,
                    );
                    record.request_with_password(sessions::session::LoginPassword::Unavailable)
                });
                request.name = Some(current.name);
                request.system = current.system;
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
    fn login_snapshot_ignores_other_edits_but_rejects_changed_target() {
        let mut state = SessionsState {
            tree: SessionTree::new(vec![record(1, "A"), record(2, "B")]),
            revision: 0,
            expanded: vec![],
            recent: vec![],
            recent_pending: false,
            writer: Default::default(),
        };
        let params = ssh::SshParams::new("example.invalid", 22, "test");
        let snapshot = state.login_candidate(1, &params).unwrap();
        state.tree.remove(&[1]);
        state.revision += 1;
        let mut current = snapshot.clone();
        current.name = "renamed".into();
        state.tree.update_record(1, &current);
        assert_eq!(state.current_connection(&snapshot).unwrap().name, "renamed");
        current.host = "different.invalid".into();
        state.tree.update_record(1, &current);
        assert!(state.current_connection(&snapshot).is_none());
        assert!(state.login_candidate(1, &params).is_none());
        state.tree.remove(&[0]);
        assert!(state.current_connection(&snapshot).is_none());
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
