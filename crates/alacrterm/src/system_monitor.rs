//! Background system sampling for the active terminal's compact status strip.

use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

use futures::{FutureExt as _, StreamExt as _, channel::mpsc, future::Either};
use gpui::StatefulInteractiveElement as _;
use gpui::{
    App, Context, EntityId, InteractiveElement as _, IntoElement, ParentElement, Render,
    Styled as _, Task, Window, div, px,
};
use gpui_kit::component::{ActiveTheme as _, h_flex, tooltip::Tooltip};

use ui::IconName;
use ui::system_icons::SystemIcon;

use host_info::{
    FRAME_END, LOADING_MESSAGE, Partition, REMOTE_TIMEOUT, RemoteSampler, Snapshot, bytes,
    monitor_command, precise_bytes, rate, uptime,
};

pub struct MonitorTarget {
    pub id: (EntityId, remote_files::SessionId),
    pub client: ssh::SshExec,
    pub endpoint: String,
    pub directory: Option<String>,
}

pub struct SystemIdentified {
    pub target: (EntityId, remote_files::SessionId),
    pub icon: SystemIcon,
}
impl gpui::EventEmitter<SystemIdentified> for SystemMonitor {}

pub struct SystemMonitor {
    target: Option<(EntityId, remote_files::SessionId)>,
    remote: bool,
    snapshot: Option<Snapshot>,
    error: Option<String>,
    task: Option<Task<()>>,
    client: Option<ssh::SshExec>,
    history: VecDeque<f32>,
    directory: Option<String>,
    endpoint: String,
}
impl SystemMonitor {
    pub fn new(_: &mut Context<Self>) -> Self {
        Self {
            target: None,
            remote: false,
            snapshot: None,
            error: None,
            task: None,
            client: None,
            history: VecDeque::new(),
            directory: None,
            endpoint: String::new(),
        }
    }

    pub fn set_target(
        &mut self,
        target: Option<MonitorTarget>,
        remote: bool,
        cx: &mut Context<Self>,
    ) {
        let id = target.as_ref().map(|target| target.id);
        let directory = target.as_ref().and_then(|target| target.directory.clone());
        if self.target == id && self.remote == remote {
            if self.directory != directory {
                self.directory = directory;
                if let Some(snapshot) = self.snapshot.as_mut() {
                    snapshot.select_directory(self.directory.as_deref().unwrap_or("/"));
                }
                cx.notify();
            }
            return;
        }
        self.target = id;
        self.remote = remote;
        self.task = None;
        self.snapshot = None;
        self.history.clear();
        self.error = None;
        self.client = None;
        self.endpoint.clear();
        self.directory = directory;
        if let Some(target) = target {
            self.client = Some(target.client.clone());
            self.endpoint = target.endpoint;
            self.start_remote(target.client, cx);
        }
        cx.notify();
    }

    fn start_remote(&mut self, client: ssh::SshExec, cx: &mut Context<Self>) {
        let command = monitor_command(None);
        self.task = Some(cx.spawn(async move |this, cx| {
            // Coalesce connection/focus/initial-directory updates before opening
            // a channel; dropping a superseded task prevents a redundant probe.
            cx.background_executor()
                .timer(Duration::from_millis(250))
                .await;
            let (sender, mut events) = mpsc::unbounded();
            // A dedicated non-PTY channel never writes probes into the user's shell.
            let channel = match client.exec(command, sender) {
                Ok(channel) => channel,
                Err(error) => {
                    let _ = this.update(cx, |this, cx| this.fail(&error.to_string(), cx));
                    return;
                }
            };
            let mut sampler = RemoteSampler::default();
            let mut pending = Vec::new();
            let mut deadline = Instant::now() + REMOTE_TIMEOUT;
            loop {
                let timeout = cx
                    .background_executor()
                    .timer(deadline.saturating_duration_since(Instant::now()));
                let event =
                    match futures::future::select(events.next().boxed(), timeout.boxed()).await {
                        Either::Left((event, _)) => event,
                        Either::Right(_) => {
                            let _ = this.update(cx, |this, cx| this.fail("远端采样超时", cx));
                            break;
                        }
                    };
                match event {
                    Some(ssh::SshEvent::Data(data)) => {
                        pending.extend_from_slice(&data);
                        if pending.len() > 128 * 1024 {
                            let _ = this.update(cx, |this, cx| this.fail("远端数据超出限制", cx));
                            break;
                        }
                        while let Some(end) = pending
                            .windows(FRAME_END.len())
                            .position(|part| part == FRAME_END.as_bytes())
                        {
                            let frame = String::from_utf8_lossy(&pending[..end]);
                            let result = sampler.parse(&frame);
                            pending.drain(..end + FRAME_END.len());
                            deadline = Instant::now() + REMOTE_TIMEOUT;
                            if this
                                .update(cx, |this, cx| match result {
                                    Ok(mut snapshot) => {
                                        snapshot.select_directory(
                                            this.directory.as_deref().unwrap_or("/"),
                                        );
                                        if this.snapshot.as_ref().map(|old| old.system)
                                            != Some(snapshot.system)
                                            && let Some(target) = this.target
                                        {
                                            cx.emit(SystemIdentified {
                                                target,
                                                icon: SystemIcon::from_id(snapshot.system.id())
                                                    .unwrap_or_default(),
                                            });
                                        }
                                        if let Some(cpu) = snapshot.cpu {
                                            if this.history.len() == 24 {
                                                this.history.pop_front();
                                            }
                                            this.history.push_back(cpu);
                                        }
                                        this.error = None;
                                        this.snapshot = Some(snapshot);
                                        cx.notify();
                                    }
                                    Err(error) => this.fail(&error.to_string(), cx),
                                })
                                .is_err()
                            {
                                return;
                            }
                        }
                    }
                    Some(ssh::SshEvent::Closed {
                        reason,
                        exit_status,
                    }) => {
                        let _ = this.update(cx, |this, cx| {
                            this.fail(
                                reason.as_deref().unwrap_or(if exit_status == Some(78) {
                                    "远端不支持系统采样（需要 Linux /proc）"
                                } else {
                                    "远端采样已结束，请重试"
                                }),
                                cx,
                            )
                        });
                        break;
                    }
                    None => {
                        let _ = this.update(cx, |this, cx| this.fail("远端连接已关闭", cx));
                        break;
                    }
                    _ => {}
                }
            }
            drop(channel);
        }));
    }

    fn fail(&mut self, message: &str, cx: &mut Context<Self>) {
        self.snapshot = None;
        self.error = Some(format!("系统监控不可用 · {message}"));
        cx.notify();
    }
}

#[derive(Clone)]
enum StatusTooltip {
    Text(String),
    Partitions(Vec<Partition>),
    Hidden,
}
impl From<String> for StatusTooltip {
    fn from(value: String) -> Self {
        Self::Text(value)
    }
}

fn partition_row(fields: [String; 7]) -> gpui::AnyElement {
    h_flex()
        .gap_2()
        .children(
            fields
                .into_iter()
                .zip([154., 58., 68., 68., 68., 54., 180.])
                .map(|(field, width)| {
                    div()
                        .w(px(width))
                        .flex_none()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .child(field)
                }),
        )
        .into_any_element()
}

fn item(
    id: &'static str,
    width: f32,
    icon: impl IntoElement,
    text: String,
    tooltip: impl Into<StatusTooltip>,
    cx: &App,
) -> impl IntoElement + ParentElement {
    let tooltip = tooltip.into();
    let label = div()
        .overflow_hidden()
        .text_ellipsis()
        .whitespace_nowrap()
        .child(text);
    let mut row = h_flex()
        .id(id)
        .w(px(width))
        .h(ui::chrome::STATUS_BAR_ITEM_HEIGHT)
        .flex_none()
        .items_center()
        .gap_0()
        .px(px(8.))
        .border_r_1()
        .border_color(cx.theme().border)
        .text_color(cx.theme().muted_foreground)
        .child(div().flex_none().mr(px(6.)).child(icon));
    if id == "monitor-host" {
        row = row.w_auto().child(label.flex_none());
    } else if id == "monitor-cpu" {
        row = row.child(label.w(px(42.)).flex_none());
    } else {
        row = row.child(label.flex_1().min_w_0());
    }
    if matches!(tooltip, StatusTooltip::Hidden) {
        return row;
    }
    row.tooltip(move |window, cx| {
        let content = tooltip.clone();
        Tooltip::element(move |_, _| {
            let mut body = gpui_kit::component::v_flex().gap_1().text_xs();
            match &content {
                StatusTooltip::Text(text) => {
                    body = body.children(
                        text.lines()
                            .map(|line| div().child(line.to_string()).into_any_element()),
                    );
                }
                StatusTooltip::Partitions(partitions) => {
                    body = body.child(partition_row(
                        [
                            "文件系统",
                            "类型",
                            "大小",
                            "已用",
                            "可用",
                            "已用%",
                            "挂载点",
                        ]
                        .map(str::to_string),
                    ));
                    for partition in partitions {
                        body = body.child(partition_row([
                            partition.device.clone(),
                            partition.filesystem_type.clone(),
                            bytes(partition.total as f64),
                            bytes(partition.used as f64),
                            bytes(partition.available as f64),
                            partition.used_percent.clone(),
                            partition.mount.clone(),
                        ]));
                    }
                }
                StatusTooltip::Hidden => {}
            }
            body
        })
        .build(window, cx)
    })
}

impl Render for SystemMonitor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut bar = h_flex()
            .id("system-monitor-strip")
            .w_full()
            .h(ui::chrome::STATUS_BAR_ITEM_HEIGHT)
            .min_w_0()
            .overflow_x_scroll()
            .items_center()
            .gap_0()
            .font_features(gpui::FontFeatures(std::sync::Arc::new(vec![(
                "tnum".into(),
                1,
            )])))
            .text_size(px(14.))
            .whitespace_nowrap();
        if let Some(data) = self.snapshot.as_ref().filter(|data| data.is_initialized()) {
            let cpu = data
                .cpu
                .map(|cpu| format!("{cpu:.0}%"))
                .unwrap_or_else(|| "—".into());
            let memory = format!(
                "{} / {}",
                precise_bytes(data.memory_used as f64),
                precise_bytes(data.memory_total as f64)
            );
            let cpu_history = div()
                .relative()
                .w(px(48.))
                .h(px(18.))
                .flex_none()
                .overflow_hidden()
                .bg(cx.theme().background)
                .children((1..4).map(|row| {
                    div()
                        .absolute()
                        .left_0()
                        .top(px((row * 18 / 4) as f32))
                        .w_full()
                        .h(px(1.))
                        .bg(cx.theme().border)
                }))
                .children((1..6).map(|column| {
                    div()
                        .absolute()
                        .top_0()
                        .left(px((column * 8) as f32))
                        .h_full()
                        .w(px(1.))
                        .bg(cx.theme().border)
                }))
                .child(
                    h_flex()
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                        .items_end()
                        .gap_0()
                        .children(self.history.iter().map(|sample| {
                            div()
                                .flex_none()
                                .w(px(2.))
                                .h(px((sample.clamp(0.0, 100.0) / 100.0 * 18.).max(1.)))
                                .bg(cx.theme().primary.opacity(0.4))
                        })),
                );
            let cpu_history = div()
                .w(px(50.))
                .h(px(20.))
                .flex_none()
                .border_1()
                .border_color(cx.theme().border)
                .child(cpu_history);
            bar = bar
                .child(item(
                    "monitor-host",
                    140.,
                    SystemIcon::from_id(data.system.id())
                        .unwrap_or_default()
                        .element(),
                    data.host.clone(),
                    format!("当前 SSH 远端：{}\n连接：{}\n", data.host, self.endpoint),
                    cx,
                ))
                .child(
                    item(
                        "monitor-cpu",
                        128.,
                        IconName::Cpu,
                        cpu,
                        StatusTooltip::Hidden,
                        cx,
                    )
                    .child(cpu_history),
                )
                .child(item(
                    "monitor-memory",
                    170.,
                    IconName::MemoryStick,
                    memory,
                    data.memory_tooltip(),
                    cx,
                ))
                .child(item(
                    "monitor-upload",
                    120.,
                    IconName::CloudUpload,
                    rate(data.upload),
                    data.network_tooltip(true),
                    cx,
                ))
                .child(item(
                    "monitor-download",
                    120.,
                    IconName::CloudDownload,
                    rate(data.download),
                    data.network_tooltip(false),
                    cx,
                ))
                .child(item(
                    "monitor-uptime",
                    96.,
                    IconName::Clock,
                    uptime(data.uptime),
                    "系统运行时间".to_string(),
                    cx,
                ))
                .child(item(
                    "monitor-user",
                    96.,
                    IconName::User,
                    data.sessions
                        .map(|count| format!("{} (×{count})", data.user))
                        .unwrap_or_else(|| data.user.clone()),
                    data.connection_tooltip(&self.endpoint),
                    cx,
                ));
            let (label, tooltip) = if let Some(disk) = &data.disk {
                let percent = if disk.total > 0 {
                    format!("{:.0}%", disk.used as f64 / disk.total as f64 * 100.)
                } else {
                    "—".into()
                };
                (
                    format!("{}: {percent}", disk.mount),
                    format!(
                        "当前分区: {}\n挂载点: {}\n目录: {}\ntotal: {}\nused: {}\navailable: {}\n占用: {percent}",
                        disk.device,
                        disk.mount,
                        self.directory.as_deref().unwrap_or("远端默认目录"),
                        bytes(disk.total as f64),
                        bytes(disk.used as f64),
                        bytes(disk.available as f64)
                    ),
                )
            } else {
                ("分区: —".into(), "远端未提供当前分区信息".into())
            };
            let tooltip = if data.partitions.is_empty() {
                StatusTooltip::Text(tooltip)
            } else {
                StatusTooltip::Partitions(data.partitions.clone())
            };
            bar = bar.child(item(
                "monitor-disk",
                96.,
                IconName::HardDrive,
                label,
                tooltip,
                cx,
            ));
        } else if self.remote {
            if self.error.is_some() {
                bar = bar.child(SystemIcon::default().element());
            }
            bar = bar.child(
                div()
                    .overflow_hidden()
                    .text_ellipsis()
                    .child(self.error.clone().unwrap_or_else(|| LOADING_MESSAGE.into())),
            );
            if self.error.is_some() && self.client.is_some() {
                bar = bar.child(
                    h_flex()
                        .id("monitor-retry")
                        .h(ui::chrome::STATUS_BAR_ITEM_HEIGHT)
                        .px(px(2.))
                        .flex_none()
                        .items_center()
                        .child(ui::ui_icon(IconName::Refresh))
                        .tooltip(|window, cx| Tooltip::new("重新连接系统监控").build(window, cx))
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(client) = this.client.clone() {
                                this.task = None;
                                this.error = None;
                                this.history.clear();
                                this.start_remote(client, cx);
                                cx.notify();
                            }
                        })),
                );
            }
        }
        bar
    }
}
