use super::*;
use std::sync::OnceLock;

/// 所有因素通过后一次性发布，独立连接不能读取半完成的认证状态。
#[derive(Default, Clone)]
pub(crate) struct SessionCredentials(Arc<OnceLock<Accepted>>);

struct Accepted {
    key: Option<Arc<PrivateKey>>,
    password: Option<SecretString>,
    agent: bool,
}

impl SessionCredentials {
    pub(super) fn key(&self) -> Option<&Arc<PrivateKey>> {
        self.0.get()?.key.as_ref()
    }

    pub(super) fn password(&self) -> Option<&SecretString> {
        self.0.get()?.password.as_ref()
    }

    pub(super) fn needs_key(&self) -> bool {
        self.0
            .get()
            .is_none_or(|c| c.agent || c.key.is_some() || c.password.is_none())
    }

    pub(super) fn publish(&self, state: AuthState) {
        let (password, save) = state.pending.unzip();
        let _ = self.0.set(Accepted {
            key: state.accepted_key,
            agent: state.agent_accepted,
            password: password.clone(),
        });
        if let (Some(secret), Some(tx)) = (password, save.flatten()) {
            let _ = tx.send(secret);
        }
    }

    #[cfg(test)]
    pub(super) fn with_password(agent: bool) -> Self {
        let cache = Self::default();
        let _ = cache.0.set(Accepted {
            key: None,
            password: Some("saved".into()),
            agent,
        });
        cache
    }
}
