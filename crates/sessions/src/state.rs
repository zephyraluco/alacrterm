//! Frequently changing metadata. Profile commits invalidate older snapshots.
use crate::session::{LoadedSessions, SessionEntry};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, io, path::Path};

#[derive(Serialize, Deserialize)]
struct State {
    revision: u64,
    expanded: Vec<u64>,
    recent: Vec<u64>,
    systems: BTreeMap<u64, Endpoint>,
}

#[derive(Serialize, Deserialize)]
struct Endpoint {
    host: String,
    port: u16,
    system: String,
}

#[cfg(test)]
fn save(
    path: &Path,
    revision: u64,
    entries: &[SessionEntry],
    expanded: &[u64],
    recent: &[u64],
) -> io::Result<()> {
    snapshot(revision, entries, expanded, recent).save(path)
}

fn snapshot(revision: u64, entries: &[SessionEntry], expanded: &[u64], recent: &[u64]) -> State {
    fn collect(entries: &[SessionEntry], systems: &mut BTreeMap<u64, Endpoint>) {
        for entry in entries {
            match entry {
                SessionEntry::Folder(folder) => collect(&folder.children, systems),
                SessionEntry::Session(record) => {
                    if let Some(system) = &record.system {
                        systems.insert(
                            record.id,
                            Endpoint {
                                host: record.host.clone(),
                                port: record.port,
                                system: system.clone(),
                            },
                        );
                    }
                }
            }
        }
    }
    let mut systems = BTreeMap::new();
    collect(entries, &mut systems);
    State {
        revision,
        expanded: expanded.to_vec(),
        recent: recent.to_vec(),
        systems,
    }
}

impl State {
    fn save(&self, path: &Path) -> io::Result<()> {
        // Only the background writer retries. Never stall the UI or shutdown
        // indefinitely behind an unrelated instance waiting on a keychain prompt.
        let start = std::time::Instant::now();
        let _guard = loop {
            match crate::session::ProfileWrite::at(path, self.revision) {
                Ok(guard) => break guard,
                Err(error)
                    if error.kind() == io::ErrorKind::WouldBlock
                        && start.elapsed() < std::time::Duration::from_secs(1) =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                Err(error) => return Err(error),
            }
        };
        foundation::atomic_file::write(
            &path.with_extension("state.json"),
            &serde_json::to_vec(self)?,
        )
    }
}

pub(crate) fn restore(path: &Path, loaded: &mut LoadedSessions) {
    fn apply(entries: &mut [SessionEntry], systems: &BTreeMap<u64, Endpoint>) {
        for entry in entries {
            match entry {
                SessionEntry::Folder(folder) => apply(&mut folder.children, systems),
                SessionEntry::Session(record) => {
                    if let Some(endpoint) = systems.get(&record.id)
                        && endpoint.host == record.host
                        && endpoint.port == record.port
                    {
                        record.system = Some(endpoint.system.clone());
                    }
                }
            }
        }
    }
    if let Ok(bytes) = std::fs::read(path.with_extension("state.json"))
        && let Ok(state) = serde_json::from_slice::<State>(&bytes)
        && state.revision == loaded.revision
    {
        loaded.expanded = state.expanded;
        loaded.recent = state.recent;
        apply(&mut loaded.entries, &state.systems);
    }
}

/// A single writer and one replaceable pending snapshot. No secrets cross threads.
#[derive(Default)]
pub struct StateWriter {
    pending: std::sync::Arc<std::sync::Mutex<Option<State>>>,
    worker: Option<(std::sync::mpsc::SyncSender<()>, std::thread::JoinHandle<()>)>,
}

impl StateWriter {
    pub fn enqueue(
        &mut self,
        revision: u64,
        entries: &[SessionEntry],
        expanded: &[u64],
        recent: &[u64],
    ) {
        self.enqueue_at(
            crate::sessions_config_path(),
            snapshot(revision, entries, expanded, recent),
        );
    }

    fn enqueue_at(&mut self, path: std::path::PathBuf, state: State) {
        *self.pending.lock().unwrap() = Some(state);
        let (notify, _) = self.worker.get_or_insert_with(|| {
            let pending = self.pending.clone();
            let (notify, wake) = std::sync::mpsc::sync_channel(1);
            let task = std::thread::spawn(move || {
                while wake.recv().is_ok() {
                    let state = pending.lock().unwrap().take();
                    if let Some(state) = state
                        && let Err(error) = state.save(&path)
                    {
                        eprintln!("[sessions] 保存会话状态失败：{error}");
                    }
                }
            });
            (notify, task)
        });
        // A full wake channel already guarantees the latest snapshot will be taken.
        let _ = notify.try_send(());
    }
}
impl Drop for StateWriter {
    fn drop(&mut self) {
        if let Some((notify, task)) = self.worker.take() {
            drop(notify);
            let _ = task.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        secret_store::MemorySecretStore,
        session::{SessionRecord, SessionTree},
    };

    #[test]
    fn shutdown_drains_the_latest_coalesced_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.json");
        let revision = SessionTree::persist_to_path(&path, 0, &[], &[], &[]).unwrap();
        let mut writer = StateWriter::default();
        for id in 1..=100 {
            writer.enqueue_at(path.clone(), snapshot(revision, &[], &[], &[id]));
        }
        drop(writer);
        assert_eq!(
            SessionTree::load_from_path_with_store(&path, &MemorySecretStore::new()).recent,
            [100]
        );
    }

    #[test]
    fn concurrent_writers_reject_stale_profiles_and_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.json");
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let jobs = [1, 2].map(|id| {
                let path = &path;
                let barrier = &barrier;
                scope.spawn(move || {
                    barrier.wait();
                    SessionTree::persist_to_path(path, 0, &[], &[], &[id])
                })
            });
            assert_eq!(
                jobs.map(|j| j.join().unwrap())
                    .iter()
                    .filter(|r| r.is_ok())
                    .count(),
                1
            );
        });
        save(&path, 1, &[], &[], &[9]).unwrap();
        assert!(save(&path, 0, &[], &[], &[7]).is_err());
        let loaded = SessionTree::load_from_path_with_store(&path, &MemorySecretStore::new());
        assert_eq!(loaded.recent, [9]);
    }

    #[test]
    fn metadata_survives_restart_without_rewriting_profiles_or_copying_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.json");
        let store = MemorySecretStore::new();
        let load = || SessionTree::load_from_path_with_store(&path, &store);
        let mut record = SessionRecord {
            id: 1,
            name: "server".into(),
            host: "host".into(),
            port: 22,
            user: "me".into(),
            password: None,
            has_password: false,
            key_file: None,
            system: None,
        };
        let rev = SessionTree::persist_to_path(
            &path,
            0,
            &[SessionEntry::Session(record.clone())],
            &[],
            &[],
        )
        .unwrap();
        let original = std::fs::read(&path).unwrap();
        record.password = Some("never-store".into());
        record.system = Some("ubuntu".into());
        save(
            &path,
            rev,
            &[SessionEntry::Session(record.clone())],
            &[],
            &[1],
        )
        .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), original);
        let state = path.with_extension("state.json");
        assert!(
            !std::fs::read_to_string(&state)
                .unwrap()
                .contains("never-store")
        );
        let loaded = load();
        assert_eq!(loaded.recent, [1]);
        assert_eq!(
            SessionTree::new(loaded.entries)
                .record_by_id(1)
                .unwrap()
                .system
                .as_deref(),
            Some("ubuntu")
        );
        record.host = "other".into();
        save(&path, rev, &[SessionEntry::Session(record)], &[], &[1]).unwrap();
        assert!(
            SessionTree::new(load().entries)
                .record_by_id(1)
                .unwrap()
                .system
                .is_none()
        );
        SessionTree::persist_to_path(&path, rev, &[], &[], &[]).unwrap();
        assert!(load().recent.is_empty());
        std::fs::write(state, b"broken").unwrap();
        assert!(load().recent.is_empty());
    }
}
