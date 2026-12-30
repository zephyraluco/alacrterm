//! Merge concurrent system probes and read legacy metadata until the next profile save.
use crate::session::{LoadedSessions, SessionEntry};
use serde::Deserialize;
use std::{collections::BTreeMap, path::Path};

#[derive(Deserialize)]
struct LegacyState {
    revision: u64,
    recent: Vec<u64>,
    systems: BTreeMap<u64, Endpoint>,
}

#[derive(Deserialize)]
struct Endpoint {
    host: String,
    port: u16,
    system: String,
}

fn systems(entries: &[SessionEntry]) -> BTreeMap<u64, Endpoint> {
    crate::session::records(entries)
        .filter_map(|r| {
            let system = r.system.as_ref()?;
            Some((
                r.id,
                Endpoint {
                    host: r.host.clone(),
                    port: r.port,
                    system: system.clone(),
                },
            ))
        })
        .collect()
}

pub(crate) fn merge_systems(entries: &mut [SessionEntry], current: &[SessionEntry]) {
    apply_systems(entries, &systems(current));
}

fn apply_systems(entries: &mut [SessionEntry], systems: &BTreeMap<u64, Endpoint>) {
    for entry in entries {
        match entry {
            SessionEntry::Folder(folder) => apply_systems(&mut folder.children, systems),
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

pub(crate) fn restore_legacy(path: &Path, loaded: &mut LoadedSessions) {
    if let Ok(bytes) = std::fs::read(path.with_extension("state.json"))
        && let Ok(state) = serde_json::from_slice::<LegacyState>(&bytes)
        && state.revision == loaded.revision
    {
        loaded.recent = state.recent;
        apply_systems(&mut loaded.entries, &state.systems);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{SessionRecord, SessionTree};

    #[test]
    fn concurrent_writers_reject_stale_profiles() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.json");
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let jobs = [1, 2].map(|id| {
                let path = &path;
                let barrier = &barrier;
                scope.spawn(move || {
                    barrier.wait();
                    SessionTree::persist_to_path(path, 0, &[], &[id])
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
        assert!(SessionTree::persist_to_path(&path, 0, &[], &[7]).is_err());
    }

    #[test]
    fn legacy_metadata_is_folded_into_the_next_save() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.json");
        let load = || SessionTree::load_from_path(&path);
        let record = SessionRecord {
            id: 1,
            name: "server".into(),
            host: "host".into(),
            port: 22,
            user: "me".into(),
            password: None,
            key_file: None,
            system: None,
        };
        let rev =
            SessionTree::persist_to_path(&path, 0, &[SessionEntry::Session(record)], &[]).unwrap();
        let state = path.with_extension("state.json");
        let old=br#"{"revision":1,"recent":[1],"systems":{"1":{"host":"host","port":22,"system":"ubuntu"}}}"#;
        std::fs::write(&state, old).unwrap();
        let loaded = load();
        SessionTree::persist_to_path(&path, rev, &loaded.entries, &loaded.recent).unwrap();
        std::fs::write(&state, br#"{"revision":1,"recent":[],"systems":{}}"#).unwrap();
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
    }
}
