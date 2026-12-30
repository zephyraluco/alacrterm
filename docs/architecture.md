# Alacrterm 架构

Alacrterm 是基于 Rust、GPUI 和 gpui-kit 的桌面终端，支持本地 Shell、SSH、SFTP 文件管理、X11 转发和在线升级。终端模拟使用 `alacritty_terminal`。本文描述当前代码的职责与运行方式；构建入口见 [CI 与打包](../scripts/packaging/README.md)。

## 模块与依赖

工作区包含 15 个 crate。应用入口组装窗口和服务，各个视图只负责对应的交互。下表按职责列出维护入口。

| Crate | 职责 |
| --- | --- |
| `foundation` | 原子写入、缓存、日志、资源监视、路径与 Shell 工具 |
| `platform` | Windows ConPTY 初始化、WayX 进程和显示端点 |
| `settings` | 配置路径、偏好、校验、按键和配色 |
| `sessions` | 会话树、稳定 ID、状态持久化、本地凭据加密和自动解锁 |
| `terminal_core` | 网格快照、脏行复用、选区、搜索和 Vi 操作 |
| `shell` | Shell 集成脚本、本地安装、OSC 与目录协议 |
| `completion` | 补全来源、缓存、排序和只读远端查询接口 |
| `ssh` | 认证、主机密钥、PTY、exec、子系统通道、X11 与共享 I/O 执行器 |
| `remote_files` | SFTP 工作队列、传输任务、文档编码、冲突与保存状态 |
| `host_info` | 主机识别、Linux 指标解析、速率和挂载点选择 |
| `updater` | 更新校验、下载、平台安装接口和 Sparkle 桥接 |
| `runtime` | 启动参数、远端会话、脚本安装、主机探测和远端补全适配 |
| `ui` | 嵌入资源、主题和图标 |
| `views` | GPUI 终端、文件、编辑器、监控与会话展示 |
| `alacrterm` | 启动、工作区、标签与分屏、会话操作和升级 UI |

`views` 在 `src/lib.rs` 暴露五个模块，共享 GPUI 依赖和测试配置。模块内部使用私有项或限定在模块内的可见性，跨视图操作由应用层协调。

- `views::terminal` 负责 PTY 适配、输入、IME、补全交互与绘制。
- `views::files` 负责目录导航、文件操作与传输面板。
- `views::editor` 负责预览缓存、文本编辑、保存与关闭交互。
- `views::monitor` 负责监控订阅、采样历史与状态栏展示。
- `views::sessions` 提供命令面板与欢迎页共用的会话摘要和命令面板行布局。应用层处理打开、编辑和删除操作。

主要依赖方向如下，完整关系以 Cargo 清单为准。

```mermaid
flowchart TD
    alacrterm --> views
    alacrterm --> sessions & platform & updater
    views --> terminal_core & runtime & ui & remote_files
    runtime --> completion & host_info & remote_files & ssh
    completion --> shell & settings
    views --> host_info & sessions & completion & ssh
    remote_files --> ssh
    settings & platform & updater & remote_files --> foundation
```

`scripts/test/test_architecture.py` 从 Cargo 元数据检查工作区依赖和直接声明的外部依赖。测试依赖可使用本地 SSH 服务端。生产代码中，终端核心和补全模块不依赖传输实现，文件与编辑视图通过 `remote_files` 使用远端能力。

## 启动与应用生命周期

`crates/alacrterm/src/main.rs` 初始化日志，Windows 在创建首个 PTY 前初始化 ConPTY，然后启动 GPUI 应用。应用注册嵌入资源、主题、按键、配置与共享模型，创建主窗口和 `AppRoot`。

`AppRoot` 持有工作区布局与跨组件状态，协调当前终端上下文、会话列表、文件管理器、传输面板、设置窗口和更新入口。组件通过实体句柄、事件和观察订阅协作；后台结果返回应用执行器后才修改 UI。

`exit_coordinator.rs` 统一处理主窗口关闭、升级重启及 macOS 原生退出，不弹确认、不因连接、传输或未保存预览阻止退出。立即释放终端、丢弃未保存预览，并取消普通传输和预览写回；等待传输工作线程清理未完成目标文件后结束进程。最终退出时停止 WayX，并释放日志写入守卫以刷新缓冲。Linux 仅打开系统安装工具的操作不退出应用，也不关闭会话。

## 布局、标签与焦点

- `lib.rs` / `main.rs` 组装标题栏、左右面板、中央终端区及全局底部状态栏。`sidebar_panel/activity_bar.rs` 承载面板切换和当前会话相关操作，`status_bar.rs` 提供主窗口与预览窗口共用的状态栏布局。
- gpui-kit 的 `DockArea` / `TabGroup` 管理终端标签组与停靠分屏；`tab_bar.rs` 提供应用自己的标签栏外观、拖动、工具栏与焦点策略。
- `terminal_panel.rs` 的 `TabPane` 管理标签内容和终端视图；`pane_layout.rs` 另有标签内部的二叉分屏树。Dock 标签组与标签内部格子是两个层级，不能用同一个索引或焦点状态代替。
- 标签栏工具只在当前活动组显示。点击 `+` 打开 gpui-kit 菜单，可选择本地终端或保存的会话；菜单展开时保留该组的工具栏，避免菜单抢走焦点后入口消失。选择完成时才设置新终端的目标组。
- 保存的会话菜单包含折叠文件夹中的记录，仅快照名称和 ID；点击后按稳定 ID 解析最新会话数据。
- Zoom 放大一个终端标签组，隐藏外围工作区并将标签栏放到标题栏位置。保留组内标签左右重排，禁止通过拖动创建其他 Dock 组。它不改变终端进程，也不等同于操作系统全屏。
- 标题栏拖动、标签拖动、终端内容框选有独立的命中和事件处理；只有从终端内部开始的拖动才触发终端框选。

## 终端运行与渲染

### 数据流

```text
键盘 / IME / 粘贴 → TerminalView → Terminal → 本地 PTY 或 SSH
本地 PTY / SSH 输出 → VT 解析与协议事件 → Terminal 状态与快照
Terminal 通知 → TerminalView 重绘 → TerminalElement 布局、绘制
```

`TerminalTarget` 区分本地与 SSH。`TerminalBackend` 统一写入、调整尺寸和关闭接口：本地由 Alacritty PTY 事件循环驱动；远端由 russh 连接提供字节流，不启动本地 `ssh` 子进程。`LaunchOptions` 注入 Shell 准备、SSH 会话准备、X11 目标和自定义 OSC 解码器，具体脚本由应用层持有。

`ssh` 使用进程内共享的 Tokio 运行时。远端输出按块发送并受待消费字节额度约束，最后一个消费者释放数据后归还额度；断开关闭等待，避免输出积压阻塞退出。每条 SSH 连接按序在后台扫描 Shell 元数据和解析 VT，每次最多持有网格锁处理 8 KiB。首帧前最多缓存 256 KiB，重连时停止旧解析器写入。GPUI 按序处理协议响应、标题和剪贴板等事件，纯绘制遇到网格忙时复用上一帧并安排重绘。

终端状态与进程/连接生命周期归 `views::terminal::model` 和后端所有。视图持有订阅、输入状态和光标任务；重连替换网络任务并清理旧的定时状态。不得在 `sessions` 的保存记录中复制一套实时连接状态。

### 输入与绘制

GPUI 先派发匹配上下文的 Action，再进入终端按键处理。`Terminal` 键上下文用于区分复制、滚动等应用操作和应编码后发送给 Shell 的输入；默认绑定来自 `assets/keymaps/default-*.json`。

`TerminalElement` 使用终端快照绘制背景、文本、块字符、选择区、链接与光标，并提供 IME 定位。交互产生的内部事件在同步阶段处理，因此 `TerminalView` 同时观察终端通知，保证拖选和滚动及时重绘。

输出或相关状态变化更新快照，纯光标闪烁复用已有内容；可见行缓存复用未变化的布局。网格按设备像素对齐，备用屏幕或最新内容占满底行时采用底部锚定，将不足一行的余量放到顶部，减少调整窗口大小时的抖动。同步更新协议有超时结束机制，防止远端未关闭更新区间导致画面长期停住。

### 补全

`views::terminal` 管理补全会话、选择、弹窗及输入替换，`completion` 实现 `CompletionService`，提供命令、历史、参数、路径与项目候选。即时候选与后台查询分开，后台结果通过代次/上下文检查防止覆盖更新输入。远端目录查询通过 SFTP，避免向交互式命令行插入查询命令。初始补全与已输入命令完全匹配时，Enter 可直接交给终端执行。

补全的自动触发仅来自字符提交（含输入法提交）；手动触发仍可用。删除只过滤当前会话缓存，不发新查询，删空关闭；空输入的上下键交给 Shell，历史和光标恢复仅同步输入，不自动弹窗。输入时取消旧查询而不关闭已有面板，立即更新即时/缓存候选，再原位替换后台结果；等待期间保留的旧显示不能接受或拦截 Enter/Tab。缓存复用校验目录、Shell、替换范围、路径目录及引用语法，选择与滚动位置尽量保留。

历史候选来自 Shell 集成，不再由界面按键和执行标记重建。Bash 使用内置历史列表，Zsh 使用 `$history`；PowerShell 从 PSReadLine 配置的文件及其接纳的内存记录读取，避免用 `Get-History` 绕过 PSReadLine 忽略规则。首次导入快照，提示符恢复时同步增量，清空或截断时重置。读取和编码使用后台子进程或 PowerShell runspace；每次提示符的新增历史按顺序排队发送，初始导入期间的新命令也不丢失，不在逐键补全路径执行 Shell 查询。

`History` OSC 批次包含 Shell 会话标识、递增批次编号、模式、记录编号及结束计数，命令以 UTF-8 十六进制编码。本地 PTY 与 SSH 使用相同解析链路；终端视图只在完整批次结束后合并，拒绝过期会话、重放、乱序、不完整及超过 30 秒的批次。每条最多 4096 字节，每批及每个 Shell 来源最多 1000 条，按最近使用去重，不新增历史持久化文件。同一视图最多缓存 8 个最近 Shell 上下文，以恢复嵌套 Shell 退出后的父会话；每次提示符声明当前身份，后台批次只更新所属缓存，不切换活动来源，连接重建清空全部上下文。空白、多行及含控制字符的记录被过滤；PowerShell 的反引号续行按整条记录跳过，文件后台单次读取最多 8 MiB。

历史使用前缀匹配，PowerShell 忽略大小写，Bash/Zsh 区分大小写；删除只重用缓存，保留最近使用顺序。更新历史不会主动打开已关闭的菜单，也不会使有效的路径查询失效；当前选中项、其他来源候选及滚动位置尽量保留。目录变化不清空历史，Shell/连接重建清空旧来源。后台任务在子 Shell 中启动并保留用户的 `$!`，历史到达时保留手动打开的菜单（包括关闭自动建议和空输入的情况）。关闭历史设置立即清除并拒绝导入；新会话也通过启动环境禁用脚本读取，运行中 Shell 的脚本开关在下次会话生效。

## Shell 集成与 SSH

`shell` 使用 `include_str!` 将 `scripts/shell_integration/` 脚本编译进程序，安装包不需要额外的脚本目录。

本地仅 PowerShell 支持提示功能：将脚本写入会话专属临时目录，通过 `-NoExit -File` 加载，保留原有启动配置。临时资源由 PTY 生命周期持有，结束后释放；自定义 Shell 参数会跳过本地注入。本地 Bash、Zsh 不注入集成脚本、不改写 `ZDOTDIR`，也不显示命令提示；SSH 集成不受影响。

远端集成先尝试设置会话激活环境变量，再通过辅助 SSH 连接执行安装脚本。Bash/Zsh 脚本持久化到远端 `~/.local/share/alacrterm/shell/`，对应启动配置增加加载入口；版本与 Shell 类型清单用于判断是否更新。入口只在带激活标记的交互式会话加载，不把安装命令输入交互终端。环境变量被服务器拒绝或安装失败时继续普通登录。`ALACRTERM_SHELL_INTEGRATION=0` 禁用注入，远端还受设置开关控制。

脚本通过 OSC 上报命令阶段、工作目录、Shell 类型和可用命令，`protocol.rs` 解码应用扩展，终端核心统一维护集成脚本上报的 cwd、OSC 7 与标题目录线索，文件管理器读取同一目录状态跟随远端 `cd`；精确上报不被标题中的缩写路径覆盖。未启用集成时仍可利用远端已有的 OSC 输出和目录线索，但信息完整程度取决于 Shell。

SSH 先尝试指定的私钥，再尝试保存的密码。已保存密码无法解密时只允许手动认证。两者都没配置时才尝试 SSH Agent（最多三个身份），不扫描默认私钥。按服务器允许的方式继续多因素认证。手动输入的登录密码在认证成功后供同会话的独立连接复用，只有主动选择保存才写入加密存储。验证码不缓存。交互终端支持服务端质询和手动输入密码。默认主机密钥策略对未知主机请求用户确认并保存到 `known_hosts`，已知主机密钥变化时仅允许交互式 Ask 在用户选择更新后替换，其他策略和后台连接拒绝变更。同一台机器上的 Alacrterm 进程通过同目录的 `known_hosts.alacrterm.lock` 协调新增和更新操作。此锁不约束外部编辑器或 OpenSSH。

浏览和补全优先在已认证连接上打开专用 SFTP 通道，无法复用时回退到独立连接。独立连接优先尝试同一会话已成功认证的 Agent 身份，仍最多尝试三个身份。长传输使用独立连接，可以在终端关闭后继续。

浏览、补全与传输各有 32 个排队位置。满载时立即返回错误。浏览请求的排队、建连和执行共用 30 秒预算，补全共用 5 秒，SFTP 建连最多 20 秒。取消读取会释放对应子系统通道，已提交的写操作不会自动重放。长传输按请求等待响应，不限制整个文件的传输时长。拥塞时可跳过中间进度，完成事件保留独立位置。

连接建立后，主机探测使用单独的 exec 通道，限时 8 秒，最多接受 8 KiB 输出。结果按窗格和连接实例校验，保存图标时再次核对会话 ID、主机和端口。切换目录时保留采样历史和速率基线，合并 250 毫秒内的连续变化后重新打开监控通道。远端通过 `pwd -P` 解析符号链接，再按最长完整路径前缀选择挂载点。

## 文件管理、预览与传输

`alacrterm/src/sessions.rs` 负责会话树状态和操作，`sessions` 负责数据编辑与保存。稳定 ID 用于跨对话框、移动和重命名定位记录，树路径用于当次结构操作。

`views/src/files/state.rs` 负责当前文件系统、目录、选择及加载状态，本地使用文件系统接口，远端使用 `SshFs`。工具栏与路径输入框固定，文件列表单独滚动；文件夹单击选择、双击跳转。路径输入支持候选，跳转失败时保留输入、清空列表并提示错误。

`file_open.rs` 在下载后将文本交给内置编辑器，其他文件交给系统程序。`views/src/editor/mod.rs` 协调多标签与关闭保护；子模块 `text_document` 管理 UTF-8 BOM、原始换行和保存版本，`text_editor` 管理编辑交互，`view` 负责布局，`save_controller` 与 `remote_save` 处理保存及冲突检查。`preview_cache.rs` 管理缓存租约。保存前按大小和 SHA-256 内容指纹比较远端副本，变化时提供取消、重新加载或明确覆盖选项；这是乐观并发检查，SFTP 不提供将校验和替换合并为原子操作的通用接口。退出应用时仍直接丢弃未保存内容。`transfer_manager.rs` 将 SSH 传输事件适配到 `remote_files` 状态模型与 UI。取消请求不立即删除任务，等待工作线程清理未完成文件后再完成收尾；已完成文件及源文件保留。上传（含预览保存）先写入目标同目录的随机独占临时文件，关闭并确认成功后替换目标；取消或失败只清理临时文件，原文档保持不变。支持时使用 OpenSSH `posix-rename` 原子覆盖，通过同一认证连接上的独立 SFTP 通道提交；不支持的服务器可使用普通 rename，拒绝覆盖时返回错误，绝不先删除原文件。保存符号链接时跟随其目标，并保留原有权限位。`SshFs` 统一追踪排队和运行中的传输，包括预览写回。连接和目录扫描可取消，文件复制取消也可中断网络等待。远端清理依赖 SFTP 连接和权限；无法删除时记录警告，不能保证离线远端已清理。

## 配置、资源与日志

### 用户配置

发布构建的配置只从系统用户目录读写，不回退到安装或源码目录：

| 平台 | 配置目录 |
| --- | --- |
| Windows | `%APPDATA%\Alacrterm`，即 Roaming |
| macOS | `~/Library/Application Support/Alacrterm` |
| Linux | `$XDG_CONFIG_HOME/alacrterm`，默认 `~/.config/alacrterm` |

会话、最近访问记录和系统图标统一保存在 `sessions.json`。最近访问与系统图标变更按 250 毫秒合并，复用会话编辑的后台队列、跨进程锁和原子写入。写入前在锁内比对文件内容指纹，拒绝覆盖外部修改。指纹只保存在内存中。排队中的编辑按稳定 ID 定位目标。释放会话状态时尝试保存尚未写入的元数据。仅在旧主文件的 `revision` 与旧版 `sessions.state.json` 匹配时导入状态。下次保存时移除 `revision`，后续加载忽略旧状态文件。

主要文件为 `settings.json`、`sessions.json`、`vault.key`、可选 `keymap.json` 和独立的 `update.json`。`settings.json` 顶层保存应用偏好，`terminal` 子项保存终端参数。Debug 构建使用仓库根目录下被 Git 忽略的 `config/`，不与发布配置互相回退。按需创建配置目录。缺少 `settings.json` 时会将同目录的 `app.json` 与 `terminal.json` 合并迁移并保留未知字段，成功写入、校验后删除旧文件；已有有效的 `settings.json` 时仅以新文件为准，并清理残留旧文件。迁移解析失败时不创建新文件，也不覆盖原配置。应用使用统一配置快照与补丁入口：先校验并原子保存，再更新运行时主题和终端；保存失败保持原设置并提示。设置窗口和字号快捷键使用同一套 `Preference` 操作，只写入修改的键。补全开关按 `terminal.suggestions` 内的单个字段更新，保留未知字段和省略的默认值。字号、字重、行高和对比度范围由解析与控件共用。监听配置父目录以支持原子替换，防抖后在后台解析；无效外部修改保留最后有效配置，相同内容（包括自身保存、仅格式变化）不重复应用。

`SettingsStore` 按字段合并，保留未知字段；损坏 JSON 不直接覆盖。配置与会话使用同目录临时文件和原子替换，保存错误返回调用方；终端数值配置集中校验。安装包不携带用户配置。

### SSH 凭据

密码的读取、加密和保存都在后台执行。读取完成后只复核目标会话的连接字段和密文，重命名或修改其他会话不会中断连接。若密码无法解密，用户可选择在手动认证成功后替换。替换前须确认原记录仍匹配，且当前密钥能解密至少一条其他记录。

首次保存密码时，应用生成 32 字节随机密钥。每次写入密码时，XChaCha20-Poly1305 使用新的 24 字节随机 nonce，将 nonce、密文和 16 字节认证标签依次拼接，统一编码为 Base64 字符串，写入 `sessions.json` 中对应会话的 `password` 字段。认证数据绑定格式版本、会话 ID、主机、端口和用户名。重命名和移动会话不需要解密。更换连接目标时，需要重新输入或明确清除已保存的密码。

`vault.key` 与 `sessions.json` 位于同一目录。Debug 构建使用仓库中的 `config/`。发布版使用 Windows 的 `%APPDATA%\Alacrterm`、macOS 的 `~/Library/Application Support/Alacrterm` 或 Linux 的 `$XDG_CONFIG_HOME/alacrterm`（默认 `~/.config/alacrterm`）。Unix 密钥文件权限为 `0600`，Windows 继承配置目录权限。

首次加载已有加密记录时，如果同目录没有密钥，应用会尝试读取旧版独立数据目录中的密钥。只有能解密至少一条记录时才复制，保留原文件，已有的新密钥不会被覆盖。系统密钥链中的密码不会被读取、迁移或删除。

复制这两个文件即可在另一台机器自动解锁。请保护整个目录及其备份，避免公开分享或同步到不受信任的位置。密钥丢失后，需恢复原密钥，或清除所有旧密码后重新保存。

### 资源

SVG 图标和默认按键通过 `rust-embed` 提供；Shell 脚本通过 `include_str!` 嵌入。`assets/app-icon.svg` 为图标单一真源，派生的 `app-icon.ico` 用于 Windows 可执行文件及安装器；预生成的 `assets/app-icon-128.png`、`app-icon-256.png` 和 `app-icon.icns` 分别用于 Linux 与 macOS，打包直接复制。修改 SVG 后安装 `scripts/packaging/requirements-icons.txt` 中的手动生成依赖，运行 `python scripts/packaging/generate_icons.py` 更新并提交派生文件；Windows 安装目录无需另放 ICO。

全局主题和终端配色位于 `themes/global`、`themes/terminal`。外部资源覆盖内置默认；`foundation::resource_registry` 管理资源与目录监听，应用的 `resource_registry.rs` 提供 GPUI 适配。无效修改保留最后有效资源，删除恢复默认；后台解析与去抖后回到 UI 应用结果，旧代次通知被丢弃。偏好和资源是两类数据，资源热更新不反向保存用户偏好。

### 日志

保留现有 `log::*` 调用，`tracing-log` 桥接到 tracing subscriber，`tracing-appender` 异步写文件。直接 `eprintln!` 仍只输出 stderr，不被桥接捕获。

| 平台 | 日志目录 |
| --- | --- |
| Windows | `%LOCALAPPDATA%\Alacrterm\logs` |
| macOS | `~/Library/Logs/Alacrterm` |
| Linux | `$XDG_STATE_HOME/alacrterm/logs`，默认 `~/.local/state/alacrterm/logs` |

按 UTC 日期滚动，保留当天及之前六天，无文件大小或总容量上限；启动和每小时清理匹配的日志文件。文件统一命名为 `<程序>-YYYY-MM-DD.log`，不区分 debug/release、PID 或启动标识；同一程序当天的多个启动追加到同一文件。默认应用 INFO、依赖 WARN，`RUST_LOG` 可覆盖；现有 DEBUG 日志可能包含终端输入与远端命令。写入队列满时可能丢事件，目录不可用则回退 stderr；正常退出刷新，强制终止不保证尾部日志落盘。

WayX 子进程的 stdout、stderr 通过独立后台管道读取，分别写入 `wayx-YYYY-MM-DD.log`、`wayx-err-YYYY-MM-DD.log`；UTC 每日滚动，保留当天及之前六天，启动及每小时清理，无容量上限。Windows 目录为 `%LOCALAPPDATA%\Alacrterm\wayx`，macOS 为 `~/Library/Logs/Alacrterm/wayx`，Linux 为 `$XDG_STATE_HOME/alacrterm/wayx`（默认 `~/.local/state/alacrterm/wayx`）。同一天追加到同一程序文件，保留原始字节，不受 `RUST_LOG` 过滤；停止或启动失败不删除日志。无法创建某个日志时，该流继承父进程的对应输出；退出时先结束子进程，再限时等待管道排空。此前固定文件不自动迁移或删除。

## 平台插件与 X11

源码按平台分类，安装包只携带目标平台插件，并去掉平台目录层级：

```text
源码：plugins/windows/wayx-windows-x64/ → 安装：plugins/wayx-windows-x64/
源码：plugins/windows/conpty/           → 安装：plugins/conpty/
源码：plugins/linux/wayx-linux-x64/     → 安装：plugins/wayx-linux-x64/
源码：plugins/macos/wayx-macos-arm64/    → 安装：plugins/wayx-macos-arm64/
```

这些路径相对于主可执行文件目录；macOS 位于应用包的 `Contents/MacOS` 下。运行时兼容安装布局与源码布局。WayX 可通过 `WAYX_RUNTIME_DIR` 指定运行目录。

Windows 的 `conpty.dll` 与 `OpenConsole.exe` 配套放在 `plugins/conpty`，初始化时设置 DLL 查找路径；也兼容旧版主程序同级文件。找不到可用捆绑后端时退回系统 ConPTY。Inno Setup 升级会删除旧的根目录 ConPTY 文件和 `plugins/windows`。

`platform::Wayx` 管理 X Server 进程、就绪、显示号与启动代次，防止取消启动后旧任务重新恢复运行。`alacrterm::x11` 将显示端点适配给 SSH，`ssh::x11` 负责转发请求、cookie 验证及信道转发。WayX 相关许可保留在 [wayx-LICENSE](wayx-LICENSE)。

## 在线升级

`alacrterm::updates` 为设置页和普通标题栏提供共享模型。`Phase` 将签名版本、下载进度或包路径直接放入对应状态；安装前校验与准备在后台执行。标题栏发现更新后显示入口，点击弹出当前版本/可用版本对话框，提供取消和立刻更新；Zoom 不显示该入口。

Windows/Linux 发布构建在启用自动检查时启动后约 30 秒检查，之后每六小时检查；下载由用户触发。Debug 不在线检查。取消会中断网络等待或哈希校验，未完成下载可用于恢复。缺少可信公钥时不执行在线升级，提供手动下载入口。

| 平台 | 更新链路 |
| --- | --- |
| Windows | minisign 签名 JSON → 校验版本、大小和 SHA-256 → 下载 Inno 安装器 → 独立 helper 准备并确认 → 应用清理后退出 → helper 等待应用/WayX 结束 → 静默安装并重启 |
| macOS | Sparkle 2.10.1 标准 UI 与安装器，Rust/Objective-C 桥接；EdDSA 校验更新 ZIP，应用使用 ad-hoc 临时签名，不做 Developer ID 签名或公证 |
| Linux deb | 验证签名元数据及 deb，打开可用的系统安装工具；否则显示安全引用路径的 `sudo apt install` 命令，由系统处理提权与依赖，安装后手动重启 |

Windows 每次安装使用唯一任务目录、按安装位置隔离的跨进程锁，以及 ready/commit 握手。主程序只在 helper 准备就绪且退出清理完成后提交安装；取消更新操作时清理未提交 helper。helper 再次独立验证，结果写入任务目录，应用下次启动读取。安装失败不承诺自动回滚。

macOS 使用 Sparkle 原生流程，不使用 `sparklers`。推迟重启回调与原生退出路径接入退出协调器；跳过、取消、关闭和更新周期结束会清理临时状态。应用不会自行覆盖 macOS 应用包或 Linux 系统目录。

### 发布配置与流水线

`.github/workflows/` 仅编排命令和调用脚本；打包、签名与发布实现位于 `scripts/packaging/`，Python 回归测试位于 `scripts/test/`。

- `ci.yml` 在 PR 和 `main` 推送时并行启动 Format、Linux、Windows 和 macOS。Format 只执行格式检查。各平台在同一台 Runner 上依次执行 Clippy 和工作区测试。Linux 执行 Python 回归测试，Linux 和 macOS 执行 Sparkle 状态测试。
- 推送到 `main` 时，各平台测试通过后独立打包，上传安装包、校验和与构建清单，保留七天。PR 更新会取消该 PR 的旧运行。
- `release.yml` 校验标签、版本和签名配置，复用本仓库相同 SHA 的成功 `main` CI 运行。三平台产物过期时调用 `ci.yml` 重新打包。签名前检查来源、文件集合、摘要与公钥指纹。允许同一运行 ID 下不同重试次数的产物。

Format 限时 5 分钟，各平台限时 90 分钟。发布最多等待 CI 95 分钟，找不到对应运行时等待 5 分钟，失败或取消立即阻止发布。签名与发布各限时 30 分钟。

发布阶段串行执行，按语义版本决定是否设为 latest；不假定 GitHub concurrency 是 FIFO 队列，取消的待发布运行可重跑。生成签名更新源后，一次调用 `gh release create --draft` 上传全部附件，再直接公开；不查找或恢复旧草稿，不重新下载远端附件校验，也不生成发布清单。同 tag 的 Release 已存在时创建失败，不覆盖既有附件；上传失败留下的草稿需要先手动清理再重试。安装包来源、摘要与签名的发布前校验保留，发布前后仍核对 tag 指向。

GitHub Repository Variables：`ALACRTERM_UPDATE_PUBLIC_KEYS` 为一个或多个 minisign 公钥 Base64 行，`SPARKLE_PUBLIC_KEY` 为 Sparkle 公钥。两者分别服务 JSON 更新源和 Sparkle 更新包，不是同一套密钥。

GitHub Repository Secrets：

| 名称 | 内容 |
| --- | --- |
| `MINISIGN_SECRET_KEY` / `MINISIGN_PASSWORD` | 完整 minisign 私钥文件及密码；无密码密钥可留空密码 |
| `SPARKLE_PRIVATE_KEY` | Sparkle 导出的私钥 Base64 文本 |

私钥不入仓库。所有 macOS 包均使用 ad-hoc 临时签名，不要求付费 Apple 开发者账号，也不做 Developer ID 签名或公证；正式发布仍要求 Sparkle 更新包签名。首次打开可能被 Gatekeeper 拦截，尝试打开后可在“系统设置 → 隐私与安全性”中允许打开。Windows 安装器目前未做 Authenticode 签名。轮换更新密钥需先发布同时信任新密钥的版本，再切换后续签名。

更新入口固定为 GitHub Releases latest 下的 `update.json` / `appcast.xml`；包 URL 指向具体版本。保留 macOS bundle ID `com.alacrterm.app` 与 Windows `AppId=Alacrterm`，避免破坏后续升级。

## 验证与维护边界

常用本地检查与 CI 保持一致：

```sh
cargo fmt --check
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --workspace --all-features --locked
python -m unittest discover -s scripts/test -p 'test_*.py'
bash scripts/test/test_sparkle_state.sh
```

修改能力模块时补充对应 crate 的定向验证，例如 `settings`、`sessions`、`ssh`、`remote_files` 或 `platform`。需要宿主显示与实际 WayX 的测试可能默认忽略，不能把跳过视为已验证。上述命令也不代表整个 workspace 的所有测试已覆盖。

Linux 检查不能替代 Windows ConPTY/Inno 或 macOS AppKit/Sparkle 原生验证。布局、焦点、拖动和菜单需要 GUI 回归；在线升级需要真实签名与前后两个版本的安装演练，覆盖取消、损坏包、多实例、路径含空格、未保存文件及用户配置保留。
