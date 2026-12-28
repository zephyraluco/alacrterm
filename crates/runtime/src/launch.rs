use shell::{LocalSessionSetup, OscDecoder};
use std::sync::Arc;
#[derive(Clone, Default)]
pub struct LaunchOptions {
    pub local_setup: Option<Arc<dyn LocalSessionSetup>>,
    pub ssh_x11: Option<Arc<dyn ssh::X11Target>>,
    pub ssh_setup: Option<Arc<dyn ssh::SessionSetup>>,
    pub osc_decoder: Option<OscDecoder>,
}

impl LaunchOptions {
    pub fn ssh_options(&self) -> ssh::SessionOptions {
        ssh::SessionOptions {
            setup: self.ssh_setup.clone(),
            x11: self.ssh_x11.clone(),
        }
    }
}
