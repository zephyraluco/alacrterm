//! Local auto-unlock. Anyone with both the profile and its key can read the passwords.
use anyhow::{Context, Result, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use chacha20poly1305::{
    KeyInit, XChaCha20Poly1305, XNonce,
    aead::{Aead, Payload},
};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, Read, Write},
    path::Path,
};
use zeroize::Zeroizing;

use crate::session::SessionRecord;

const NONCE_LEN: usize = 24;
const TAG_LEN: usize = 16;

/// Base64(nonce || ciphertext || authentication tag).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct EncryptedPassword(String);

pub(crate) fn key_path(profile: &Path) -> std::path::PathBuf {
    profile.with_file_name("vault.key")
}

// Only import an old key that actually belongs to this profile. Never overwrite either file.
pub(crate) fn import_key(
    profile: &Path,
    entries: &[crate::session::SessionEntry],
    legacy: &Path,
) -> Result<()> {
    let target = key_path(profile);
    if target.try_exists()? || !legacy.try_exists()? {
        return Ok(());
    }
    let key = read_key(legacy)?;
    let cipher = XChaCha20Poly1305::new((&*key).into());
    if crate::session::records(entries).any(|r| r.password.is_some() && r.decrypt(&cipher).is_ok())
    {
        publish_key(&target, &key)?;
    }
    Ok(())
}

fn read_key(path: &Path) -> io::Result<Zeroizing<[u8; 32]>> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x00200000;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let mut file = options.open(path)?;
    let meta = file.metadata()?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return Err(io::Error::other("vault.key 不能是重解析点"));
        }
    }
    if !meta.is_file() || meta.len() != 32 {
        return Err(io::Error::other("无效的 vault.key"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o077 != 0 {
            return Err(io::Error::other("请将 vault.key 的权限设为 0600"));
        }
    }
    let mut key = Zeroizing::new([0; 32]);
    file.read_exact(&mut *key)?;
    Ok(key)
}

fn create_key(path: &Path) -> Result<()> {
    let mut key = Zeroizing::new([0; 32]);
    getrandom::fill(&mut *key)?;
    publish_key(path, &key)
}

fn publish_key(path: &Path, key: &[u8; 32]) -> Result<()> {
    let dir = path.parent().context("无效密钥目录")?;
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.recursive(true).create(dir)?;
    ensure!(fs::symlink_metadata(dir)?.is_dir(), "密钥目录无效");
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(key)?;
    tmp.as_file().sync_all()?;
    // Publish only a complete key. Another process may have created it first.
    match tmp.persist_noclobber(path) {
        Ok(_) => {
            #[cfg(unix)]
            fs::File::open(dir)?.sync_all()?;
        }
        Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.error.into()),
    }
    Ok(())
}

pub(crate) fn cipher(path: &Path, allow_create: bool) -> Result<XChaCha20Poly1305> {
    let key = match read_key(path) {
        Err(e) if allow_create && e.kind() == io::ErrorKind::NotFound => {
            create_key(path)?;
            read_key(path)?
        }
        result => result.context("无法读取 vault.key，请检查权限或恢复原密钥")?,
    };
    Ok(XChaCha20Poly1305::new((&*key).into()))
}

impl SessionRecord {
    fn aad(&self) -> Result<Vec<u8>> {
        Ok(serde_json::to_vec(&(
            "alacrterm:ssh:v1",
            self.id,
            &self.host,
            self.port,
            &self.user,
        ))?)
    }

    pub(crate) fn seal(&mut self, cipher: &XChaCha20Poly1305, password: &str) -> Result<()> {
        let mut nonce = [0; NONCE_LEN];
        getrandom::fill(&mut nonce)?;
        let ciphertext = cipher
            .encrypt(
                (&nonce).into(),
                Payload {
                    msg: password.as_bytes(),
                    aad: &self.aad()?,
                },
            )
            .map_err(|_| anyhow::anyhow!("密码加密失败"))?;
        // Aead::encrypt already appends the authentication tag.
        let mut data = Vec::with_capacity(NONCE_LEN + ciphertext.len());
        data.extend_from_slice(&nonce);
        data.extend_from_slice(&ciphertext);
        self.password = Some(EncryptedPassword(STANDARD.encode(data)));
        Ok(())
    }

    pub(crate) fn decrypt(&self, cipher: &XChaCha20Poly1305) -> Result<Zeroizing<Vec<u8>>> {
        let sealed = self.password.as_ref().context("未保存密码")?;
        let data = STANDARD.decode(&sealed.0).context("密码编码无效")?;
        ensure!(data.len() >= NONCE_LEN + TAG_LEN, "加密密码长度无效");
        let (nonce, ciphertext) = data.split_at(NONCE_LEN);
        let bytes = cipher
            .decrypt(
                XNonce::from_slice(nonce),
                Payload {
                    msg: ciphertext,
                    aad: &self.aad()?,
                },
            )
            .map_err(|_| anyhow::anyhow!("密码解密失败，请检查 vault.key 和会话信息"))?;
        Ok(Zeroizing::new(bytes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn damaged_password_and_nonce_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let cipher = cipher(&dir.path().join("vault.key"), true).unwrap();
        let mut record = SessionRecord {
            id: 1,
            name: "test".into(),
            host: "example.invalid".into(),
            user: "test".into(),
            port: 22,
            password: None,
            system: None,
            key_file: None,
        };
        record.seal(&cipher, "saved").unwrap();
        let data = STANDARD
            .decode(&record.password.as_ref().unwrap().0)
            .unwrap();
        assert_eq!(data.len(), NONCE_LEN + "saved".len() + TAG_LEN);
        for index in [0, NONCE_LEN, data.len() - 1] {
            let mut damaged = data.clone();
            damaged[index] ^= 1;
            record.password = Some(EncryptedPassword(STANDARD.encode(damaged)));
            assert!(record.decrypt(&cipher).is_err());
        }
        for invalid in [
            "!".to_owned(),
            String::new(),
            STANDARD.encode(&data[..NONCE_LEN + TAG_LEN - 1]),
        ] {
            record.password = Some(EncryptedPassword(invalid));
            assert!(record.decrypt(&cipher).is_err());
        }
    }

    #[test]
    fn concurrent_creation_uses_one_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("keys/vault.key");
        let keys = std::thread::scope(|s| {
            let create = || {
                create_key(&path).unwrap();
                read_key(&path).unwrap()
            };
            let a = s.spawn(create);
            let b = s.spawn(create);
            (a.join().unwrap(), b.join().unwrap())
        });
        assert!(keys.0 == keys.1);
    }

    #[cfg(unix)]
    #[test]
    fn reject_public_or_symlinked_keys() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = tempfile::tempdir().unwrap();
        let key = dir.path().join("vault.key");
        create_key(&key).unwrap();
        let link = dir.path().join("link");
        symlink(&key, &link).unwrap();
        assert!(cipher(&link, true).is_err());
        fs::set_permissions(&key, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(cipher(&key, true).is_err());
    }
}
