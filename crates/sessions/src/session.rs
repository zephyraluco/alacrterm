//! Saved session models, persistence, connection requests and tree operations.
use std::fmt;
use std::path::Path;

pub use foundation::secret::LoginPassword;
use foundation::secret::SecretString;

use foundation::shell::Shell;
use serde::{Deserialize, Serialize};

use crate::vault::{self, EncryptedPassword};

/// 新建时指定目录，编辑时校验打开表单或认证时的快照。
pub enum SaveTarget<'a> {
    New(&'a [usize]),
    Edit(&'a SessionRecord),
}

pub enum PasswordChange {
    Keep,
    Clear,
    Set(SecretString),
    Repair(SecretString),
}

#[derive(Clone, Debug)]
pub struct SessionRequest {
    pub session_id: Option<u64>,
    pub name: Option<String>,
    pub system: Option<String>,
    pub target: SessionTarget,
}

/// Saved launch intent without terminal, GUI, or transport dependencies.
#[derive(Clone, Debug)]
pub enum SessionTarget {
    Local(Shell),
    Ssh {
        host: String,
        port: u16,
        user: String,
        password: LoginPassword,
        key_file: Option<String>,
    },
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
    pub password: Option<EncryptedPassword>,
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
            .field("key_file", &self.key_file)
            .field("system", &self.system)
            .finish()
    }
}

impl SessionRecord {
    /// 仅比较影响连接和凭据的字段，不受重命名、移动和系统探测影响。
    pub fn same_connection(&self, other: &Self) -> bool {
        self.id == other.id
            && self.host == other.host
            && self.port == other.port
            && self.user == other.user
            && self.key_file == other.key_file
            && self.password == other.password
    }

    pub fn request(&self, profile: &Path) -> anyhow::Result<SessionRequest> {
        let password = if self.password.is_some() {
            let bytes = self.decrypt(&vault::cipher(&vault::key_path(profile), false)?)?;
            LoginPassword::Saved(std::str::from_utf8(&bytes)?.into())
        } else {
            LoginPassword::Absent
        };
        Ok(self.request_with_password(password))
    }
    pub fn request_with_password(&self, password: LoginPassword) -> SessionRequest {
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
        #[serde(default, skip_serializing_if = "Option::is_none")]
        password: Option<EncryptedPassword>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key_file: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        system: Option<String>,
    },
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct PersistedSessions {
    // Only used to match old sessions.state.json files on import.
    #[serde(rename = "revision", skip_serializing)]
    legacy_revision: Option<u64>,
    entries: Vec<PersistedEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    recent: Vec<u64>,
}

/// Persisted session tree state loaded from `config/sessions.json`.
#[derive(Default)]
pub struct LoadedSessions {
    pub fingerprint: Option<u64>,
    pub entries: Vec<SessionEntry>,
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
                password: record.password.clone(),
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
                key_file,
                system,
            } => Self::Session(SessionRecord {
                id,
                name,
                user,
                host,
                port,
                password,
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
/// Hold the profile lock across key initialization and atomic replacement.
pub struct ProfileWrite {
    _lock: ProfileLock,
    path: std::path::PathBuf,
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

// In-memory change detection only. Never written to the profile.
fn fingerprint(bytes: &[u8]) -> u64 {
    use std::hash::{DefaultHasher, Hasher};
    let mut hash = DefaultHasher::new();
    hash.write(bytes);
    hash.finish()
}

impl ProfileWrite {
    /// 仅在后台调用，短暂等待同一配置的元数据写入。文件内容冲突直接返回。
    pub fn begin(path: &Path, expected: Option<u64>) -> std::io::Result<Self> {
        let start = std::time::Instant::now();
        loop {
            match Self::at(path, expected) {
                Ok(guard) => return Ok(guard),
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        && start.elapsed() < std::time::Duration::from_secs(1) =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                Err(error) => return Err(error),
            }
        }
    }

    fn at(path: &Path, expected: Option<u64>) -> std::io::Result<Self> {
        let lock = lock_profiles(path)?;
        let current = match std::fs::read(path) {
            Ok(bytes) => Some(fingerprint(&bytes)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        if current != expected {
            return Err(std::io::Error::other(
                "会话已被其他实例修改，请重新加载后再试",
            ));
        }
        Ok(Self {
            _lock: lock,
            path: path.to_owned(),
        })
    }

    pub fn commit(self, entries: &[SessionEntry], recent: &[u64]) -> std::io::Result<u64> {
        let stored = PersistedSessions {
            legacy_revision: None,
            entries: entries.iter().map(PersistedEntry::from).collect(),
            recent: recent.to_vec(),
        };
        let mut bytes = serde_json::to_vec_pretty(&stored)?;
        bytes.push(b'\n');
        foundation::atomic_file::write(&self.path, &bytes)?;
        Ok(fingerprint(&bytes))
    }
}

pub(crate) fn records(entries: &[SessionEntry]) -> impl Iterator<Item = &SessionRecord> {
    let mut stack = vec![entries.iter()];
    std::iter::from_fn(move || {
        loop {
            match stack.last_mut()?.next() {
                Some(SessionEntry::Session(r)) => return Some(r),
                Some(SessionEntry::Folder(f)) => stack.push(f.children.iter()),
                None => {
                    stack.pop();
                }
            }
        }
    })
}

fn find_mut(entries: &mut [SessionEntry], id: u64) -> Option<&mut SessionRecord> {
    entries.iter_mut().find_map(|entry| match entry {
        SessionEntry::Session(r) if r.id == id => Some(r),
        SessionEntry::Folder(f) => find_mut(&mut f.children, id),
        _ => None,
    })
}

impl SessionTree {
    pub fn entries(&self) -> &[SessionEntry] {
        &self.entries
    }

    pub fn path_by_id(&self, id: u64) -> Option<SessionPath> {
        fn find(entries: &[SessionEntry], id: u64, path: &mut SessionPath) -> bool {
            for (ix, entry) in entries.iter().enumerate() {
                path.push(ix);
                match entry {
                    entry if entry.id() == id => return true,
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
        find(self.entries(), id, &mut path).then_some(path)
    }

    fn records(&self) -> impl Iterator<Item = &SessionRecord> {
        records(&self.entries)
    }

    pub fn record_by_id(&self, id: u64) -> Option<&SessionRecord> {
        self.records().find(|r| r.id == id)
    }

    pub fn merge_systems(&mut self, current: &Self) {
        crate::state::merge_systems(&mut self.entries, current.entries());
    }

    pub fn set_record_system(&mut self, id: u64, host: &str, port: u16, system: &str) -> bool {
        let Some(record) = find_mut(&mut self.entries, id) else {
            return false;
        };
        if record.host != host || record.port != port || record.system.as_deref() == Some(system) {
            return false;
        }
        record.system = Some(system.to_owned());
        true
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

    /// 在配置锁内先确定绑定密文的 ID，验证和加密成功后才修改树。
    pub fn save_record(
        &mut self,
        profile: &Path,
        mut record: SessionRecord,
        target: SaveTarget<'_>,
        change: PasswordChange,
    ) -> anyhow::Result<()> {
        let existing = match target {
            SaveTarget::New(path) => {
                anyhow::ensure!(
                    path.is_empty() || matches!(self.entry(path), Some(SessionEntry::Folder(_))),
                    "会话目录已变更"
                );
                record.id = self
                    .next_id
                    .checked_add(1)
                    .ok_or_else(|| anyhow::anyhow!("会话 ID 已用尽"))?;
                None
            }
            SaveTarget::Edit(expected) => {
                let old = self
                    .record_by_id(expected.id)
                    .ok_or_else(|| anyhow::anyhow!("会话不存在"))?;
                anyhow::ensure!(old.same_connection(expected), "连接配置已变更，请重试");
                record.id = old.id;
                if record.name == expected.name {
                    record.name.clone_from(&old.name);
                } else {
                    anyhow::ensure!(old.name == expected.name, "会话名称已变更，请重试");
                }
                record.system = if old.host == record.host && old.port == record.port {
                    old.system.clone()
                } else {
                    None
                };
                Some(old)
            }
        };
        match change {
            PasswordChange::Keep => {
                let old = existing.ok_or_else(|| anyhow::anyhow!("没有可保留的会话"))?;
                anyhow::ensure!(
                    old.password.is_none()
                        || (old.host == record.host
                            && old.port == record.port
                            && old.user == record.user),
                    "连接目标已更改，请重新输入密码或选择清除已保存的密码"
                );
                record.password = old.password.clone();
            }
            PasswordChange::Clear => record.password = None,
            PasswordChange::Set(secret) => {
                self.encrypt_at(&mut record, secret.expose(), &vault::key_path(profile))?
            }
            PasswordChange::Repair(secret) => self.repair_at(
                existing,
                &mut record,
                secret.expose(),
                &vault::key_path(profile),
            )?,
        }
        if let SaveTarget::New(path) = target {
            let children = Self::children_mut(&mut self.entries, path)
                .ok_or_else(|| anyhow::anyhow!("会话目录已变更"))?;
            self.next_id = record.id;
            children.push(SessionEntry::Session(record));
        } else {
            anyhow::ensure!(
                Self::replace_record(&mut self.entries, record),
                "会话不存在"
            );
        }
        Ok(())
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

    pub fn remove(&mut self, path: &[usize]) -> Option<SessionEntry> {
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

    pub fn load_from_path(path: &Path) -> LoadedSessions {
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
                    fingerprint: Some(fingerprint(text.as_bytes())),
                    entries: stored.entries.into_iter().map(Into::into).collect(),
                    recent: stored.recent,
                };
                if let Some(legacy) = stored.legacy_revision {
                    crate::state::restore_legacy(path, legacy, &mut loaded);
                }
                loaded
            }
            Err(error) => {
                eprintln!("[sessions] 解析会话记录 {} 失败：{error}", path.display());
                LoadedSessions::default()
            }
        }
    }

    /// 仅在应用加载自己的配置时尝试导入，普通文件读取不触碰系统用户目录。
    pub fn import_legacy_key(&self, profile: &Path) -> anyhow::Result<()> {
        if !self.records().any(|r| r.password.is_some()) {
            return Ok(());
        }
        if let Some(base) = dirs::data_local_dir() {
            let app = if cfg!(debug_assertions) {
                "alacrterm-dev-keys"
            } else {
                "alacrterm-keys"
            };
            vault::import_key(profile, self.entries(), &base.join(app).join("vault.key"))?;
        }
        Ok(())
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
        expected: Option<u64>,
        entries: &[SessionEntry],
        recent: &[u64],
    ) -> std::io::Result<u64> {
        ProfileWrite::at(path, expected)?.commit(entries, recent)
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
    fn replace_record(entries: &mut [SessionEntry], record: SessionRecord) -> bool {
        let Some(existing) = find_mut(entries, record.id) else {
            return false;
        };
        *existing = record;
        true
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

impl SessionTree {
    fn encrypt_at(
        &self,
        record: &mut SessionRecord,
        password: &str,
        path: &Path,
    ) -> anyhow::Result<()> {
        let cipher = self.verified_cipher(path)?;
        record.seal(&cipher, password)
    }

    /// 仅在原密文仍不可读且其他记录可以验证本地密钥时，允许登录后替换。
    fn repair_at(
        &self,
        existing: Option<&SessionRecord>,
        record: &mut SessionRecord,
        password: &str,
        path: &Path,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            record.password.is_some() && existing.is_some_and(|r| r.same_connection(record)),
            "连接配置已变更，未替换密码"
        );
        let cipher = self.verified_cipher(path)?;
        anyhow::ensure!(record.decrypt(&cipher).is_err(), "原密码已恢复，已取消替换");
        record.seal(&cipher, password)
    }

    fn verified_cipher(&self, path: &Path) -> anyhow::Result<chacha20poly1305::XChaCha20Poly1305> {
        let mut existing = self.records().filter(|r| r.password.is_some()).peekable();
        let empty = existing.peek().is_none();
        let cipher = vault::cipher(path, empty)?;
        anyhow::ensure!(
            empty || existing.any(|r| r.decrypt(&cipher).is_ok()),
            "无法验证现有密码，请检查 vault.key 或清除损坏的密码"
        );
        Ok(cipher)
    }
}
#[cfg(test)]
mod tests {
    use super::{
        PersistedEntry, SaveTarget, SessionEntry, SessionFolder, SessionRecord, SessionTree,
    };
    fn ssh() -> SessionRecord {
        SessionRecord {
            id: 7,
            name: "test".into(),
            user: "me".into(),
            host: "example.invalid".into(),
            port: 22,
            password: None,
            key_file: None,
            system: None,
        }
    }

    #[test]
    fn encrypted_profiles_move_with_their_sibling_key() {
        use super::{LoginPassword, PasswordChange, SessionTarget};
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("sessions.json");
        let mut tree = SessionTree::new(vec![]);
        let write = super::ProfileWrite::begin(&profile, None).unwrap();
        tree.save_record(
            &profile,
            ssh(),
            SaveTarget::New(&[]),
            PasswordChange::Set("test password".into()),
        )
        .unwrap();
        write.commit(tree.entries(), &[1]).unwrap();
        let key = dir.path().join("vault.key");
        assert_eq!(std::fs::metadata(&key).unwrap().len(), 32);
        let other = tempfile::tempdir().unwrap();
        let moved = other.path().join("sessions.json");
        std::fs::copy(&profile, &moved).unwrap();
        let loaded = SessionTree::load_from_path(&moved);
        let other_tree = SessionTree::new(loaded.entries);
        let r = other_tree.record_by_id(1).unwrap();
        assert!(r.request(&moved).is_err());
        let wrong = dir.path().join("wrong.key");
        crate::vault::cipher(&wrong, true).unwrap();
        crate::vault::import_key(&moved, other_tree.entries(), &wrong).unwrap();
        assert!(!other.path().join("vault.key").exists());
        crate::vault::import_key(&moved, other_tree.entries(), &key).unwrap();
        crate::vault::import_key(&moved, other_tree.entries(), &wrong).unwrap();
        let SessionTarget::Ssh {
            password: LoginPassword::Saved(secret),
            ..
        } = r.request(&moved).unwrap().target
        else {
            panic!("missing saved password")
        };
        assert_eq!(secret.expose(), "test password");
        assert!(key.exists());
    }

    #[test]
    fn edits_preserve_credentials_only_for_the_same_target() {
        use super::PasswordChange::*;
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("sessions.json");
        let mut record = ssh();
        let tree = SessionTree::new(vec![]);
        tree.encrypt_at(&mut record, "saved", &dir.path().join("vault.key"))
            .unwrap();
        let mut tree = SessionTree::new(vec![SessionEntry::Session(record.clone())]);
        let mut edit = record.clone();
        edit.name = "new name".into();
        edit.password = None;
        tree.save_record(&profile, edit.clone(), SaveTarget::Edit(&record), Keep)
            .unwrap();
        assert!(
            tree.record_by_id(record.id)
                .unwrap()
                .same_connection(&record)
        );
        let mut conflicting = edit.clone();
        conflicting.name = "another name".into();
        assert!(
            tree.save_record(&profile, conflicting, SaveTarget::Edit(&record), Keep)
                .is_err()
        );
        let record = tree.record_by_id(record.id).unwrap().clone();
        edit.user.push('x');
        assert!(
            tree.save_record(&profile, edit.clone(), SaveTarget::Edit(&record), Keep)
                .is_err()
        );
        assert!(
            tree.record_by_id(record.id)
                .unwrap()
                .same_connection(&record)
        );
        tree.save_record(&profile, edit, SaveTarget::Edit(&record), Clear)
            .unwrap();
        assert!(tree.record_by_id(record.id).unwrap().password.is_none());
        assert!(
            tree.save_record(&profile, record.clone(), SaveTarget::Edit(&record), Keep)
                .is_err()
        );
    }

    #[test]
    fn published_tree_merges_probe_results_by_id_and_endpoint() {
        use super::PasswordChange::Clear;
        let profile = std::path::Path::new("sessions.json");
        let mut current = SessionTree::new(vec![]);
        assert!(current.add_folder("group".into(), &[]));
        assert!(
            current
                .save_record(profile, ssh(), SaveTarget::New(&[9]), Clear)
                .is_err()
        );
        current
            .save_record(profile, ssh(), SaveTarget::New(&[0]), Clear)
            .unwrap();
        assert_eq!(current.path_by_id(2), Some(vec![0, 0]));
        let mut next = current.clone();
        next.move_entry(&[0, 0], &[]).unwrap();
        assert!(current.set_record_system(2, "example.invalid", 22, "Linux"));
        next.merge_systems(&current);
        assert_eq!(
            next.record_by_id(2).unwrap().system.as_deref(),
            Some("Linux")
        );
        let record = next.record_by_id(2).unwrap().clone();
        let mut edit = record.clone();
        edit.port += 1;
        next.save_record(profile, edit, SaveTarget::Edit(&record), Clear)
            .unwrap();
        next.merge_systems(&current);
        assert!(next.record_by_id(2).unwrap().system.is_none());
    }

    #[test]
    fn encrypted_profile_reopens_and_binds_password_to_target() {
        let dir = tempfile::tempdir().unwrap();
        let key = dir.path().join("vault.key");
        let path = dir.path().join("sessions.json");
        let tree = SessionTree::new(vec![]);
        let mut record = ssh();
        let password = "  密码 test  ";
        tree.encrypt_at(&mut record, password, &key).unwrap();
        let first = serde_json::to_string(&record.password).unwrap();
        tree.encrypt_at(&mut record, password, &key).unwrap();
        assert_ne!(first, serde_json::to_string(&record.password).unwrap());
        let entries = [SessionEntry::Session(record)];
        SessionTree::persist_to_path(&path, None, &entries, &[]).unwrap();
        let json = std::fs::read_to_string(&path).unwrap();
        let stored: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert!(stored["entries"][0]["password"].is_string());
        assert!(!json.contains(password));
        let tree = SessionTree::new(SessionTree::load_from_path(&path).entries);
        let mut restored = tree.record_by_id(7).unwrap().clone();
        let cipher = crate::vault::cipher(&key, false).unwrap();
        restored.name = "renamed".into();
        assert_eq!(&**restored.decrypt(&cipher).unwrap(), password.as_bytes());
        restored.id += 1;
        assert!(restored.decrypt(&cipher).is_err());
        restored.id -= 1;
        restored.host.push('x');
        assert!(restored.decrypt(&cipher).is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&key).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn connection_snapshot_tracks_credentials_but_not_display_changes() {
        let original = ssh();
        let mut edited = original.clone();
        edited.name.push_str(" new");
        edited.system = Some("linux".into());
        assert!(original.same_connection(&edited));
        edited.key_file = Some("new_key".into());
        assert!(!original.same_connection(&edited));
        let mut edited = original.clone();
        edited.port += 1;
        assert!(!original.same_connection(&edited));
        let key = tempfile::tempdir().unwrap();
        let mut edited = original.clone();
        SessionTree::new(vec![])
            .encrypt_at(&mut edited, "new", &key.path().join("vault.key"))
            .unwrap();
        assert!(!original.same_connection(&edited));
    }

    #[test]
    fn damaged_first_password_does_not_block_other_records() {
        let dir = tempfile::tempdir().unwrap();
        let key = dir.path().join("vault.key");
        let mut first = ssh();
        let mut second = ssh();
        second.id = first.id + 1;
        let empty = SessionTree::new(vec![]);
        empty.encrypt_at(&mut first, "one", &key).unwrap();
        empty.encrypt_at(&mut second, "two", &key).unwrap();
        first.host.push_str(".changed");
        let tree = SessionTree::new(vec![
            SessionEntry::Session(first.clone()),
            SessionEntry::Session(second.clone()),
        ]);
        for r in [&mut first, &mut second] {
            tree.encrypt_at(r, "fixed", &key).unwrap();
            assert_eq!(
                &**r.decrypt(&crate::vault::cipher(&key, false).unwrap())
                    .unwrap(),
                b"fixed"
            );
        }
    }

    #[test]
    fn login_repair_requires_current_record_and_verified_key() {
        let dir = tempfile::tempdir().unwrap();
        let key = dir.path().join("vault.key");
        let mut valid = ssh();
        SessionTree::new(vec![])
            .encrypt_at(&mut valid, "original", &key)
            .unwrap();
        let mut damaged = valid.clone();
        damaged.id += 1;
        let only = SessionTree::new(vec![SessionEntry::Session(damaged.clone())]);
        assert!(
            only.repair_at(only.record_by_id(damaged.id), &mut damaged, "new", &key)
                .is_err()
        );
        let tree = SessionTree::new(vec![
            SessionEntry::Session(damaged.clone()),
            SessionEntry::Session(valid.clone()),
        ]);
        assert!(
            tree.repair_at(tree.record_by_id(valid.id), &mut valid, "new", &key)
                .is_err()
        );
        let mut stale = damaged.clone();
        stale.user.push('x');
        assert!(
            tree.repair_at(tree.record_by_id(stale.id), &mut stale, "new", &key)
                .is_err()
        );
        tree.repair_at(tree.record_by_id(damaged.id), &mut damaged, "new", &key)
            .unwrap();
        let cipher = crate::vault::cipher(&key, false).unwrap();
        assert_eq!(&**damaged.decrypt(&cipher).unwrap(), b"new");
        assert_eq!(&**valid.decrypt(&cipher).unwrap(), b"original");
    }

    #[test]
    fn missing_or_wrong_key_never_replaces_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let key = dir.path().join("vault.key");
        let mut record = ssh();
        SessionTree::new(vec![])
            .encrypt_at(&mut record, "old", &key)
            .unwrap();
        let tree = SessionTree::new(vec![SessionEntry::Session(record.clone())]);
        let original = std::fs::read(&key).unwrap();
        std::fs::remove_file(&key).unwrap();
        assert!(tree.encrypt_at(&mut record, "new", &key).is_err());
        assert!(!key.exists());
        crate::vault::cipher(&key, true).unwrap();
        assert!(tree.encrypt_at(&mut record, "new", &key).is_err());
        std::fs::write(&key, [0; 3]).unwrap();
        assert!(tree.encrypt_at(&mut record, "new", &key).is_err());
        assert_eq!(std::fs::read(&key).unwrap(), [0; 3]);
        std::fs::write(&key, original).unwrap();
        let cipher = crate::vault::cipher(&key, false).unwrap();
        assert_eq!(&**record.decrypt(&cipher).unwrap(), b"old");
    }

    #[test]
    fn credential_replacement_and_removal_follow_profile_commit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.json");
        let key = dir.path().join("vault.key");
        let mut record = ssh();
        SessionTree::new(vec![])
            .encrypt_at(&mut record, "original", &key)
            .unwrap();
        let save = |rev, record: &SessionRecord| {
            SessionTree::persist_to_path(&path, rev, &[SessionEntry::Session(record.clone())], &[])
        };
        let load = || SessionTree::new(SessionTree::load_from_path(&path).entries);
        let rev = save(None, &record).unwrap();
        load().encrypt_at(&mut record, "replacement", &key).unwrap();
        assert!(save(None, &record).is_err());
        let cipher = crate::vault::cipher(&key, false).unwrap();
        assert_eq!(
            &**load().record_by_id(7).unwrap().decrypt(&cipher).unwrap(),
            b"original"
        );
        let rev = save(Some(rev), &record).unwrap();
        assert_eq!(
            &**load().record_by_id(7).unwrap().decrypt(&cipher).unwrap(),
            b"replacement"
        );
        record.password = None;
        save(Some(rev), &record).unwrap();
        assert!(load().record_by_id(7).unwrap().password.is_none());
        assert!(
            !std::fs::read_to_string(path)
                .unwrap()
                .contains("\"password\"")
        );
    }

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
            let err = SessionTree::persist_to_path(std::path::Path::new(&path), None, &[], &[])
                .unwrap_err();
            assert_eq!(err.kind(), std::io::ErrorKind::WouldBlock);
            return;
        }
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("sessions.json");
        let guard = super::ProfileWrite::at(&path, None).unwrap();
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
        guard.commit(&[], &[]).unwrap();
        assert!(SessionTree::persist_to_path(&path, None, &[], &[]).is_err());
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
        assert!(tree.remove(&[99]).is_none());
    }

    #[test]
    fn editing_finds_moved_record_by_id_and_preserves_neighbors() {
        let make = |id, host: &str| SessionRecord {
            id,
            name: "server".into(),
            user: "user".into(),
            host: host.into(),
            port: 22,
            password: None,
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
        let mut replacement = make(3, "after");
        replacement.port = 2222;
        replacement.key_file = Some("~/.ssh/id_prod".into());
        assert!(SessionTree::replace_record(&mut entries, replacement));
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
        assert!(!SessionTree::replace_record(
            &mut entries,
            make(99, "missing")
        ));
        let stored = serde_json::to_string(&PersistedEntry::from(&entries[0])).unwrap();
        assert!(stored.contains("after"));
        assert!(!stored.contains("before"));
        assert!(!stored.contains("password"));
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
    fn passwordless_session_omits_credentials_and_round_trips_key_file() {
        let entry = SessionEntry::Folder(SessionFolder {
            id: 4,
            name: "Production".into(),
            children: vec![SessionEntry::Session(SessionRecord {
                id: 5,
                name: "Database".into(),
                user: "admin".into(),
                host: "db.example.com".into(),
                port: 2222,
                password: None,
                key_file: Some("/home/admin/.ssh/id_ed25519_db".into()),
                system: Some("ubuntu".into()),
            })],
        });

        let json = serde_json::to_string(&PersistedEntry::from(&entry))
            .expect("session record should serialize");
        assert!(!json.contains("password"));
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
            tree.record_by_id(5)
                .unwrap()
                .request(std::path::Path::new("sessions.json"))
                .unwrap()
                .system
                .as_deref(),
            Some("fedora")
        );
    }

    #[test]
    fn persisted_sessions_default_and_round_trip_recent_ids() {
        let legacy: super::PersistedSessions =
            serde_json::from_str(r#"{"entries":[],"expanded":[1]}"#).unwrap();
        assert!(legacy.recent.is_empty());

        let stored = super::PersistedSessions {
            legacy_revision: Some(1),
            entries: Vec::new(),
            recent: vec![5, 2],
        };
        let json = serde_json::to_string(&stored).unwrap();
        assert!(!json.contains("revision"));
        let restored: super::PersistedSessions = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.recent, vec![5, 2]);
    }
}
