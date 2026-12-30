//! 已保存会话记录的状态管理，入口 [`SessionsState`]，记录持久化到 `config/sessions.json`。

use gpui::{Context, SharedString, Task, Window};

use sessions::session::{PasswordChange, ProfileWrite, SaveTarget, SessionEntry, SessionTree};
pub(crate) use sessions::session::{SessionPath, SessionRecord};

use views::sessions::SessionSummary;

const RECENT_SESSION_LIMIT: usize = 10;

/// 在打开表单或排队前捕获 ID，提交时再解析最新路径。
#[derive(Clone, Copy)]
pub(crate) enum Target {
    Root,
    Entry(u64),
}

impl Target {
    fn resolve(self, tree: &SessionTree) -> anyhow::Result<SessionPath> {
        match self {
            Self::Root => Ok(Vec::new()),
            Self::Entry(id) => tree
                .path_by_id(id)
                .ok_or_else(|| anyhow::anyhow!("条目已删除")),
        }
    }
}

/// 已保存会话记录的状态。
pub(crate) struct SessionsState {
    path: std::path::PathBuf,
    tree: SessionTree,
    revision: u64,
    pending_commit: Option<Task<()>>,
    recent: Vec<u64>,
    metadata_save: Option<Task<()>>,
    system_revision: u64,
}

impl SessionsState {
    pub(crate) fn new() -> Self {
        let state = Self::load(settings::sessions_config_path());
        if let Err(error) = state.tree.import_legacy_key(&state.path) {
            eprintln!("[sessions] 导入旧密钥失败：{error:#}");
        }
        state
    }

    fn load(path: std::path::PathBuf) -> Self {
        let loaded = SessionTree::load_from_path(&path);
        let tree = SessionTree::new(loaded.entries);
        let mut recent = Vec::new();
        for id in loaded.recent {
            if !recent.contains(&id) && tree.record_by_id(id).is_some() {
                recent.push(id);
            }
        }
        recent.truncate(RECENT_SESSION_LIMIT);
        Self {
            path,
            tree,
            revision: loaded.revision,
            pending_commit: None,
            recent,
            metadata_save: None,
            system_revision: 0,
        }
    }

    // 串行等待上一次发布后再取快照。调用方即使放弃等待，也不能取消已经开始的写入。
    fn commit(
        &mut self,
        cx: &mut Context<Self>,
        edit: impl FnOnce(&mut SessionTree, &std::path::Path) -> anyhow::Result<()> + Send + 'static,
    ) -> Task<bool> {
        let path = self.path.clone();
        let previous = self.pending_commit.take();
        let (tx, rx) = futures::channel::oneshot::channel();
        self.pending_commit = Some(cx.spawn(async move |this, cx| {
            if let Some(previous) = previous {
                previous.await;
            }
            let Ok((mut tree, revision, system_revision, original_recent)) =
                this.update(cx, |s, _| {
                    (
                        s.tree.clone(),
                        s.revision,
                        s.system_revision,
                        s.recent.clone(),
                    )
                })
            else {
                return;
            };
            let result = cx
                .background_executor()
                .spawn(async move {
                    let mut write = ProfileWrite::begin(&path, revision)?;
                    edit(&mut tree, &path)?;
                    let mut recent = original_recent.clone();
                    recent.retain(|id| tree.record_by_id(*id).is_some());
                    let version = write.commit(tree.entries(), &recent)?;
                    Ok::<_, anyhow::Error>((tree, version, original_recent, recent))
                })
                .await;
            let saved = this
                .update(cx, |state, cx| {
                    let (mut tree, version, original_recent, saved_recent) = match result {
                        Ok(saved) => saved,
                        Err(error) => {
                            crate::app_config::report_error(format!("保存会话失败：{error:#}"), cx);
                            return false;
                        }
                    };
                    let changed = state.system_revision != system_revision;
                    if changed {
                        tree.merge_systems(&state.tree);
                    }
                    state.tree = tree;
                    state.revision = version;
                    let recent_changed = if state.recent == original_recent {
                        state.recent = saved_recent;
                        false
                    } else {
                        state.prune_recent();
                        state.recent != saved_recent
                    };
                    state.metadata_save = None;
                    if changed || recent_changed {
                        state.schedule_metadata_save(cx);
                    }
                    cx.notify();
                    true
                })
                .unwrap_or(false);
            let _ = tx.send(saved);
        }));
        cx.spawn(async move |_, _| rx.await.unwrap_or(false))
    }

    pub(crate) fn target(&self, path: &[usize]) -> Option<Target> {
        if path.is_empty() {
            Some(Target::Root)
        } else {
            self.entry(path).map(|entry| Target::Entry(entry.id()))
        }
    }

    pub(crate) fn commit_record(
        &mut self,
        record: SessionRecord,
        folder: Target,
        expected: Option<SessionRecord>,
        change: PasswordChange,
        cx: &mut Context<Self>,
    ) -> Task<bool> {
        self.commit(cx, move |tree, profile| match &expected {
            Some(original) => tree.save_record(profile, record, SaveTarget::Edit(original), change),
            None => tree.save_record(
                profile,
                record,
                SaveTarget::New(&folder.resolve(tree)?),
                change,
            ),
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
        SessionSummary::recent(
            self.tree.entries(),
            &self.recent[..limit.min(self.recent.len())],
        )
    }

    /// 记录最近打开的会话 ID，并持久化到 `config/sessions.json`。
    pub(crate) fn record_opened(&mut self, id: u64, cx: &mut Context<Self>) {
        if !self.record_recent(id) {
            return;
        }
        cx.notify();
        self.schedule_metadata_save(cx);
    }

    fn schedule_metadata_save(&mut self, cx: &mut Context<Self>) {
        if self.metadata_save.is_some() {
            return;
        }
        self.metadata_save = Some(cx.spawn(async move |state, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(250))
                .await;
            let Ok(save) = state.update(cx, |s, cx| s.commit(cx, |_, _| Ok(()))) else {
                return;
            };
            if !save.await {
                let _ = state.update(cx, |s, _| s.metadata_save = None);
            }
        }));
    }

    /// 实体释放后无法再调度 GPUI 任务，直接保存尚未落盘的元数据。
    pub(crate) fn flush_metadata(&mut self) {
        if self.metadata_save.take().is_some()
            && let Err(error) = SessionTree::persist_to_path(
                &self.path,
                self.revision,
                self.tree.entries(),
                &self.recent,
            )
        {
            eprintln!("[sessions] 保存会话状态失败：{error}");
        }
    }

    fn record_recent(&mut self, id: u64) -> bool {
        if self.recent.first() == Some(&id) || self.tree.record_by_id(id).is_none() {
            return false;
        }
        self.recent.retain(|existing| *existing != id);
        self.recent.insert(0, id);
        self.recent.truncate(RECENT_SESSION_LIMIT);
        true
    }

    fn prune_recent(&mut self) {
        self.recent
            .retain(|id| self.tree.record_by_id(*id).is_some());
    }

    pub(crate) fn path_by_id(&self, id: u64) -> Option<SessionPath> {
        self.tree.path_by_id(id)
    }

    pub(crate) fn record(&self, path: &[usize]) -> Option<SessionRecord> {
        match self.entry(path)? {
            SessionEntry::Session(record) => Some(record.clone()),
            SessionEntry::Folder(_) => None,
        }
    }

    pub(crate) fn save_login_password(
        &mut self,
        expected: SessionRecord,
        password: &str,
        cx: &mut Context<Self>,
    ) {
        let change = if expected.password.is_some() {
            PasswordChange::Repair(password.into())
        } else {
            PasswordChange::Set(password.into())
        };
        self.commit(cx, move |tree, profile| {
            tree.save_record(
                profile,
                expected.clone(),
                SaveTarget::Edit(&expected),
                change,
            )
        })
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
            self.system_revision += 1;
            self.schedule_metadata_save(cx);
            cx.notify();
        }
    }

    pub(crate) fn add_folder(
        &mut self,
        name: SharedString,
        parent: Target,
        cx: &mut Context<Self>,
    ) {
        self.commit(cx, move |tree, _| {
            let path = parent.resolve(tree)?;
            anyhow::ensure!(tree.add_folder(name.to_string(), &path), "会话目录已变更");
            Ok(())
        })
        .detach();
    }

    pub(crate) fn remove_entry(&mut self, path: &[usize], cx: &mut Context<Self>) {
        let Some(target) = self.target(path) else {
            return;
        };
        self.commit(cx, move |tree, _| {
            let path = target.resolve(tree)?;
            anyhow::ensure!(tree.remove(&path).is_some(), "条目不存在");
            Ok(())
        })
        .detach();
    }

    pub(crate) fn move_entry(&mut self, from: &[usize], into: &[usize], cx: &mut Context<Self>) {
        let (Some(source), Some(target)) = (self.target(from), self.target(into)) else {
            return;
        };
        self.commit(cx, move |tree, _| {
            let from = source.resolve(tree)?;
            let into = target.resolve(tree)?;
            anyhow::ensure!(
                tree.move_entry(&from, &into).is_some(),
                "无法移动到目标目录"
            );
            Ok(())
        })
        .detach();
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

        let profile = self.sessions.read(cx).path.clone();
        cx.spawn_in(window, async move |root, cx| {
            let (record, result) = cx
                .background_executor()
                .spawn(async move {
                    let result = record.request(&profile);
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

    #[gpui::test]
    fn metadata_is_coalesced_into_the_profile_and_flushed_on_release(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::AppContext as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.json");
        SessionTree::persist_to_path(&path, 0, &[record(1, "one"), record(2, "two")], &[]).unwrap();
        let state = cx.new(|cx| {
            cx.on_release(|s: &mut SessionsState, _| s.flush_metadata())
                .detach();
            SessionsState::load(path.clone())
        });
        state.update(cx, |s, cx| {
            s.record_opened(1, cx);
            s.record_opened(2, cx);
            s.set_session_system(1, "example.invalid", 22, "ubuntu", cx);
        });
        cx.run_until_parked();
        assert_eq!(SessionTree::load_from_path(&path).revision, 1);
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(250));
        cx.run_until_parked();
        let loaded = SessionsState::load(path.clone());
        assert_eq!(loaded.revision, 2);
        assert_eq!(loaded.recent, [2, 1]);
        assert_eq!(
            loaded.tree.record_by_id(1).unwrap().system.as_deref(),
            Some("ubuntu")
        );
        state.update(cx, |s, cx| s.record_opened(1, cx));
        drop(state);
        cx.update(|_| {});
        assert_eq!(SessionTree::load_from_path(&path).recent, [1, 2]);
        assert!(!path.with_extension("state.json").exists());
    }

    #[gpui::test]
    fn queued_edits_resolve_shifted_paths_and_publish_once_per_edit(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.json");
        let entries = [
            record(1, "remove"),
            record(2, "move"),
            SessionEntry::Folder(SessionFolder::new(3, "group".into())),
        ];
        SessionTree::persist_to_path(&path, 0, &entries, &[1, 2]).unwrap();
        let state = cx.new(|_| SessionsState::load(path.clone()));
        state.update(cx, |s, cx| {
            s.remove_entry(&[0], cx);
            s.move_entry(&[1], &[2], cx);
            s.add_folder("nested".into(), Target::Entry(3), cx);
        });
        cx.run_until_parked();
        let loaded = SessionTree::load_from_path(&path);
        assert_eq!(loaded.revision, 4);
        assert_eq!(loaded.recent, vec![2]);
        let tree = SessionTree::new(loaded.entries);
        assert_eq!(tree.path_by_id(2), Some(vec![0, 0]));
        assert_eq!(tree.path_by_id(4), Some(vec![0, 1]));
        assert!(!path.with_extension("state.json").exists());
        state.read_with(cx, |s, _| {
            assert_eq!(s.revision, 4);
            assert!(s.metadata_save.is_none());
            assert!(Target::Entry(1).resolve(&s.tree).is_err());
        });
    }

    #[test]
    fn login_snapshot_ignores_other_edits_but_rejects_changed_target() {
        let mut state = SessionsState {
            path: Default::default(),
            tree: SessionTree::new(vec![record(1, "A"), record(2, "B")]),
            revision: 0,
            pending_commit: None,
            recent: vec![],
            metadata_save: None,
            system_revision: 0,
        };
        let params = ssh::SshParams::new("example.invalid", 22, "test");
        let snapshot = state.login_candidate(1, &params).unwrap();
        state.tree.remove(&[1]);
        state.revision += 1;
        let mut current = snapshot.clone();
        current.name = "renamed".into();
        state
            .tree
            .save_record(
                &state.path,
                current.clone(),
                SaveTarget::Edit(&snapshot),
                PasswordChange::Keep,
            )
            .unwrap();
        assert_eq!(state.current_connection(&snapshot).unwrap().name, "renamed");
        let renamed = current.clone();
        current.host = "different.invalid".into();
        state
            .tree
            .save_record(
                &state.path,
                current,
                SaveTarget::Edit(&renamed),
                PasswordChange::Keep,
            )
            .unwrap();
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
            path: Default::default(),
            tree: SessionTree::new(vec![SessionEntry::Folder(folder), record(3, "Root")]),
            revision: 0,
            pending_commit: None,
            recent: vec![],
            metadata_save: None,
            system_revision: 0,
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
        assert_eq!(
            state.recent_summaries(1),
            vec![state.summaries()[1].clone()]
        );
        assert_eq!(
            state.recent_summaries(2)[1].folder.as_deref(),
            Some("Servers")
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
