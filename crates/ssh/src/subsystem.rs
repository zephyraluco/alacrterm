//! Lazily open subsystem channels without exposing authentication material.
use crate::{
    SshError, SshParams,
    auth::{self, SessionCredentials},
    handler::ClientHandler,
    session::EventSink,
};
use russh::client;
use std::sync::{Arc, OnceLock, Weak};
use tokio::net::TcpStream;
const KEEPALIVE: std::time::Duration = std::time::Duration::from_secs(30);
type Transport = client::Handle<ClientHandler>;

#[derive(Clone)]
pub struct SubsystemConnector {
    params: Arc<SshParams>,
    pub(crate) credentials: SessionCredentials,
    active: Arc<OnceLock<Weak<Transport>>>,
}
impl SubsystemConnector {
    pub fn new(params: SshParams) -> Self {
        Self {
            params: Arc::new(params),
            credentials: Default::default(),
            active: Arc::default(),
        }
    }
    pub(crate) fn attach(&self, transport: &Arc<Transport>) {
        let _ = self.active.set(Arc::downgrade(transport));
    }
    pub fn host(&self) -> &str {
        &self.params.host
    }
    pub async fn dedicated(&self) -> Result<SubsystemTransport, SshError> {
        connect_ssh_handle(&self.params, &self.credentials)
            .await
            .map(|t| SubsystemTransport(Arc::new(t)))
    }
    pub fn active(&self) -> Option<SubsystemTransport> {
        self.active
            .get()?
            .upgrade()
            .filter(|t| !t.is_closed())
            .map(SubsystemTransport)
    }
}
pub struct SubsystemTransport(Arc<Transport>);
impl SubsystemTransport {
    pub async fn open(
        &self,
        name: &str,
    ) -> Result<
        impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static + use<>,
        SshError,
    > {
        let channel = self
            .0
            .channel_open_session()
            .await
            .map_err(|e| SshError::ChannelOpen(e.to_string()))?;
        channel
            .request_subsystem(true, name)
            .await
            .map_err(|e| SshError::Sftp(e.to_string()))?;
        Ok(channel.into_stream())
    }
}
async fn connect_ssh_handle(
    params: &SshParams,
    credentials: &SessionCredentials,
) -> Result<client::Handle<ClientHandler>, SshError> {
    let socket = TcpStream::connect((params.host.as_str(), params.port))
        .await
        .map_err(|source| SshError::Connect {
            host: params.host.clone(),
            port: params.port,
            source,
        })?;

    let config = Arc::new(client::Config {
        preferred: crate::compression::preferred(),
        nodelay: true,
        keepalive_interval: Some(KEEPALIVE),
        ..Default::default()
    });
    let handler = ClientHandler::new(
        params.user.clone(),
        params.host.clone(),
        params.port,
        params.host_key,
        params.known_hosts.clone(),
        // 这条连接没人在旁边弹窗 ⇒ 未知主机密钥直接失败(见 `HostKeyPolicy::Ask`)。
        // 实际到不了这里:句柄来自已经建好的终端会话,那时主机密钥已经记进 known_hosts。
        None,
    );
    let mut handle = client::connect_stream(config, socket, handler).await?;

    // 认证进度不进终端(那条连接有自己的进度行):丢掉接收端,发送失败会被静默忽略。
    let (events, _) = futures::channel::mpsc::unbounded();
    let sink = EventSink::non_interactive(events);
    auth::authenticate(&mut handle, params, &sink, credentials).await?;
    Ok(handle)
}
