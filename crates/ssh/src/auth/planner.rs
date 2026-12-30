//! 按优先级选择服务端当前允许的方法。未开放的方法可以在后续认证阶段使用。
use super::*;

#[derive(Debug)]
pub(super) enum Step<'a> {
    Keys(KeySource<'a>),
    Password(Option<&'a SecretString>),
    Keyboard,
}
impl Step<'_> {
    fn method(&self) -> MethodKind {
        match self {
            Self::Keys(_) => MethodKind::PublicKey,
            Self::Password(_) => MethodKind::Password,
            Self::Keyboard => MethodKind::KeyboardInteractive,
        }
    }
}
pub(super) struct AuthPlanner<'a> {
    steps: Vec<Step<'a>>,
}
impl<'a> AuthPlanner<'a> {
    pub fn new(params: &'a SshParams, cache: &'a SessionCredentials, interactive: bool) -> Self {
        let saved = cache.password().or(match &params.auth {
            SshAuth::Password(p) => Some(p),
            _ => None,
        });
        let mut steps = Vec::with_capacity(3);
        if cache.needs_key()
            && let Some(source) = KeySource::for_session(params)
        {
            steps.push(Step::Keys(source));
        }
        if let Some(p) = saved {
            steps.push(Step::Password(Some(p)));
        }
        if interactive || saved.is_some() {
            steps.push(Step::Keyboard);
        }
        if interactive
            && saved.is_none()
            && matches!(
                params.auth,
                SshAuth::PromptPassword | SshAuth::ManualPassword
            )
        {
            steps.push(Step::Password(None));
        }
        Self { steps }
    }
    pub fn next(&mut self, allowed: &russh::MethodSet) -> Option<Step<'a>> {
        let pos = self
            .steps
            .iter()
            .position(|s| allowed.contains(&s.method()))?;
        Some(self.steps.remove(pos))
    }
    pub fn prefill(&self) -> Option<&'a SecretString> {
        self.steps.iter().find_map(|s| match s {
            Step::Password(p) => *p,
            _ => None,
        })
    }
    pub fn skip_password(&mut self) {
        self.steps.retain(|s| !matches!(s, Step::Password(_)));
    }
    pub fn skip_keyboard(&mut self) {
        self.steps.retain(|s| !matches!(s, Step::Keyboard));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unavailable_password_never_selects_an_identity() {
        let mut params = SshParams::new("localhost", 22, "test").with_key_file("unused");
        params.auth = SshAuth::ManualPassword;
        let cache = SessionCredentials::default();
        let mut plan = AuthPlanner::new(&params, &cache, true);
        assert!(
            plan.next(&[MethodKind::PublicKey].as_slice().into())
                .is_none()
        );
        assert!(matches!(
            plan.next(&[MethodKind::Password].as_slice().into()),
            Some(Step::Password(None))
        ));
    }
    #[test]
    fn cached_password_skips_unrelated_agent_but_preserves_required_factor() {
        let params = SshParams::new("localhost", 22, "test");
        let cache = SessionCredentials::with_password(false);
        let allowed = [MethodKind::PublicKey, MethodKind::Password]
            .as_slice()
            .into();
        let mut plan = AuthPlanner::new(&params, &cache, false);
        assert!(matches!(plan.next(&allowed),Some(Step::Password(Some(p))) if p.expose()=="saved"));
        assert!(plan.prefill().is_none());
        let cache = SessionCredentials::with_password(true);
        let mut plan = AuthPlanner::new(&params, &cache, false);
        assert!(matches!(
            plan.next(&allowed),
            Some(Step::Keys(KeySource::Agent))
        ));
        assert!(matches!(plan.next(&allowed),Some(Step::Password(Some(p))) if p.expose()=="saved"));
    }
}
