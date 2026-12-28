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

pub(crate) fn save(
    path: &Path,
    revision: u64,
    entries: &[SessionEntry],
    expanded: &[u64],
    recent: &[u64],
) -> io::Result<()> {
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
    let state = State {
        revision,
        expanded: expanded.to_vec(),
        recent: recent.to_vec(),
        systems,
    };
    foundation::atomic_file::write(
        &path.with_extension("state.json"),
        &serde_json::to_vec(&state)?,
    )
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        secret_store::MemorySecretStore,
        session::{SessionRecord, SessionTree},
    };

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
        let rev =
            SessionTree::persist_to_path(&path, &[SessionEntry::Session(record.clone())], &[], &[])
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
        SessionTree::persist_to_path(&path, &[], &[], &[]).unwrap();
        assert!(load().recent.is_empty());
        std::fs::write(state, b"broken").unwrap();
        assert!(load().recent.is_empty());
    }
}
