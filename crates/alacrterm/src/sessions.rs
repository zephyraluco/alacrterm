//! 已保存会话记录的状态管理，入口 [`SessionsState`]，记录持久化到 `config/sessions.json`。

use std::sync::Arc;

use gpui::{Context, SharedString, Window};

use crate::terminal_panel::SessionRequest;

use sessions::secret_store::{OsKeyringStore, SecretStore, session_password_account};
use sessions::session::{SessionEntry, SessionTree, delete_entry_passwords, sync_record_password};
pub(crate) use sessions::session::{SessionPath, SessionRecord};

/// Command palette search metadata (intentionally excludes connection credentials).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SessionSummary {
    pub(crate) id: u64,
    pub(crate) name: String,
    pub(crate) folder: Option<String>,
    pub(crate) user: String,
    pub(crate) host: String,
    pub(crate) port: u16,
    pub(crate) system: Option<String>,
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
                    system: record.system.clone(),
                }),
            }
        }
    }

    pub(crate) fn system_icon(&self) -> Option<ui::system_icons::SystemIcon> {
        self.system
            .as_deref()
            .and_then(ui::system_icons::SystemIcon::from_id)
    }

    pub(crate) fn endpoint(&self) -> String {
        if self.port == 22 {
            format!("{}@{}", self.user, self.host)
        } else {
            format!("{}@{}:{}", self.user, self.host, self.port)
        }
    }
}

const RECENT_SESSION_LIMIT: usize = 10;

/// 已保存会话记录的状态。
#[derive(Clone)]
pub(crate) struct SessionsState {
    tree: SessionTree,
    revision: u64,
    expanded: Vec<u64>,
    recent: Vec<u64>,
    recent_pending: bool,
    secrets: Arc<dyn SecretStore>,
}

// Stage edits in a private tree. Destructive keychain cleanup follows the file commit.
fn commit_password(
    record: &mut SessionRecord,
    password_unavailable: bool,
    store: &dyn SecretStore,
    save: impl FnOnce(&SessionRecord) -> std::io::Result<()>,
) -> anyhow::Result<()> {
    let account = session_password_account(record.id);
    if record.password.is_none() {
        record.has_password = password_unavailable;
        save(record)?;
        if !password_unavailable && let Err(error) = store.delete(&account) {
            log::warn!("清理会话 {} 密码失败：{error}", record.id);
        }
        return Ok(());
    }

    let previous = store.get(&account).map_err(anyhow::Error::msg)?;
    if previous == record.password {
        record.password = None;
        record.has_password = true;
        return Ok(save(record)?);
    }
    sync_record_password(record, store);
    anyhow::ensure!(record.has_password, "系统密钥链写入失败");
    if let Err(error) = save(record) {
        let rollback = match previous {
            Some(secret) => store.set(&account, &secret),
            None => store.delete(&account),
        };
        if let Err(reason) = rollback {
            anyhow::bail!("{error}，密钥链回滚失败：{reason}");
        }
        return Err(error.into());
    }
    Ok(())
}

impl SessionsState {
    pub(crate) fn new() -> Self {
        let secrets: Arc<dyn SecretStore> = Arc::new(OsKeyringStore);
        let loaded = SessionTree::load_with_store(secrets.as_ref());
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
            secrets,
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
        if let Err(error) = self
            .tree
            .persist_state(self.revision, &self.expanded, &self.recent)
        {
            log::warn!("保存最近会话失败：{error}");
        }
    }

    fn try_persist(&mut self) -> std::io::Result<()> {
        self.revision = SessionTree::persist(self.tree.entries(), &self.expanded, &self.recent)?;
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
        let result = next.try_persist();
        self.publish(next, result.map_err(Into::into), cx)
    }

    fn commit_record(
        &mut self,
        mut next: Self,
        mut record: SessionRecord,
        unavailable: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let result = commit_password(&mut record, unavailable, self.secrets.as_ref(), |record| {
            if !next.tree.update_record(record.id, record) {
                return Err(std::io::Error::other("会话不存在"));
            }
            next.try_persist()
        });
        self.publish(next, result, cx)
    }

    fn entry(&self, path: &[usize]) -> Option<&SessionEntry> {
        self.tree.entry(path)
    }

    pub(crate) fn summaries(&self) -> Vec<SessionSummary> {
        let mut folders = Vec::new();
        let mut out = Vec::new();
        SessionSummary::collect(self.tree.entries(), &mut folders, &mut out);
        out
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

    pub(crate) fn request_by_id(&self, id: u64) -> Option<SessionRequest> {
        self.tree
            .record_by_id(id)
            .map(|record| record.request_with_store(self.secrets.as_ref()))
    }

    pub(crate) fn record(&self, path: &[usize]) -> Option<SessionRecord> {
        match self.entry(path)? {
            SessionEntry::Session(record) => {
                let mut cloned = record.clone();
                cloned.password = record.resolve_password(self.secrets.as_ref());
                Some(cloned)
            }
            SessionEntry::Folder(_) => None,
        }
    }

    pub(crate) fn update_record(
        &mut self,
        id: u64,
        mut record: SessionRecord,
        password_unavailable: bool,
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
        self.commit_record(self.clone(), record, password_unavailable, cx)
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
        self.commit_record(next, record, false, cx)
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

    /// 删除一个条目(文件夹连带内容)，并同步清理系统密钥链中的关联密码。
    pub(crate) fn remove_entry(&mut self, path: &[usize], cx: &mut Context<Self>) {
        let mut next = self.clone();
        if let Some(removed) = next.tree.remove_entry(path) {
            next.prune_recent();
            if self.commit_tree(next, cx) {
                delete_entry_passwords(&removed, self.secrets.as_ref());
            }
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
        let Some(request) = self.sessions.read(cx).request_by_id(id) else {
            return;
        };
        self.sessions
            .update(cx, |sessions, cx| sessions.record_opened(id, cx));
        self.spawn_session(request, window, cx);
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
    use sessions::secret_store::MemorySecretStore;
    use sessions::session::SessionFolder;

    fn record(id: u64, name: &str) -> SessionEntry {
        SessionEntry::Session(SessionRecord {
            id,
            name: name.into(),
            user: "test".into(),
            host: "example.invalid".into(),
            port: 22,
            password: None,
            has_password: false,
            key_file: None,
            system: None,
        })
    }

    #[test]
    fn failed_file_save_preserves_prior_credentials() {
        let store = MemorySecretStore::new();
        let account = session_password_account(7);
        for (old, new) in [
            (None, Some("new")),
            (Some("old"), Some("new")),
            (Some("old"), None),
        ] {
            if let Some(secret) = old {
                store.set(&account, secret).unwrap();
            }
            let SessionEntry::Session(mut session) = record(7, "Dev") else {
                unreachable!()
            };
            session.password = new.map(String::from);
            assert!(
                commit_password(&mut session, false, &store, |_| Err(std::io::Error::other(
                    "disk full"
                )))
                .is_err()
            );
            assert_eq!(store.get(&account).unwrap().as_deref(), old);
        }
    }

    #[test]
    fn editing_with_an_unavailable_password_preserves_the_secret_until_replaced_or_cleared() {
        let store = MemorySecretStore::new();
        let SessionEntry::Session(mut session) = record(7, "Dev") else {
            unreachable!()
        };
        session.password = Some("original".into());
        sync_record_password(&mut session, &store);

        session.name = "Renamed".into();
        session.has_password = false;
        commit_password(&mut session, true, &store, |_| Ok(())).unwrap();
        assert!(session.has_password);
        assert_eq!(
            session.resolve_password(&store).as_deref(),
            Some("original")
        );

        session.password = Some("replacement".into());
        commit_password(&mut session, true, &store, |_| Ok(())).unwrap();
        assert_eq!(
            session.resolve_password(&store).as_deref(),
            Some("replacement")
        );

        session.has_password = false;
        commit_password(&mut session, false, &store, |_| Ok(())).unwrap();
        assert!(store.is_empty());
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
            secrets: Arc::new(MemorySecretStore::new()),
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
        assert!(state.request_by_id(2).is_none());
        assert!(state.path_by_id(2).is_none());
        assert!(state.request_by_id(1).is_none());
    }
}
