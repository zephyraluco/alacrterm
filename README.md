<div align="center">

<h1>ALACRTERM</h1>
<h2><em>Local terminals, SSH sessions, file management, and X11 forwarding in one workspace</em></h2>

<p>
  <a href="https://github.com/zephyraluco/alacrterm/actions/workflows/test.yml"><img src="https://img.shields.io/github/actions/workflow/status/zephyraluco/alacrterm/test.yml?branch=main&style=for-the-badge&logo=githubactions&logoColor=white&label=Test" alt="Test"></a>
  <a href="https://github.com/zephyraluco/alacrterm/actions/workflows/package.yml"><img src="https://img.shields.io/github/actions/workflow/status/zephyraluco/alacrterm/package.yml?branch=main&style=for-the-badge&logo=githubactions&logoColor=white&label=Package" alt="Package"></a>
  <a href="https://github.com/zephyraluco/alacrterm/releases"><img src="https://img.shields.io/github/v/release/zephyraluco/alacrterm?style=for-the-badge&color=2E8B57&logo=github" alt="GitHub release"></a>
  <a href="https://github.com/zephyraluco/alacrterm/stargazers"><img src="https://img.shields.io/github/stars/zephyraluco/alacrterm?style=for-the-badge&logo=github&logoColor=white" alt="GitHub stars"></a>
  <a href="./LICENSE"><img src="https://img.shields.io/badge/License-Apache_2.0-blue?style=for-the-badge" alt="Apache-2.0 License"></a>
</p>

<p>
  English · <a href="./README.zh-CN.md">简体中文</a>
</p>

<p>
  <a href="https://github.com/zephyraluco/alacrterm/releases">Download</a> ·
  <a href="./docs/architecture.md">Architecture (Chinese)</a> ·
  <a href="https://github.com/zephyraluco/alacrterm/issues">Report an issue</a>
</p>

</div>

---

Alacrterm is a desktop terminal built from scratch with Rust, GPUI, and gpui-kit, with terminal emulation powered by Alacritty. Organize local shells and remote SSH connections across tabs and split panes, browse and edit remote files over SFTP, monitor Linux host metrics in real time, and run remote graphical applications through a bundled X Server.

It is structured as a layered 13-crate workspace: pure-Rust `ssh`, `settings`, `session`, `transfer`, `platform`, `updater`, and `util` crates stay independent of the UI layer, while `terminal`, `terminal_view`, `shell_integration`, `completion`, and `alacrterm` assemble rendering, interactive completion, and workspace layout on top.

<p align="center">
  <img src="./docs/screenshots/welcome.png" alt="Alacrterm welcome screen">
</p>

<p align="center">
  <img src="./docs/screenshots/ssh-terminal.jpg" alt="Alacrterm SSH terminal with X11 forwarding and system monitor">
</p>

> [!NOTE]
> **Available today:**
>
> - **Tabs, splits, and Zoom:** Drag tabs to organize Dock terminal groups, split panes inside a tab, and toggle Zoom to focus on the current group without changing OS fullscreen state
> - **Local and SSH sessions:** Launch local shells or saved SSH connections from the tab bar `+` menu or the sessions sidebar, organized in nested folders with host key verification
> - **Command completion & shell integration:** Suggestions combining shell history, available commands, subcommand specs, local/SFTP path lookups, and project metadata
> - **SFTP file management & preview editor:** Browse remote directories synced with terminal `cd`, jump with path autocomplete, preview/edit text files with conflict checks, and upload or download with progress and cancellation
> - **X11 forwarding:** Manage a bundled WayX X Server and route SSH X11 channels directly to the local display service
> - **SSH system monitor:** Compact status strip showing remote CPU history, memory, network upload/download rates, uptime, login sessions, and current partition usage over a multiplexed read-only exec channel
> - **Themes & keybindings:** Switch UI themes and terminal palettes, hot-reload external theme resources, and customize keyboard shortcuts
> - **Online updates:** Signed update feeds with an Inno Setup helper on Windows, native Sparkle UI on macOS, and system deb installation on Linux

---

# Getting Started

## Install

Download the package for your platform from [GitHub Releases](https://github.com/zephyraluco/alacrterm/releases).

| Platform | Current package target | Installation |
| --- | --- | --- |
| Windows | x64 | Run `*-setup.exe`; installs for the current user by default |
| macOS | Apple Silicon / ARM64 | Open the `.dmg` and drag Alacrterm into Applications |
| Linux | x64, Ubuntu 24.04 or compatible | Install the `.deb` with your system package manager |

On Linux, replace the filename below with the package you downloaded:

```sh
sudo apt install ./alacrterm-<version>-linux-x64.deb
```

If a release is not yet available, or you want to try a branch build, download installer artifacts from a successful [Package Actions](https://github.com/zephyraluco/alacrterm/actions/workflows/package.yml) run. Artifacts are retained for seven days. Windows installers are currently not Authenticode signed.

## Open a terminal or connection

1. Launch the app, click `+` in the tab bar (or use the welcome screen), and choose a local terminal.
2. Create and save an SSH connection in the sessions sidebar, then open it from the sidebar or the `+` menu.
3. Drag tabs to create splits. Use the Zoom button to expand or restore the current terminal group.
4. Use the bottom status bar to toggle side panels, browse files for the current session, or view active transfers.

The first connection to an unknown SSH host requires host key confirmation. X11 forwarding also requires the remote SSH server to allow forwarding and the remote environment to support the graphical application you want to run.

## Update

Check for updates in Settings, or click the update entry in the normal-mode title bar to review the current and available versions before installing. macOS uses Sparkle's native update UI. Linux hands the deb package to a system installation tool; restart the app manually after installation.

---

# Features

## Command completion and shell integration

- Local shell integration currently targets PowerShell (`powershell` / `pwsh`) using a per-session temporary script cleaned up on PTY exit.
- Remote SSH sessions install lightweight Bash/Zsh hooks into `~/.local/share/alacrterm/shell/` via an auxiliary channel and report prompt phases, working directory, available commands, and incremental history over OSC sequences.
- Path and project completions query the local filesystem or SFTP asynchronously without injecting probe commands into your interactive shell.

## File management and preview editor

- The files sidebar follows the active SSH terminal's working directory and uses a dedicated SFTP connection so directory browsing stays responsive during large transfers.
- Text files open in the built-in multi-tab editor with UTF-8 BOM and line-ending preservation, optimistic SHA-256 conflict checks on save, and atomic staged uploads (`posix-rename` when supported). Non-text files open with the system default application.

## SSH system monitor

The active SSH terminal displays remote CPU history, memory, upload/download rates, uptime, login sessions, and current partition usage in the bottom status bar:

- CPU, memory, network rates, and uptime refresh every **2 seconds**
- Login records refresh about every **10 seconds**
- Filesystem metadata refreshes about every **30 seconds**

Monitoring runs over a separate read-only exec channel multiplexed onto the terminal's existing SSH connection and currently supports Linux hosts exposing `/proc`. Local terminals do not display system metrics.

---

# Configuration

## Where state lives

Release builds keep user configuration and runtime logs separate from installation files:

| Platform | User configuration directory | Log directory |
| --- | --- | --- |
| Windows | `%APPDATA%\Alacrterm` | `%LOCALAPPDATA%\Alacrterm\logs` |
| macOS | `~/Library/Application Support/Alacrterm` | `~/Library/Logs/Alacrterm` |
| Linux | `$XDG_CONFIG_HOME/alacrterm` (`~/.config/alacrterm`) | `$XDG_STATE_HOME/alacrterm/logs` (`~/.local/state/alacrterm/logs`) |

## Files and resources

- **User files:** `settings.json`, `sessions.json`, optional `keymap.json`, and `update.json`. Debug builds use `config/` at the repository root (ignored by Git and excluded from installers).
- **Themes:** Global UI themes and terminal color schemes live in `themes/global` and `themes/terminal` and support external hot-reloading.
- **Logs:** Daily UTC rotation with 7-day retention by default (`RUST_LOG` supported). See the [architecture document](./docs/architecture.md#配置资源与日志) for details.
- **Icons:** File and folder icons use [Material Icon Theme](https://github.com/material-extensions/vscode-material-icon-theme) (MIT).

---

# Development

## Requirements

- Rust stable (2024 edition), including `rustfmt` and `clippy`
- A native C/C++ build toolchain
- Python 3.11+ for packaging and Python regression tests
- **Windows:** MSVC toolchain; Inno Setup 6 for building installers
- **macOS:** Xcode Command Line Tools; Sparkle framework prepared before building with Sparkle integration

Install native dependencies on Ubuntu 24.04 (matching CI):

```sh
sudo apt-get update
sudo apt-get install -y cmake clang libfontconfig1-dev libfreetype-dev \
  libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev libegl1-mesa-dev \
  libvulkan-dev libxcb1-dev libxcb-shape0-dev libxcb-xfixes0-dev \
  libssl-dev libasound2-dev
```

## Build and run from source

```sh
git clone https://github.com/zephyraluco/alacrterm.git
cd alacrterm
cargo run --locked -p alacrterm
```

Run on a machine with a desktop display. Platform runtime resources live under `plugins/` in the repository and are discovered automatically in development builds.

To compile Sparkle integration on macOS before building:

```sh
python3 scripts/packaging/fetch_sparkle.py
export SPARKLE_FRAMEWORK_DIR="$PWD/target/sparkle"
```

Online updates target installed release builds; debug builds do not perform online update checks.

## Toolchain and validation

Local checks matching CI:

```sh
cargo fmt --check
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked -p alacrterm -p terminal -p terminal_view -p completion -p shell_integration -p updater -p alacrterm-update-helper -p util -p settings -p session -p transfer -p platform
cargo test --locked -p ssh --lib --test roundtrip
python -m unittest discover -s scripts/test -p 'test_*.py'
```

Create an installer for the current platform (output lands in `dist/`):

```sh
cargo build --release --locked -p alacrterm -p alacrterm-update-helper
python scripts/packaging/package.py
```

See the [packaging guide](./scripts/packaging/README.md) for platform dependencies, signing, and release requirements.

---

# Feedback and Contributions

Use [Issues](https://github.com/zephyraluco/alacrterm/issues) to report bugs or suggest features. Include your operating system, app version, reproduction steps, and relevant screenshots or redacted logs.

Run the validation checks above before submitting code. For changes to window interactions or platform integrations, note which platforms and workflows you tested.

---

# Acknowledgments & License

- [Zed](https://github.com/zed-industries/zed): Reference for terminal view implementation and interaction design.
- [GPUI](https://github.com/zed-industries/zed/tree/main/crates/gpui) and [gpui-kit](https://github.com/longbridge/gpui-kit): Windowing, rendering, and UI components.
- [Alacritty](https://github.com/alacritty/alacritty): Terminal emulation core.

Alacrterm is distributed under [Apache-2.0](https://www.apache.org/licenses/LICENSE-2.0). [GPUI](https://github.com/zed-industries/zed/tree/main/crates/gpui) and [gpui-kit](https://github.com/longbridge/gpui-kit) are likewise licensed under Apache-2.0.
