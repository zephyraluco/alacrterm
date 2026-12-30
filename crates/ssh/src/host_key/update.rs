//! Only replace the binding whose old fingerprint the user reviewed.
use crate::SshError;
use russh::keys::{
    PublicKeyBase64,
    known_hosts::{check_known_hosts_path, known_host_keys_path},
    ssh_key::PublicKey,
};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

// 使用稳定的旁路文件，替换 known_hosts 本身不会使锁失效。不得在解锁时删除锁文件。
pub(crate) fn write_guard(path: Option<&Path>) -> Result<fs::File, SshError> {
    let path = path
        .map(Path::to_owned)
        .or_else(default_path)
        .ok_or_else(stale)?;
    let path = match path.canonicalize() {
        Ok(path) => path,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir_all(path.parent().ok_or_else(stale)?).map_err(io)?;
            path
        }
        Err(e) => return Err(io(e)),
    };
    let mut name = path.into_os_string();
    name.push(".alacrterm.lock");
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(name).map_err(io)?;
    file.try_lock().map_err(|e| match e {
        fs::TryLockError::WouldBlock => SshError::HostKey("known_hosts 正在更新，请重试".into()),
        fs::TryLockError::Error(e) => io(e),
    })?;
    Ok(file)
}

fn default_path() -> Option<PathBuf> {
    std::env::home_dir().map(|p| p.join(".ssh/known_hosts"))
}

pub(crate) struct Update {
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
            .or_else(default_path)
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
        let target = if port == 22 {
            host.to_owned()
        } else {
            format!("[{host}]:{port}")
        };
        let encoded = old.public_key_base64();
        let mut lines: Vec<_> = original.split_inclusive('\n').collect();
        let (idx, entry) = locate(&lines, &target, &encoded, key.algorithm().as_str(), line)?;
        let (names, rest) = entry.split_once(' ').ok_or_else(stale)?;
        let (_, data) = rest.split_once(' ').ok_or_else(stale)?;
        let algorithm = key.algorithm();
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
            data.strip_prefix(&encoded).ok_or_else(stale)?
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
        let mut tmp =
            tempfile::NamedTempFile::new_in(self.path.parent().ok_or_else(stale)?).map_err(io)?;
        tmp.write_all(self.replacement.as_bytes()).map_err(io)?;
        tmp.as_file().sync_all().map_err(io)?;
        if !check_known_hosts_path(host, port, key, tmp.path())? {
            return Err(stale());
        }
        let _guard = write_guard(Some(&self.path))?;
        // 在 Unix 上与其他遵循文件锁的写入者协调。原子替换前再次核对文件内容。
        #[cfg(unix)]
        let _file_lock = {
            let file = fs::File::open(&self.path).map_err(io)?;
            file.try_lock().map_err(|e| io(e.into()))?;
            file
        };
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

// 明文主机根据地址和完整公钥定位。哈希主机的匹配由 russh 完成，
// 仅在此情形使用其排除注释行的逻辑行号，写入前再用 russh 校验。
fn locate<'a>(
    lines: &[&'a str],
    target: &str,
    encoded: &str,
    algorithm: &str,
    line: usize,
) -> Result<(usize, &'a str), SshError> {
    let mut found = None;
    for (i, (idx, entry)) in lines
        .iter()
        .copied()
        .enumerate()
        .filter(|(_, s)| !s.starts_with('#'))
        .enumerate()
    {
        let mut fields = entry.split_ascii_whitespace();
        let Some(names) = fields.next() else { continue };
        if fields.next() != Some(algorithm) || fields.next() != Some(encoded) {
            continue;
        }
        if names.split(',').any(|name| name == target)
            || (names.starts_with("|1|") && i + 1 == line)
        {
            if found.is_some() {
                return Err(stale());
            }
            found = Some((idx, entry));
        }
    }
    found.ok_or_else(stale)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lock_survives_replacement_across_processes() {
        const CHILD: &str = "ALACR_LOCK_PROBE";
        if let Some(path) = std::env::var_os(CHILD) {
            assert!(write_guard(Some(Path::new(&path))).is_err());
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("known_hosts");
        let guard = write_guard(Some(&path)).unwrap();
        fs::write(&path, "old").unwrap();
        tempfile::NamedTempFile::new_in(dir.path())
            .unwrap()
            .persist(&path)
            .unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "host_key::update::tests::lock_survives_replacement_across_processes",
            ])
            .env(CHILD, &path)
            .status()
            .unwrap();
        assert!(status.success());
        drop(guard);
        assert!(write_guard(Some(&path)).is_ok());
    }

    #[test]
    fn locate_ignores_comments_and_rejects_ambiguity() {
        let lines = [
            "# comment\n",
            "alias,host ssh-ed25519 old note\r\n",
            "other ssh-ed25519 old\n",
        ];
        assert_eq!(
            locate(&lines, "host", "old", "ssh-ed25519", 2).unwrap().0,
            1
        );
        assert!(locate(&[lines[1], lines[1]], "host", "old", "ssh-ed25519", 1).is_err());
        assert!(locate(&lines, "host", "other", "ssh-ed25519", 1).is_err());
    }
}
