//! Share credentials without copying their contents into each connection.
use std::{fmt, sync::Arc};
use zeroize::Zeroizing;

#[derive(Clone, Debug)]
pub enum LoginPassword {
    Absent,
    Saved(SecretString),
    /// 配置过密码但无法解密，不能按未配置凭据自动选择身份。
    Unavailable,
}

#[derive(Clone)]
pub struct SecretString(Arc<Zeroizing<String>>);

impl SecretString {
    pub fn expose(&self) -> &str {
        self.0.as_str()
    }
}

impl From<String> for SecretString {
    fn from(value: String) -> Self {
        Self(Arc::new(Zeroizing::new(value)))
    }
}
impl From<&str> for SecretString {
    fn from(value: &str) -> Self {
        value.to_owned().into()
    }
}
impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn clones_share_redacted_storage() {
        let password = SecretString::from("sample");
        assert!(Arc::ptr_eq(&password.0, &password.clone().0));
        assert_eq!(format!("{password:?}"), "[REDACTED]");
    }
}
