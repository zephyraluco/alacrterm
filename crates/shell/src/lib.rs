pub mod directory;
pub mod launch;
pub mod local;
pub mod prompt;
pub mod protocol;
pub use launch::*;
/// Bump when remote scripts or startup entry semantics change.
pub const VERSION: &str = "1.1.1";

#[derive(Clone, Copy)]
pub struct Scripts {
    pub bash: &'static str,
    pub zsh: &'static str,
}
pub fn scripts() -> Scripts {
    Scripts {
        bash: include_str!("../../../scripts/shell_integration/bash.sh"),
        zsh: include_str!("../../../scripts/shell_integration/zsh.zsh"),
    }
}

pub struct LocalIntegration {
    pub history_enabled: bool,
}
impl LocalSessionSetup for LocalIntegration {
    fn prepare(
        &self,
        program: &str,
        args: &[String],
        env: &mut std::collections::HashMap<String, String>,
    ) -> anyhow::Result<Option<PreparedShell>> {
        Ok(local::prepare(program, args, env)?.map(|(args, files)| {
            env.insert(
                "ALACRTERM_HISTORY_ENABLED".into(),
                if self.history_enabled { "1" } else { "0" }.into(),
            );
            PreparedShell {
                args,
                resources: Box::new(files),
            }
        }))
    }
}

#[cfg(test)]
mod resource_tests {
    use super::*;
    #[test]
    fn local_startup_resources_live_until_the_host_lease_is_dropped() {
        let mut env = std::collections::HashMap::new();
        let prepared = LocalIntegration {
            history_enabled: true,
        }
        .prepare("pwsh", &[], &mut env)
        .unwrap()
        .unwrap();
        let script = std::path::PathBuf::from(&env["ALACRTERM_INTEGRATION_SCRIPT"]);
        assert!(script.is_file());
        assert!(!prepared.args.is_empty());
        drop(prepared);
        assert!(!script.exists());
    }
}
