//! A terminal and its lazy file handles share one connection generation.
use futures::channel::mpsc::UnboundedSender;
use remote_files::SshFs;
use ssh::{SessionOptions, SshEvent, SshParams, SshSession, SshSize};

pub struct RemoteSession {
    session: SshSession,
    files: SshFs,
}
impl RemoteSession {
    pub fn connect_with_options(
        params: SshParams,
        size: SshSize,
        events: UnboundedSender<SshEvent>,
        options: SessionOptions,
    ) -> std::io::Result<Self> {
        let session = SshSession::connect_with_options(params, size, events, options)?;
        let files = SshFs::from_connector(session.subsystems());
        Ok(Self { session, files })
    }
    pub fn fs(&self) -> SshFs {
        self.files.clone()
    }
    pub fn exec_client(&self) -> ssh::SshExec {
        self.session.exec_client()
    }
    pub fn disconnect(&self) {
        self.session.disconnect()
    }
    pub fn write(&self, bytes: &[u8]) {
        self.session.write(bytes);
    }
    pub fn resize(&self, size: SshSize) {
        self.session.resize(size);
    }
}
