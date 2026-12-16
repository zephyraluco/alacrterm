//! Alacrterm's shell scripts, activation policy, installation and OSC extensions.
pub mod launch;
pub mod local;
pub mod protocol;
pub mod remote;
use std::sync::Arc;

pub use launch::{
    HistoryEvent, LaunchOptions, LocalSessionSetup, OscDecoder, PreparedShell, PromptEvent,
    SessionResources, ShellMetadata,
};

/// Bump when remote scripts or startup entry semantics change.
pub const VERSION: &str = "1.1.1";

#[derive(Clone, Copy)]
struct Scripts {
    bash: &'static str,
    zsh: &'static str,
}
fn scripts() -> Scripts {
    Scripts {
        bash: include_str!("../../../scripts/shell_integration/bash.sh"),
        zsh: include_str!("../../../scripts/shell_integration/zsh.zsh"),
    }
}

struct LocalIntegration {
    history_enabled: bool,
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

/// 组装一个会话的启动配置（shell 集成、X11 转发目标与 OSC 解析）。
pub fn launch_options(
    settings: config::SuggestionSettings,
    ssh_x11: Option<Arc<dyn ssh::X11Target>>,
) -> LaunchOptions {
    let enabled = std::env::var_os("ALACRTERM_SHELL_INTEGRATION").as_deref()
        != Some(std::ffi::OsStr::new("0"));
    let history_enabled = settings.enabled && settings.history;
    LaunchOptions {
        ssh_x11,
        local_setup: enabled
            .then(|| Arc::new(LocalIntegration { history_enabled }) as Arc<dyn LocalSessionSetup>),
        ssh_setup: (enabled && settings.remote_integration).then(|| {
            Arc::new(remote::RemoteIntegration { history_enabled }) as Arc<dyn ssh::SessionSetup>
        }),
        osc_decoder: Some(protocol::decode),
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
