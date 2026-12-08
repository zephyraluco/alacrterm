<div align="center">

<h1>ALACRTERM</h1>
<h2><em>将本地终端、SSH 会话、文件管理和 X11 转发放在同一个工作区</em></h2>

<p>
  <a href="https://github.com/zephyraluco/alacrterm/actions/workflows/test.yml"><img src="https://img.shields.io/github/actions/workflow/status/zephyraluco/alacrterm/test.yml?branch=main&style=for-the-badge&logo=githubactions&logoColor=white&label=Test" alt="Test"></a>
  <a href="https://github.com/zephyraluco/alacrterm/actions/workflows/package.yml"><img src="https://img.shields.io/github/actions/workflow/status/zephyraluco/alacrterm/package.yml?branch=main&style=for-the-badge&logo=githubactions&logoColor=white&label=Package" alt="Package"></a>
  <a href="https://github.com/zephyraluco/alacrterm/releases"><img src="https://img.shields.io/github/v/release/zephyraluco/alacrterm?style=for-the-badge&color=2E8B57&logo=github" alt="GitHub Release"></a>
  <a href="https://github.com/zephyraluco/alacrterm/stargazers"><img src="https://img.shields.io/github/stars/zephyraluco/alacrterm?style=for-the-badge&logo=github&logoColor=white" alt="GitHub stars"></a>
  <a href="./LICENSE"><img src="https://img.shields.io/badge/License-Apache_2.0-blue?style=for-the-badge" alt="Apache-2.0 许可证"></a>
</p>

<p>
  <a href="./README.md">English</a> · 简体中文
</p>

<p>
  <a href="https://github.com/zephyraluco/alacrterm/releases">下载安装</a> ·
  <a href="./docs/architecture.md">架构文档</a> ·
  <a href="https://github.com/zephyraluco/alacrterm/issues">问题反馈</a>
</p>

</div>

---

Alacrterm 是使用 Rust、GPUI 和 gpui-kit 构建的桌面终端，终端模拟基于 Alacritty。你可以在标签和分屏之间组织本地 Shell 与远程 SSH 连接，通过 SFTP 浏览和编辑远端文件，在底栏实时查看 Linux 远端主机指标，并通过内置 X Server 运行远端图形程序。

项目采用分层的 13-crate 工作区结构：`ssh`、`settings`、`session`、`transfer`、`platform`、`updater` 与 `util` 等下层能力完全脱离 UI，而 `terminal`、`terminal_view`、`shell_integration`、`completion` 与 `alacrterm` 在其之上组装终端渲染、交互式补全与桌面工作区。

<p align="center">
  <img src="./docs/screenshots/welcome.png" alt="Alacrterm 欢迎页">
</p>

<p align="center">
  <img src="./docs/screenshots/ssh-terminal.jpg" alt="Alacrterm SSH 终端、X11 转发与系统监控状态栏">
</p>

> [!NOTE]
> **当前已具备：**
>
> - **标签、分屏与 Zoom**：拖动标签组织多个 Dock 终端组、在标签内分屏并调整比例；Zoom 放大当前终端组，专注于手头会话
> - **本地与 SSH 会话**：从标签栏 `+` 菜单或会话侧边栏启动本地终端或保存的 SSH 连接，支持文件夹分组与主机密钥确认
> - **命令补全与 Shell 集成**：结合 Shell 历史、可用命令清单、常用参数规范、本地/SFTP 路径查询与项目元数据提供候选
> - **SFTP 文件管理与内置预览编辑**：跟随终端 `cd` 同步远端目录，支持路径输入补全、带冲突检查的文本编辑写回，以及可取消的上传/下载进度管理
> - **X11 转发**：集成 WayX，管理本地 X Server 并将 SSH X11 信道直接连接到本地显示服务
> - **SSH 系统监控**：复用终端 SSH 连接的独立只读 exec 通道，在底栏展示远端 CPU 历史、内存、上下行速率、运行时间、登录连接及当前分区占用
> - **主题与按键**：切换界面主题和终端配色，热加载外部主题资源，自定义快捷键
> - **在线升级**：支持签名更新源，提供 Windows Inno Setup 独立 helper 更新、macOS Sparkle 原生更新与 Linux deb 安装入口

---

# 快速开始

## 下载安装

从 [GitHub Releases](https://github.com/zephyraluco/alacrterm/releases) 下载对应平台的安装包。

| 平台 | 当前打包目标 | 安装方式 |
| --- | --- | --- |
| Windows | x64 | 运行 `*-setup.exe`，默认安装到当前用户目录 |
| macOS | Apple Silicon / ARM64 | 打开 `.dmg`，将 Alacrterm 拖入 Applications |
| Linux | x64，Ubuntu 24.04 或兼容系统 | 使用系统包管理器安装 `.deb` |

Linux 安装示例，将文件名替换为实际下载的文件：

```sh
sudo apt install ./alacrterm-<版本>-linux-x64.deb
```

尚无正式发布或需要体验分支版本时，可从 [Package Actions](https://github.com/zephyraluco/alacrterm/actions/workflows/package.yml) 的成功运行中下载安装包产物，保留时间为七天。Windows 安装器目前未做 Authenticode 签名。

## 创建终端与连接

1. 启动应用，点击标签栏的 `+`（或在欢迎页新建），选择本地终端。
2. 在会话侧边栏创建并保存 SSH 连接，再从会话列表或 `+` 菜单打开。
3. 拖动标签创建分屏，使用 Zoom 按钮放大或还原当前终端组。
4. 通过底部状态栏切换侧边面板，浏览当前会话文件或查看在途传输任务。

首次连接未知 SSH 主机时，需要确认主机密钥。X11 转发还需要远端 SSH 服务允许该功能，并具备运行相应图形程序所需的环境。

## 更新应用

在设置的更新页检查新版本，或点击普通模式标题栏中的“可升级”按钮，查看当前版本和可用版本，再选择“立刻更新”。macOS 使用 Sparkle 原生更新界面；Linux 通过系统安装工具处理 deb，安装后手动重启应用。

---

# 核心能力

## 命令补全与 Shell 集成

- 本地 Shell 集成当前面向 PowerShell（`powershell` / `pwsh`），通过会话专属临时脚本加载并在 PTY 退出时自动清理。
- 远端 SSH 会话通过辅助通道将轻量 Bash/Zsh 脚本安装到远端 `~/.local/share/alacrterm/shell/`，经由 OSC 序列上报提示符阶段、工作目录、可用命令和增量历史。
- 路径和项目补全在后台通过本地文件系统或 SFTP 查询，不向交互式命令行插入探针命令。

## 文件管理与预览编辑

- 文件侧边栏跟随当前 SSH 终端的工作目录，使用独立 SFTP 连接浏览目录，大文件传输时仍保持流畅。
- 文本文件在内置多标签编辑器中打开，保留 UTF-8 BOM 与原始换行，保存前执行 SHA-256 冲突检查并通过临时文件原子替换（服务端支持时使用 `posix-rename`）；非文本文件交给系统默认程序打开。

## SSH 系统监控

底部状态栏实时展示当前 SSH 主机的 CPU 历史、内存、上下行速率、运行时间、登录连接及当前分区占用：

- CPU、内存、网速和运行时间每 **2 秒** 采样一次
- 登录信息约每 **10 秒** 刷新一次
- 磁盘分区元数据约每 **30 秒** 刷新一次

监控复用当前终端 SSH 连接的独立只读 exec 通道，当前支持提供 `/proc` 的 Linux 远端；本地终端不显示系统指标。

---

# 配置

## 配置与日志目录

发布版本将用户配置与运行时日志和安装目录分开保存：

| 平台 | 用户配置目录 | 日志目录 |
| --- | --- | --- |
| Windows | `%APPDATA%\Alacrterm` | `%LOCALAPPDATA%\Alacrterm\logs` |
| macOS | `~/Library/Application Support/Alacrterm` | `~/Library/Logs/Alacrterm` |
| Linux | `$XDG_CONFIG_HOME/alacrterm`（默认 `~/.config/alacrterm`） | `$XDG_STATE_HOME/alacrterm/logs`（默认 `~/.local/state/alacrterm/logs`） |

## 文件与资源

- **用户文件**：`settings.json`、`sessions.json`、可选 `keymap.json` 和 `update.json`。Debug 构建使用仓库根目录下的 `config/`（Git 忽略，不打进安装包）。
- **主题资源**：全局界面主题与终端配色位于 `themes/global` 和 `themes/terminal`，支持外部资源热重载。
- **日志**：按 UTC 每日滚动，默认保留七天，支持 `RUST_LOG` 覆盖，详见[架构文档](./docs/architecture.md#配置资源与日志)。
- **图标**：文件与文件夹图标采用 [Material Icon Theme](https://github.com/material-extensions/vscode-material-icon-theme)（MIT）。

---

# 开发

## 环境准备

- Rust stable（2024 edition），包含 `rustfmt` 和 `clippy`
- 本机 C/C++ 构建工具链
- Python 3.11+，用于打包和 Python 回归测试
- **Windows**：MSVC 工具链；生成安装器还需要 Inno Setup 6
- **macOS**：Xcode Command Line Tools；集成 Sparkle 的构建需先准备框架

Ubuntu 24.04 的原生依赖与 CI 一致：

```sh
sudo apt-get update
sudo apt-get install -y cmake clang libfontconfig1-dev libfreetype-dev \
  libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev libegl1-mesa-dev \
  libvulkan-dev libxcb1-dev libxcb-shape0-dev libxcb-xfixes0-dev \
  libssl-dev libasound2-dev
```

## 从源码运行

```sh
git clone https://github.com/zephyraluco/alacrterm.git
cd alacrterm
cargo run --locked -p alacrterm
```

请在具备桌面显示环境的本机运行。仓库中的 `plugins/` 提供各平台运行资源，开发构建会自动发现，无需手动复制。

macOS 如需编译 Sparkle 集成，在构建前执行：

```sh
python3 scripts/packaging/fetch_sparkle.py
export SPARKLE_FRAMEWORK_DIR="$PWD/target/sparkle"
```

在线升级面向发布应用，Debug 构建不执行在线更新检查。

## 检查与打包

本地检查与 CI 保持一致：

```sh
cargo fmt --check
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked -p alacrterm -p terminal -p terminal_view -p completion -p shell_integration -p updater -p alacrterm-update-helper -p util -p settings -p session -p transfer -p platform
cargo test --locked -p ssh --lib --test roundtrip
python -m unittest discover -s scripts/test -p 'test_*.py'
```

生成当前平台的安装包（产物输出到 `dist/`）：

```sh
cargo build --release --locked -p alacrterm -p alacrterm-update-helper
python scripts/packaging/package.py
```

各平台依赖、签名和发布要求见[打包说明](./scripts/packaging/README.md)。

---

# 反馈与贡献

通过 [Issues](https://github.com/zephyraluco/alacrterm/issues) 提交问题或功能建议。报告问题时请附上操作系统、应用版本、复现步骤，以及必要的截图或脱敏日志。

提交代码前请运行上述检查；涉及窗口交互或平台集成时，也请说明实际验证的平台与操作。

---

# 致谢与许可证

- [Zed](https://github.com/zed-industries/zed)：终端视图实现与交互设计参考。
- [GPUI](https://github.com/zed-industries/zed/tree/main/crates/gpui) 与 [gpui-kit](https://github.com/longbridge/gpui-kit)：窗口、渲染与界面组件。
- [Alacritty](https://github.com/alacritty/alacritty)：终端模拟核心。

Alacrterm 以 [Apache-2.0](https://www.apache.org/licenses/LICENSE-2.0) 发布。使用的 [GPUI](https://github.com/zed-industries/zed/tree/main/crates/gpui) 与 [gpui-kit](https://github.com/longbridge/gpui-kit) 同为 Apache-2.0 许可。
