//! Runtime adapters for terminal sessions.
pub mod launch;
pub mod lifecycle;
pub mod remote;
pub use launch::LaunchOptions;
pub use shell::*;
use std::sync::Arc;
/// 组装一个会话的启动配置（shell 集成、X11 转发目标与 OSC 解析）。
pub fn launch_options(
    settings: settings::SuggestionSettings,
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

pub mod completion_source;
pub mod process;

mod connection;
pub use connection::RemoteSession;
pub mod identity;
