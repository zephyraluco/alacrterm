//! 系统密钥链凭据存储抽象。
//!
//! - Windows: Credential Manager (`windows-native`)
//! - macOS: Keychain (`apple-native`)
//! - Linux: Secret Service over pure-Rust zbus (`async-secret-service` + `crypto-rust`)
//!
//! 通过 [`SecretStore`] trait 隔离底层实现，测试环境可注入 [`MemorySecretStore`]，
//! 避免读写宿主机的真实系统密钥链。

use std::collections::HashMap;
use std::sync::Mutex;

/// 写入系统密钥链时统一使用的服务名。
pub const KEYRING_SERVICE: &str = "alacrterm";

/// 根据会话稳定 ID 生成密钥链账户名。
pub fn session_password_account(session_id: u64) -> String {
    format!("session-{session_id}")
}

/// 凭据存储接口（同步、线程安全）。
pub trait SecretStore: Send + Sync {
    fn get(&self, account: &str) -> Result<Option<String>, String>;
    fn set(&self, account: &str, secret: &str) -> Result<(), String>;
    fn delete(&self, account: &str) -> Result<(), String>;
}

/// 操作系统原生密钥链实现。
#[derive(Clone, Copy, Debug, Default)]
pub struct OsKeyringStore;

impl SecretStore for OsKeyringStore {
    fn get(&self, account: &str) -> Result<Option<String>, String> {
        let entry = keyring::Entry::new(KEYRING_SERVICE, account).map_err(|e| e.to_string())?;
        match entry.get_password() {
            Ok(secret) => Ok(Some(secret)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(err) => Err(err.to_string()),
        }
    }

    fn set(&self, account: &str, secret: &str) -> Result<(), String> {
        let entry = keyring::Entry::new(KEYRING_SERVICE, account).map_err(|e| e.to_string())?;
        entry.set_password(secret).map_err(|e| e.to_string())
    }

    fn delete(&self, account: &str) -> Result<(), String> {
        let entry = keyring::Entry::new(KEYRING_SERVICE, account).map_err(|e| e.to_string())?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(err) => Err(err.to_string()),
        }
    }
}

/// 内存凭据存储（用于单元测试与无法访问系统密钥链的隔离场景）。
#[derive(Debug, Default)]
pub struct MemorySecretStore {
    entries: Mutex<HashMap<String, String>>,
}

impl MemorySecretStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.entries
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .is_empty()
    }
}

impl SecretStore for MemorySecretStore {
    fn get(&self, account: &str) -> Result<Option<String>, String> {
        Ok(self
            .entries
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .get(account)
            .cloned())
    }

    fn set(&self, account: &str, secret: &str) -> Result<(), String> {
        self.entries
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .insert(account.to_string(), secret.to_string());
        Ok(())
    }

    fn delete(&self, account: &str) -> Result<(), String> {
        self.entries
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .remove(account);
        Ok(())
    }
}
