//! Saved session models, persistence, connection requests and tree operations.
//!
//! 敏感密码不再以明文写入 `config/sessions.json`，而是通过 [`crate::secret_store::SecretStore`]
//! 存入操作系统密钥链（Windows Credential Manager / macOS Keychain / Linux Secret Service）。
//! 读取旧版含明文 `password` 字段的文件时会自动迁移至密钥链并重写磁盘文件以抹除明文。

use std::collections::HashSet;
use std::fmt;
use std::path::Path;

use foundation::shell::Shell;
use serde::{Deserialize, Serialize};

use crate::secret_store::{OsKeyringStore, SecretStore, session_password_account};

#[derive(Clone, Debug)]
pub struct SessionRequest {
    pub session_id: Option<u64>,
    pub name: Option<String>,
    pub system: Option<String>,
    pub target: SessionTarget,
}

/// Saved launch intent without terminal, GUI, or transport dependencies.
#[derive(Clone)]
pub enum SessionTarget {
    Local(Shell),
    Ssh {
        host: String,
        port: u16,
        user: String,
        password: Option<String>,
        key_file: Option<String>,
    },
}

impl fmt::Debug for SessionTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Local(shell) => f.debug_tuple("Local").field(shell).finish(),
            Self::Ssh {
                host,
                port,
                user,
                password,
                key_file,
            } => f
                .debug_struct("Ssh")
                .field("host", host)
                .field("port", port)
                .field("user", user)
                .field("password", &password.as_ref().map(|_| "[REDACTED]"))
                .field("key_file", key_file)
                .finish(),
        }
    }
}

/// 条目路径:顶层开始的下标链(`[]` = 顶层)。
pub type SessionPath = Vec<usize>;

/// 会话列表里的一个条目。
#[derive(Clone)]
pub enum SessionEntry {
    Folder(SessionFolder),
    Session(SessionRecord),
}

impl SessionEntry {
    pub fn label(&self) -> &str {
        match self {
            Self::Folder(folder) => &folder.name,
            Self::Session(record) => &record.name,
        }
    }

    pub fn id(&self) -> u64 {
        match self {
            Self::Folder(folder) => folder.id,
            Self::Session(record) => record.id,
        }
    }

    pub fn is_folder(&self) -> bool {
        matches!(self, Self::Folder(_))
    }

    /// 递归收集该条目下所有会话记录的稳定 ID（用于删除文件夹时清理密钥链）。
    pub fn collect_session_ids(&self, out: &mut Vec<u64>) {
        match self {
            Self::Session(record) => out.push(record.id),
            Self::Folder(folder) => {
                for child in &folder.children {
                    child.collect_session_ids(out);
                }
            }
        }
    }
}

#[derive(Clone)]
pub struct SessionFolder {
    pub id: u64,
    pub name: String,
    pub children: Vec<SessionEntry>,
}

impl SessionFolder {
    pub fn new(id: u64, name: String) -> Self {
        Self {
            id,
            name,
            children: Vec::new(),
        }
    }
}

/// 一条会话记录(连接参数)。
#[derive(Clone)]
pub struct SessionRecord {
    pub id: u64,
    pub name: String,
    pub user: String,
    pub host: String,
    pub port: u16,
    /// 运行期临时持有的明文密码（例如刚提交表单或密钥链不可用时的内存回退）；
    /// **绝不**被序列化进 `sessions.json`。
    pub password: Option<String>,
    /// 是否已在系统密钥链中保存了该会话的密码（非敏感状态标志）。
    pub has_password: bool,
    /// 可选的自定义 SSH 私钥文件路径（如 `~/.ssh/id_work`）。
    pub key_file: Option<String>,
    /// 最近一次连接探测到的远端系统标识（如 `"ubuntu"` / `"debian"` / `"linux"`）。
    pub system: Option<String>,
}

impl fmt::Debug for SessionRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionRecord")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("user", &self.user)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("password", &self.password.as_ref().map(|_| "[REDACTED]"))
            .field("has_password", &self.has_password)
            .field("key_file", &self.key_file)
            .field("system", &self.system)
            .finish()
    }
}

impl SessionRecord {
    /// 这条记录的会话参数（使用内存中的密码，不访问密钥链）。
    pub fn request(&self) -> SessionRequest {
        self.request_with_password(self.password.clone())
    }

    /// 这条记录的会话参数，按需从 `store` 读取密钥链密码。
    pub fn request_with_store(&self, store: &dyn SecretStore) -> SessionRequest {
        let password = self.resolve_password(store);
        self.request_with_password(password)
    }

    fn request_with_password(&self, password: Option<String>) -> SessionRequest {
        SessionRequest {
            session_id: Some(self.id),
            name: Some(self.name.clone()),
            system: self.system.clone(),
            target: SessionTarget::Ssh {
                host: self.host.clone(),
                port: self.port,
                user: self.user.clone(),
                password,
                key_file: self.key_file.clone(),
            },
        }
    }

    /// 优先返回内存密码；否则若 `has_password` 为真，则从系统密钥链读取。
    pub fn resolve_password(&self, store: &dyn SecretStore) -> Option<String> {
        if self.password.is_some() {
            return self.password.clone();
        }
        if !self.has_password {
            return None;
        }
        let account = session_password_account(self.id);
        match store.get(&account) {
            Ok(secret) => secret.filter(|s| !s.is_empty()),
            Err(error) => {
                eprintln!(
                    "[sessions] 从系统密钥链读取会话 {} 密码失败：{error}",
                    self.id
                );
                None
            }
        }
    }
}

/// 将单条会话密码同步至系统密钥链，并规范化记录上的 `has_password` / `password` 字段。
///
/// - `record.password` 为非空 `Some` 时写入密钥链；写入成功后清空内存副本并置 `has_password = true`。
///   若当前环境无可用密钥链，则打印警告并在本次运行内保留内存副本（不写入 `sessions.json`）。
/// - `record.password` 为 `None` 或空串时删除密钥链条目并置 `has_password = false`。
pub fn sync_record_password(record: &mut SessionRecord, store: &dyn SecretStore) {
    let account = session_password_account(record.id);
    let secret = record.password.take().filter(|s| !s.is_empty());
    match secret {
        Some(password) => match store.set(&account, &password) {
            Ok(()) => {
                record.has_password = true;
            }
            Err(error) => {
                eprintln!(
                    "[sessions] 写入系统密钥链失败（会话 {}，密码仅保留在本次运行内存中）：{error}",
                    record.id
                );
                record.has_password = false;
                record.password = Some(password);
            }
        },
        None => {
            if let Err(error) = store.delete(&account) {
                eprintln!(
                    "[sessions] 删除系统密钥链条目失败（会话 {}）：{error}",
                    record.id
                );
            }
            record.has_password = false;
        }
    }
}

/// 删除条目（会话或整个文件夹）在系统密钥链中的全部关联密码。
pub fn delete_entry_passwords(entry: &SessionEntry, store: &dyn SecretStore) {
    let mut ids = Vec::new();
    entry.collect_session_ids(&mut ids);
    for id in ids {
        let account = session_password_account(id);
        if let Err(error) = store.delete(&account) {
            eprintln!("[sessions] 删除系统密钥链条目失败（会话 {id}）：{error}");
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum PersistedEntry {
    Folder {
        id: u64,
        name: String,
        children: Vec<PersistedEntry>,
    },
    Session {
        id: u64,
        name: String,
        user: String,
        host: String,
        port: u16,
        /// 仅用于读取旧版含明文密码的 `sessions.json` 以完成迁移；绝不序列化回磁盘。
        #[serde(default, skip_serializing)]
        password: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        has_password: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key_file: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        system: Option<String>,
    },
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct PersistedSessions {
    revision: u64,
    entries: Vec<PersistedEntry>,
    expanded: Vec<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    recent: Vec<u64>,
}

/// Persisted session tree state loaded from `config/sessions.json`.
#[derive(Default)]
pub struct LoadedSessions {
    pub revision: u64,
    pub entries: Vec<SessionEntry>,
    pub expanded: Vec<u64>,
    pub recent: Vec<u64>,
}

impl From<&SessionEntry> for PersistedEntry {
    fn from(entry: &SessionEntry) -> Self {
        match entry {
            SessionEntry::Folder(folder) => Self::Folder {
                id: folder.id,
                name: folder.name.to_string(),
                children: folder.children.iter().map(Self::from).collect(),
            },
            SessionEntry::Session(record) => Self::Session {
                id: record.id,
                name: record.name.to_string(),
                user: record.user.clone(),
                host: record.host.clone(),
                port: record.port,
                password: None,
                has_password: record.has_password,
                key_file: record.key_file.clone(),
                system: record.system.clone(),
            },
        }
    }
}

impl From<PersistedEntry> for SessionEntry {
    fn from(entry: PersistedEntry) -> Self {
        match entry {
            PersistedEntry::Folder { id, name, children } => Self::Folder(SessionFolder {
                id,
                name,
                children: children.into_iter().map(Self::from).collect(),
            }),
            PersistedEntry::Session {
                id,
                name,
                user,
                host,
                port,
                password,
                has_password,
                key_file,
                system,
            } => Self::Session(SessionRecord {
                id,
                name,
                user,
                host,
                port,
                password: password.filter(|s| !s.is_empty()),
                has_password,
                key_file: key_file.filter(|s| !s.trim().is_empty()),
                system: system.filter(|s| !s.trim().is_empty()),
            }),
        }
    }
}

#[derive(Clone)]
pub struct SessionTree {
    entries: Vec<SessionEntry>,
    next_id: u64,
}

/// The lock lives on a stable sibling because profile writes replace the data file.
/// Validate before touching the keychain and retain the guard through rollback.
pub struct ProfileWrite {
    _lock: ProfileLock,
    path: std::path::PathBuf,
    previous: PersistedSessions,
}

struct ProfileLock(std::fs::File);

impl Drop for ProfileLock {
    fn drop(&mut self) {
        // A concurrent fork may still hold a duplicate until exec. Release the
        // lock at transaction end instead of waiting for the last descriptor.
        if let Err(error) = self.0.unlock() {
            eprintln!("[sessions] 释放会话文件锁失败：{error}");
        }
    }
}

fn lock_profiles(path: &Path) -> std::io::Result<ProfileLock> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file = std::fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_extension("lock"))?;
    file.try_lock().map_err(|error| match error {
        std::fs::TryLockError::WouldBlock => std::io::Error::new(
            std::io::ErrorKind::WouldBlock,
            "会话文件正在写入，请稍后重试",
        ),
        std::fs::TryLockError::Error(error) => error,
    })?;
    Ok(ProfileLock(file))
}

impl ProfileWrite {
    pub fn begin(revision: u64) -> std::io::Result<Self> {
        Self::at(&crate::sessions_config_path(), revision)
    }

    pub(crate) fn at(path: &Path, revision: u64) -> std::io::Result<Self> {
        let lock = lock_profiles(path)?;
        let previous: PersistedSessions = match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => PersistedSessions::default(),
            Err(e) => return Err(e),
        };
        if previous.revision != revision {
            return Err(std::io::Error::other(
                "会话已被其他实例修改，请重新加载后再试",
            ));
        }
        Ok(Self {
            _lock: lock,
            path: path.to_owned(),
            previous,
        })
    }

    pub fn commit(
        &mut self,
        entries: &[SessionEntry],
        expanded: &[u64],
        recent: &[u64],
    ) -> std::io::Result<u64> {
        if has_pending_migration(&self.previous.entries, entries) {
            return Err(std::io::Error::other("密钥链迁移未完成，保留原会话文件"));
        }
        let revision = self
            .previous
            .revision
            .checked_add(1)
            .ok_or_else(|| std::io::Error::other("session revision overflow"))?;
        let stored = PersistedSessions {
            revision,
            entries: entries.iter().map(PersistedEntry::from).collect(),
            expanded: expanded.to_vec(),
            recent: recent.to_vec(),
        };
        let mut bytes = serde_json::to_vec_pretty(&stored)?;
        bytes.push(b'\n');
        foundation::atomic_file::write(&self.path, &bytes)?;
        self.previous = stored;
        Ok(revision)
    }
}

impl SessionTree {
    pub fn entries(&self) -> &[SessionEntry] {
        &self.entries
    }

    pub fn update_record(&mut self, id: u64, record: &SessionRecord) -> bool {
        Self::replace_record(&mut self.entries, id, record)
    }

    pub fn record_by_id(&self, id: u64) -> Option<&SessionRecord> {
        fn find(entries: &[SessionEntry], id: u64) -> Option<&SessionRecord> {
            entries.iter().find_map(|entry| match entry {
                SessionEntry::Session(record) if record.id == id => Some(record),
                SessionEntry::Folder(folder) => find(&folder.children, id),
                _ => None,
            })
        }
        find(&self.entries, id)
    }

    /// 更新指定会话的系统标识；值未变化或会话不存在时返回 `false`。
    pub fn set_record_system(&mut self, id: u64, host: &str, port: u16, system: &str) -> bool {
        // An older tab may still report its system after the saved endpoint changed.
        if !self
            .record_by_id(id)
            .is_some_and(|record| record.host == host && record.port == port)
        {
            return false;
        }
        fn update(entries: &mut [SessionEntry], id: u64, system: &str) -> bool {
            for entry in entries {
                match entry {
                    SessionEntry::Session(record) if record.id == id => {
                        if record.system.as_deref() == Some(system) {
                            return false;
                        }
                        record.system = Some(system.to_string());
                        return true;
                    }
                    SessionEntry::Folder(folder) => {
                        if update(&mut folder.children, id, system) {
                            return true;
                        }
                    }
                    _ => {}
                }
            }
            false
        }
        update(&mut self.entries, id, system)
    }

    pub fn new(entries: Vec<SessionEntry>) -> Self {
        let next_id = Self::max_id(&entries);
        Self { entries, next_id }
    }

    pub fn entry(&self, path: &[usize]) -> Option<&SessionEntry> {
        let (index, parent) = path.split_last()?;
        let mut entries = &self.entries;
        for step in parent {
            entries = match entries.get(*step)? {
                SessionEntry::Folder(folder) => &folder.children,
                SessionEntry::Session(_) => return None,
            };
        }
        entries.get(*index)
    }

    /// 添加一条会话记录并返回其分配的稳定 ID。
    pub fn add_record(&mut self, mut record: SessionRecord, parent: &[usize]) -> Option<u64> {
        let next_id = self.next_id + 1;
        let children = Self::children_mut(&mut self.entries, parent)?;
        self.next_id = next_id;
        record.id = next_id;
        children.push(SessionEntry::Session(record));
        Some(next_id)
    }

    pub fn add_folder(&mut self, name: String, parent: &[usize]) -> bool {
        let next_id = self.next_id + 1;
        let Some(children) = Self::children_mut(&mut self.entries, parent) else {
            return false;
        };
        self.next_id = next_id;
        children.push(SessionEntry::Folder(SessionFolder::new(next_id, name)));
        true
    }

    pub fn remove(&mut self, path: &[usize]) -> bool {
        Self::take_entry(&mut self.entries, path).is_some()
    }

    /// 移除指定路径的条目并将其返回（便于调用方同步清理关联密钥链凭据）。
    pub fn remove_entry(&mut self, path: &[usize]) -> Option<SessionEntry> {
        Self::take_entry(&mut self.entries, path)
    }

    /// Return the destination's adjusted path after removing the source.
    pub fn move_entry(&mut self, from: &[usize], into: &[usize]) -> Option<SessionPath> {
        if from.is_empty()
            || into.starts_with(from)
            || self.entry(from).is_none()
            || !(into.is_empty() || matches!(self.entry(into), Some(SessionEntry::Folder(_))))
        {
            return None;
        }
        let destination = Self::shift_path_after_removal(into.to_vec(), from);
        let entry = Self::take_entry(&mut self.entries, from)?;
        Self::children_mut(&mut self.entries, &destination)?.push(entry);
        Some(destination)
    }

    /// 从默认 `config/sessions.json` 加载会话，并使用系统密钥链自动迁移旧版明文密码。
    pub fn load() -> LoadedSessions {
        Self::load_with_store(&OsKeyringStore)
    }

    /// 从默认 `config/sessions.json` 加载会话，使用指定的凭据存储完成迁移。
    pub fn load_with_store(store: &dyn SecretStore) -> LoadedSessions {
        let path = crate::sessions_config_path();
        Self::load_from_path_with_store(&path, store)
    }

    /// 从指定路径加载会话，并将旧版明文密码迁移至 `store` 后重写文件抹除明文。
    pub fn load_from_path_with_store(path: &Path, store: &dyn SecretStore) -> LoadedSessions {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return LoadedSessions::default();
            }
            Err(error) => {
                eprintln!("[sessions] 读取会话记录 {} 失败：{error}", path.display());
                return LoadedSessions::default();
            }
        };

        match serde_json::from_str::<PersistedSessions>(&text) {
            Ok(stored) => {
                let mut loaded = LoadedSessions {
                    revision: stored.revision,
                    entries: stored.entries.into_iter().map(Into::into).collect(),
                    expanded: stored.expanded,
                    recent: stored.recent,
                };
                crate::state::restore(path, &mut loaded);
                // Only migrate a still-current legacy file under the same lock as normal edits.
                if let Ok(mut write) = ProfileWrite::at(path, loaded.revision)
                    && has_pending_migration(&write.previous.entries, &loaded.entries)
                {
                    let (migrated, failed) = migrate_legacy_passwords(&mut loaded.entries, store);
                    if migrated > 0 && failed == 0 {
                        match write.commit(&loaded.entries, &loaded.expanded, &loaded.recent) {
                            Ok(revision) => loaded.revision = revision,
                            Err(error) => eprintln!(
                                "[sessions] 迁移明文密码后重写 {} 失败：{error}",
                                path.display()
                            ),
                        }
                    }
                }
                loaded
            }
            Err(error) => {
                eprintln!("[sessions] 解析会话记录 {} 失败：{error}", path.display());
                LoadedSessions::default()
            }
        }
    }

    fn max_id(entries: &[SessionEntry]) -> u64 {
        entries
            .iter()
            .map(|entry| match entry {
                SessionEntry::Folder(folder) => folder.id.max(Self::max_id(&folder.children)),
                SessionEntry::Session(record) => record.id,
            })
            .max()
            .unwrap_or_default()
    }

    pub fn persist_to_path(
        path: &Path,
        expected: u64,
        entries: &[SessionEntry],
        expanded: &[u64],
        recent: &[u64],
    ) -> std::io::Result<u64> {
        ProfileWrite::at(path, expected)?.commit(entries, expanded, recent)
    }

    fn children_mut<'a>(
        entries: &'a mut Vec<SessionEntry>,
        path: &[usize],
    ) -> Option<&'a mut Vec<SessionEntry>> {
        match path.split_first() {
            None => Some(entries),
            Some((ix, rest)) => match entries.get_mut(*ix)? {
                SessionEntry::Folder(folder) => Self::children_mut(&mut folder.children, rest),
                SessionEntry::Session(_) => None,
            },
        }
    }

    /// Locate by stable ID, since a tree path may change while the dialog is open.
    fn replace_record(entries: &mut [SessionEntry], id: u64, record: &SessionRecord) -> bool {
        for entry in entries {
            match entry {
                SessionEntry::Session(existing) if existing.id == id => {
                    *existing = record.clone();
                    existing.id = id;
                    return true;
                }
                SessionEntry::Folder(folder) => {
                    if Self::replace_record(&mut folder.children, id, record) {
                        return true;
                    }
                }
                _ => {}
            }
        }
        false
    }

    fn take_entry(entries: &mut Vec<SessionEntry>, path: &[usize]) -> Option<SessionEntry> {
        let (ix, parent) = path.split_last()?;
        let children = Self::children_mut(entries, parent)?;
        (*ix < children.len()).then(|| children.remove(*ix))
    }

    /// 取出 `removed` 后修正路径下标。
    fn shift_path_after_removal(mut path: SessionPath, removed: &[usize]) -> SessionPath {
        let Some((removed_ix, parent)) = removed.split_last() else {
            return path;
        };
        if path.len() > parent.len() && path.starts_with(parent) && path[parent.len()] > *removed_ix
        {
            path[parent.len()] -= 1;
        }
        path
    }
}

// 仅保护磁盘上仍待迁移的旧密码。新增的内存密码不应阻止其他会话保存。
fn has_pending_migration(previous: &[PersistedEntry], entries: &[SessionEntry]) -> bool {
    fn collect(entries: &[PersistedEntry], ids: &mut HashSet<u64>) {
        for entry in entries {
            match entry {
                PersistedEntry::Folder { children, .. } => collect(children, ids),
                PersistedEntry::Session {
                    id,
                    password: Some(password),
                    ..
                } if !password.is_empty() => {
                    ids.insert(*id);
                }
                _ => {}
            }
        }
    }

    fn pending(entries: &[SessionEntry], ids: &HashSet<u64>) -> bool {
        entries.iter().any(|entry| match entry {
            SessionEntry::Folder(folder) => pending(&folder.children, ids),
            SessionEntry::Session(record) => record.password.is_some() && ids.contains(&record.id),
        })
    }

    let mut ids = HashSet::new();
    collect(previous, &mut ids);
    !ids.is_empty() && pending(entries, &ids)
}

fn migrate_legacy_passwords(
    entries: &mut [SessionEntry],
    store: &dyn SecretStore,
) -> (usize, usize) {
    let mut migrated = 0;
    let mut failed = 0;
    for entry in entries {
        match entry {
            SessionEntry::Folder(folder) => {
                let (m, f) = migrate_legacy_passwords(&mut folder.children, store);
                migrated += m;
                failed += f;
            }
            SessionEntry::Session(record) => {
                if let Some(password) = record.password.take().filter(|s| !s.is_empty()) {
                    let account = session_password_account(record.id);
                    match store.set(&account, &password) {
                        Ok(()) => {
                            record.has_password = true;
                            migrated += 1;
                        }
                        Err(error) => {
                            eprintln!(
                                "[sessions] 迁移会话 {} 明文密码至密钥链失败（保留原文件不改写）：{error}",
                                record.id
                            );
                            record.password = Some(password);
                            failed += 1;
                        }
                    }
                }
            }
        }
    }
    (migrated, failed)
}

#[cfg(test)]
mod tests {
    use super::{
        PersistedEntry, SessionEntry, SessionFolder, SessionRecord, SessionTree,
        delete_entry_passwords, sync_record_password,
    };
    use crate::secret_store::{MemorySecretStore, SecretStore, session_password_account};

    #[cfg(unix)]
    #[test]
    fn duplicate_descriptor_does_not_extend_the_transaction() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("sessions.json");
        let guard = super::lock_profiles(&path).unwrap();
        let inherited = guard.0.try_clone().unwrap();
        drop(guard);
        let next = super::lock_profiles(&path).unwrap();
        drop(inherited);
        drop(next);
    }

    #[test]
    fn competing_process_cannot_block_or_overwrite_a_profile_edit() {
        const KEY: &str = "ALACRTERM_TEST_COMPETING_PROFILE";
        if let Some(path) = std::env::var_os(KEY) {
            let err = SessionTree::persist_to_path(std::path::Path::new(&path), 0, &[], &[], &[])
                .unwrap_err();
            assert_eq!(err.kind(), std::io::ErrorKind::WouldBlock);
            return;
        }
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("sessions.json");
        let mut guard = super::ProfileWrite::at(&path, 0).unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "session::tests::competing_process_cannot_block_or_overwrite_a_profile_edit",
            ])
            .env(KEY, &path)
            .spawn()
            .unwrap();
        let started = std::time::Instant::now();
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                assert!(status.success());
                break;
            }
            if started.elapsed() > std::time::Duration::from_secs(10) {
                let _ = child.kill();
                let _ = child.wait();
                panic!("competing writer blocked on the profile lock");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(!path.exists());
        assert_eq!(guard.commit(&[], &[], &[]).unwrap(), 1);
        drop(guard);
        assert!(SessionTree::persist_to_path(&path, 0, &[], &[], &[]).is_err());
    }

    #[test]
    fn moving_into_later_sibling_adjusts_path_and_rejects_cycles() {
        let mut tree = SessionTree::new(vec![
            SessionEntry::Folder(SessionFolder::new(1, "first".into())),
            SessionEntry::Folder(SessionFolder::new(2, "second".into())),
        ]);
        assert_eq!(tree.move_entry(&[0], &[1]), Some(vec![0]));
        assert!(tree.entry(&[0, 0]).is_some());
        assert!(tree.move_entry(&[0], &[0, 0]).is_none());
        tree.add_folder("third".into(), &[]);
        assert_eq!(tree.entry(&[1]).unwrap().id(), 3);
        assert!(!tree.remove(&[99]));
    }

    #[test]
    fn editing_finds_moved_record_by_id_and_preserves_neighbors() {
        let make = |id, host: &str| SessionRecord {
            id,
            name: "server".into(),
            user: "user".into(),
            host: host.into(),
            port: 22,
            password: Some(" old password ".into()),
            has_password: false,
            key_file: None,
            system: None,
        };
        let mut entries = vec![SessionEntry::Folder(SessionFolder {
            id: 1,
            name: "group".into(),
            children: vec![
                SessionEntry::Session(make(2, "neighbor")),
                SessionEntry::Session(make(3, "before")),
            ],
        })];
        let mut replacement = make(0, "after");
        replacement.port = 2222;
        replacement.password = None;
        replacement.key_file = Some("~/.ssh/id_prod".into());
        assert!(SessionTree::replace_record(&mut entries, 3, &replacement));
        let SessionEntry::Folder(folder) = &entries[0] else {
            panic!("expected folder");
        };
        let SessionEntry::Session(neighbor) = &folder.children[0] else {
            panic!("expected session");
        };
        let SessionEntry::Session(edited) = &folder.children[1] else {
            panic!("expected session");
        };
        assert_eq!(neighbor.host, "neighbor");
        assert_eq!(edited.id, 3);
        assert_eq!(edited.host, "after");
        assert_eq!(edited.port, 2222);
        assert!(edited.password.is_none());
        assert_eq!(edited.key_file.as_deref(), Some("~/.ssh/id_prod"));
        assert!(!SessionTree::replace_record(&mut entries, 99, &replacement));
        let stored = serde_json::to_string(&PersistedEntry::from(&entries[0])).unwrap();
        assert!(stored.contains("after"));
        assert!(!stored.contains("before"));
        assert!(!stored.contains("old password"));
    }

    #[test]
    fn old_x11_setting_is_ignored_and_no_longer_persisted() {
        for enabled in [false, true] {
            let json = format!(
                r#"{{"type":"session","id":1,"name":"old","user":"me","host":"localhost","port":22,"x11_forwarding":{enabled}}}"#
            );
            let stored: PersistedEntry = serde_json::from_str(&json).unwrap();
            let entry = SessionEntry::from(stored);
            let json = serde_json::to_string(&PersistedEntry::from(&entry)).unwrap();
            assert!(!json.contains("x11_forwarding"));
        }
    }

    #[test]
    fn persisted_ssh_session_never_writes_plaintext_password_and_round_trips_key_file() {
        let entry = SessionEntry::Folder(SessionFolder {
            id: 4,
            name: "Production".into(),
            children: vec![SessionEntry::Session(SessionRecord {
                id: 5,
                name: "Database".into(),
                user: "admin".into(),
                host: "db.example.com".into(),
                port: 2222,
                password: Some("saved password".into()),
                has_password: true,
                key_file: Some("/home/admin/.ssh/id_ed25519_db".into()),
                system: Some("ubuntu".into()),
            })],
        });

        let json = serde_json::to_string(&PersistedEntry::from(&entry))
            .expect("session record should serialize");
        assert!(!json.contains("saved password"));
        assert!(json.contains("\"has_password\":true"));
        assert!(json.contains("/home/admin/.ssh/id_ed25519_db"));
        assert!(json.contains("\"system\":\"ubuntu\""));

        let restored: PersistedEntry =
            serde_json::from_str(&json).expect("session record should deserialize");
        let SessionEntry::Folder(folder) = SessionEntry::from(restored) else {
            panic!("folder should be restored");
        };
        let SessionEntry::Session(record) = &folder.children[0] else {
            panic!("SSH session should be restored");
        };

        assert_eq!(folder.name, "Production");
        assert_eq!(record.host, "db.example.com");
        assert_eq!(record.port, 2222);
        assert!(record.password.is_none());
        assert!(record.has_password);
        assert_eq!(
            record.key_file.as_deref(),
            Some("/home/admin/.ssh/id_ed25519_db")
        );
        assert_eq!(record.system.as_deref(), Some("ubuntu"));
        let mut tree = SessionTree::new(vec![entry]);
        assert!(!tree.set_record_system(5, "old.example.com", 2222, "fedora"));
        assert!(!tree.set_record_system(5, "db.example.com", 22, "fedora"));
        assert!(!tree.set_record_system(5, "db.example.com", 2222, "ubuntu"));
        assert!(tree.set_record_system(5, "db.example.com", 2222, "fedora"));
        assert_eq!(
            tree.record_by_id(5).unwrap().request().system.as_deref(),
            Some("fedora")
        );
    }

    #[test]
    fn failed_migration_keeps_original_file_until_keychain_recovers() {
        struct Offline;
        impl SecretStore for Offline {
            fn get(&self, _: &str) -> Result<Option<String>, String> {
                unreachable!()
            }
            fn set(&self, _: &str, _: &str) -> Result<(), String> {
                Err("offline".into())
            }
            fn delete(&self, _: &str) -> Result<(), String> {
                unreachable!()
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.json");
        let original = r#"{"entries":[{"type":"folder","id":1,"name":"Prod","children":[
            {"type":"session","id":2,"name":"API","user":"dev","host":"localhost","port":22,"password":"legacy"}
        ]}]}"#;
        std::fs::write(&path, original).unwrap();
        let loaded = SessionTree::load_from_path_with_store(&path, &Offline);
        assert!(
            SessionTree::persist_to_path(&path, loaded.revision, &loaded.entries, &[], &[2])
                .is_err()
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);

        let store = MemorySecretStore::new();
        let recovered = SessionTree::load_from_path_with_store(&path, &store);
        SessionTree::persist_to_path(&path, recovered.revision, &recovered.entries, &[], &[2])
            .unwrap();
        assert_eq!(
            store.get(&session_password_account(2)).unwrap().as_deref(),
            Some("legacy")
        );
        assert!(!std::fs::read_to_string(&path).unwrap().contains("legacy"));
    }

    #[test]
    fn legacy_plaintext_passwords_migrate_to_secret_store_and_rewrite_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.json");
        std::fs::write(
            &path,
            r#"{
  "entries": [
    {
      "type": "folder",
      "id": 1,
      "name": "Prod",
      "children": [
        {
          "type": "session",
          "id": 2,
          "name": "API",
          "user": "deploy",
          "host": "10.0.0.10",
          "port": 22,
          "password": "super-secret-legacy-pw"
        }
      ]
    }
  ],
  "expanded": [1],
  "recent": [2]
}"#,
        )
        .unwrap();

        let store = MemorySecretStore::new();
        let loaded = SessionTree::load_from_path_with_store(&path, &store);

        // Secret migrated into store.
        assert_eq!(
            store.get(&session_password_account(2)).unwrap().as_deref(),
            Some("super-secret-legacy-pw")
        );

        // File rewritten without plaintext password.
        let rewritten = std::fs::read_to_string(&path).unwrap();
        assert!(!rewritten.contains("super-secret-legacy-pw"));
        assert!(rewritten.contains("\"has_password\": true"));

        // Record resolves password lazily from store.
        let SessionEntry::Folder(folder) = &loaded.entries[0] else {
            panic!("expected folder");
        };
        let SessionEntry::Session(record) = &folder.children[0] else {
            panic!("expected session");
        };
        assert!(record.has_password);
        assert!(record.password.is_none());
        assert_eq!(
            record.resolve_password(&store).as_deref(),
            Some("super-secret-legacy-pw")
        );

        // Deleting folder wipes nested secrets from store.
        delete_entry_passwords(&loaded.entries[0], &store);
        assert!(store.is_empty());
    }

    #[test]
    fn sync_record_password_updates_and_clears_secret_store() {
        let store = MemorySecretStore::new();
        let mut record = SessionRecord {
            id: 7,
            name: "Dev".into(),
            user: "dev".into(),
            host: "dev.local".into(),
            port: 22,
            password: Some("initial".into()),
            has_password: false,
            key_file: None,
            system: None,
        };

        sync_record_password(&mut record, &store);
        assert!(record.has_password);
        assert!(record.password.is_none());
        assert_eq!(record.resolve_password(&store).as_deref(), Some("initial"));

        // Clear password
        record.password = None;
        sync_record_password(&mut record, &store);
        assert!(!record.has_password);
        assert!(record.resolve_password(&store).is_none());
        assert!(store.is_empty());
    }

    #[test]
    fn debug_redacts_session_record_password() {
        let record = SessionRecord {
            id: 1,
            name: "Srv".into(),
            user: "root".into(),
            host: "127.0.0.1".into(),
            port: 22,
            password: Some("top-secret-password".into()),
            has_password: false,
            key_file: None,
            system: None,
        };
        let formatted = format!("{record:?}");
        assert!(!formatted.contains("top-secret-password"));
        assert!(formatted.contains("[REDACTED]"));
    }

    #[test]
    fn persisted_sessions_default_and_round_trip_recent_ids() {
        let legacy: super::PersistedSessions =
            serde_json::from_str(r#"{"entries":[],"expanded":[1]}"#).unwrap();
        assert!(legacy.recent.is_empty());

        let stored = super::PersistedSessions {
            revision: 1,
            entries: Vec::new(),
            expanded: vec![1],
            recent: vec![5, 2],
        };
        let json = serde_json::to_string(&stored).unwrap();
        let restored: super::PersistedSessions = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.recent, vec![5, 2]);
    }
}
