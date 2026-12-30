//! Only replace the binding whose old fingerprint the user reviewed.
use crate::SshError;
use russh::keys::{
    PublicKeyBase64,
    known_hosts::{check_known_hosts_path, known_host_keys_path},
    ssh_key::PublicKey,
};
use std::{fs, io::Write, path::PathBuf, sync::Mutex};

pub(super) static WRITES: Mutex<()> = Mutex::new(());

pub(super) struct Update {
    path: PathBuf,
    original: String,
    replacement: String,
    pub fingerprint: String,
}

fn stale() -> SshError {
    SshError::HostKey("无法唯一确认原主机密钥，请检查 known_hosts 后重连".into())
}
fn io(error: std::io::Error) -> SshError {
    SshError::HostKey(format!("无法更新 known_hosts：{error}"))
}

impl Update {
    pub fn prepare(
        path: Option<PathBuf>,
        host: &str,
        port: u16,
        key: &PublicKey,
        line: usize,
    ) -> Result<Self, SshError> {
        let path = path
            .or_else(|| std::env::home_dir().map(|p| p.join(".ssh/known_hosts")))
            .ok_or_else(stale)?
            .canonicalize()
            .map_err(io)?;
        let original = fs::read_to_string(&path).map_err(io)?;
        let keys = known_host_keys_path(host, port, &path)?;
        let mut same = keys
            .iter()
            .filter(|(_, k)| k.algorithm() == key.algorithm());
        let Some((number, old)) = same.next() else {
            return Err(stale());
        };
        if *number != line || old == key || same.next().is_some() {
            return Err(stale());
        }
        // russh 0.66 does not count comment lines in its KeyChanged error.
        let mut lines: Vec<_> = original.split_inclusive('\n').collect();
        let (idx, entry) = lines
            .iter()
            .enumerate()
            .filter(|(_, s)| !s.starts_with('#'))
            .nth(line - 1)
            .ok_or_else(stale)?;
        let (names, rest) = entry.split_once(' ').ok_or_else(stale)?;
        let (algorithm, data) = rest.split_once(' ').ok_or_else(stale)?;
        let encoded = data.split_ascii_whitespace().next().ok_or_else(stale)?;
        if algorithm != key.algorithm().as_str() || encoded != old.public_key_base64() {
            return Err(stale());
        }
        let target = if port == 22 {
            host.to_owned()
        } else {
            format!("[{host}]:{port}")
        };
        let mut aliases: Vec<_> = names.split(',').collect();
        let selected = if names.starts_with("|1|") && aliases.len() == 1 {
            aliases.remove(0)
        } else {
            let pos = aliases
                .iter()
                .position(|s| *s == target)
                .ok_or_else(stale)?;
            aliases.remove(pos)
        };
        let mut changed = String::new();
        if !aliases.is_empty() {
            changed.push_str(&aliases.join(","));
            changed.push(' ');
            changed.push_str(rest);
            if !rest.ends_with('\n') {
                changed.push('\n');
            }
        }
        changed.push_str(&format!(
            "{selected} {algorithm} {}{}",
            key.public_key_base64(),
            &data[encoded.len()..]
        ));
        lines[idx] = &changed;
        let replacement = lines.concat();
        Ok(Self {
            path,
            original,
            replacement,
            fingerprint: old.fingerprint(Default::default()).to_string(),
        })
    }

    pub fn apply(self, host: &str, port: u16, key: &PublicKey) -> Result<bool, SshError> {
        let _guard = WRITES.lock().unwrap_or_else(|e| e.into_inner());
        let mut tmp =
            tempfile::NamedTempFile::new_in(self.path.parent().ok_or_else(stale)?).map_err(io)?;
        tmp.write_all(self.replacement.as_bytes()).map_err(io)?;
        tmp.as_file().sync_all().map_err(io)?;
        if !check_known_hosts_path(host, port, key, tmp.path())? {
            return Err(stale());
        }
        if fs::read_to_string(&self.path).map_err(io)? != self.original {
            return Err(stale());
        }
        tmp.as_file()
            .set_permissions(fs::metadata(&self.path).map_err(io)?.permissions())
            .map_err(io)?;
        tmp.persist(self.path).map_err(|e| io(e.error))?;
        Ok(true)
    }
}
