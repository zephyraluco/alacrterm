use futures::{StreamExt, channel::mpsc};
use host_info::{
    HostSystem,
    identity::{PROBE, parse},
};
use ssh::{SshEvent, SshExec};

/// Caller owns the deadline. Dropping this future cancels the SSH channel.
pub async fn identify(client: SshExec) -> Option<HostSystem> {
    let (sender, mut events) = mpsc::unbounded();
    let _channel = client.exec(PROBE, sender).ok()?;
    let mut bytes = Vec::new();
    while let Some(event) = events.next().await {
        match event {
            SshEvent::Data(data) if bytes.len() + data.len() <= 8192 => {
                bytes.extend_from_slice(&data)
            }
            SshEvent::Closed {
                reason: None,
                exit_status: Some(0) | None,
            } => return parse(std::str::from_utf8(&bytes).ok()?),
            SshEvent::Status(_) => {}
            _ => return None,
        }
    }
    None
}
