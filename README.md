# TYUT Keepalive

太原理工大学校园网自动认证与保活工具，采用原生 Rust CLI 后台与 Tauri 2 GUI 客户端。官方仓库：[NoRegret-L/tyut-keepalive](https://github.com/NoRegret-L/tyut-keepalive)。

> CLI-first 正式版本以 Releases 页面为准。Windows/macOS 提供 GUI 与独立 CLI；Linux 仅提供 CLI。

## 安装

下载入口：[最新正式版本（Releases）](https://github.com/NoRegret-L/tyut-keepalive/releases/latest)。

| 系统 | 推荐安装方式 | 可用版本 |
| --- | --- | --- |
| Windows 10/11 x64 | Scoop | GUI + CLI / 独立 CLI |
| Linux x64（Ubuntu 20.04 及以上为兼容性基线） | 在线安装脚本 | CLI |
| macOS（Intel / Apple Silicon） | DMG | GUI + CLI / 独立 CLI |

### Windows：Scoop

使用普通 PowerShell（不需要管理员权限）。如果尚未安装 [Scoop](https://scoop.sh/)，先运行：

```powershell
Set-ExecutionPolicy -ExecutionPolicy RemoteSigned -Scope CurrentUser
Invoke-RestMethod -Uri https://get.scoop.sh | Invoke-Expression
```

安装 TYUT Keepalive：

```powershell
scoop install https://github.com/NoRegret-L/tyut-keepalive/releases/latest/download/tyut-keepalive.json
```

从开始菜单打开 TYUT Keepalive，输入校园网账号和密码。更新使用应用内的更新按钮，仅更新本应用。

也可以从 Releases 下载 `.msi` 安装 GUI，或下载 `TYUT-Keepalive-CLI-v*-windows-x64.zip` 使用独立 CLI（解压后将所在目录加入 PATH）。GUI 需要 Microsoft Edge WebView2 Runtime。

### Linux：在线安装（推荐）

在普通用户终端执行：

```bash
curl --proto '=https' -fsSL https://raw.githubusercontent.com/NoRegret-L/tyut-keepalive/main/install.sh | bash
```

首次安装需要 `curl`、`python3` 和 `minisign`（Ubuntu/Debian 缺少时可执行 `sudo apt install curl python3 minisign`，无需新增软件源）。已有 CLI 升级可复用内置验签，无需 Minisign。安装器本身不需要 sudo。

自动下载并验证最新正式版，安装至 `~/.local/bin/tyut-keepalive-cli`，保留账号及配置。Bash/Zsh 新终端自动使用配置的 PATH；当前终端如未找到命令，执行：

```bash
export PATH="$HOME/.local/bin:$PATH"
tyut-keepalive-cli --version
```

再次执行同一安装命令即可升级：先验证签名，再停止、替换并恢复原有后台；健康检查失败时尝试恢复旧程序。首次安装不会自动登录或启用自启。

离线安装：从 Releases 下载 `TYUT-Keepalive-CLI-v*-linux-x64.tar.gz` 及同名 `.sig`，验证后解压安装。仅支持 Linux x64，无需桌面环境或解锁密钥库。

### macOS：DMG

从 Releases 下载 `TYUT.Keepalive_*_universal.dmg`，打开后将 TYUT Keepalive 拖入「应用程序」，再启动并设置校园网账号密码。Intel 和 Apple Silicon 使用同一个安装包。更新使用应用内的更新按钮。

如果只需要 CLI，下载 `TYUT-Keepalive-CLI-v*-macos-universal.tar.gz`，在下载目录执行：

```bash
mkdir -p ~/.local/bin ~/.local/opt/tyut-keepalive-cli
tar -xzf TYUT-Keepalive-CLI-v0.9.4-macos-universal.tar.gz -C ~/.local/opt/tyut-keepalive-cli
install -m 755 ~/.local/opt/tyut-keepalive-cli/tyut-keepalive-cli ~/.local/bin/tyut-keepalive-cli
export PATH="$HOME/.local/bin:$PATH"
```

其他版本替换压缩包文件名；将最后一行加入 `~/.zshrc`（Zsh）或对应 Shell 的启动配置。

> 当前正式发布暂未提供 APT 软件包或 Homebrew Formula；不要使用尚未配置的 apt/brew 安装命令。

## 使用

GUI：打开应用，在连接设置中保存账号密码即可。可在设置页启用自启和通知，关闭窗口默认隐藏至托盘。

桌面端测速：在概览页点击「开始测速」，查看到教育网太原节点的 HTTP 响应时延和下载速度。单次最多读取 20 MB，不保存文件，不测上传。

CLI：首次配置并启动（Windows、Linux、macOS 通用）：

```sh
tyut-keepalive-cli setup
tyut-keepalive-cli start
tyut-keepalive-cli autostart enable
tyut-keepalive-cli status --json
```

常用命令：

| 命令 | 功能 |
| --- | --- |
| `tyut-keepalive-cli status` | 查看状态 |
| `tyut-keepalive-cli pause` / `resume` | 暂停 / 恢复保活 |
| `tyut-keepalive-cli logs` | 查看日志 |
| `tyut-keepalive-cli stop` | 停止后台 |
| `tyut-keepalive-cli autostart disable` | 关闭自启 |

Linux 使用上方在线安装命令即可升级；其他平台独立 CLI 手动升级前先停止旧后台，并按下文「签名更新」验证新压缩包。Linux 从旧版本升级后如账号未配置，重新执行一次 `setup` 即可；凭据使用本地私有文件保存（非加密），无需手动解锁旧密钥库。GUI 与 CLI 共用后台，不要同时运行旧版独立后台。

## 日志、凭据与安全

- Windows/macOS 继续使用 Credential Manager / Keychain，并保持旧版迁移机制。Linux 凭据保存在 `${XDG_DATA_HOME:-$HOME/.local/share}/com.tyut.keepalive/credentials/credentials.json`（目录 700、文件 600），检查所有权及符号链接，原子写入并同步磁盘。**Linux 文件未加密**：协议 XOR 可逆，同用户进程、root 或可读取磁盘/备份的主体可能读取凭据；如需静态加密请使用系统磁盘加密。此设计允许无人值守重启恢复，不需要系统密钥库。Linux 不会自动读取旧 Secret Service 或 config.enc。
- Linux 旧凭据可在停止后台后显式执行 `tyut-keepalive-cli migrate-credentials`（可能要求解锁旧密钥库）；若本地已有记录则拒绝覆盖。默认也可直接 setup，无须迁移。新文件持久化且回读成功后才尝试删除旧密钥库记录。若直接 setup 或迁移清除失败，旧密钥库记录可能保留；停止后台后可单独运行 `tyut-keepalive-cli clear-legacy-credentials` 清理。正常 `clear` 仅清除当前本地记录及旧 config.enc，不访问旧密钥库，且不会自动恢复旧记录。
- 凭据清除失败时保存不含秘密的清除标记，阻止下次启动自动使用未删除的凭据；再次清除或明确保存新凭据可恢复。若应用数据目录本身不可写，无法保证标记落盘。
- 日志位于 Tauri 应用数据目录的 telemetry 子目录；两个约 1 MiB 的 JSONL 文件轮转，界面显示最近 200 条。日志不保存账号、密码、IP、MAC 或认证请求 URL。
- 统计是程序的网络观察结果，不等于校方服务器的登录会话统计。HTTPS 204 双端点探测仅证明特定服务可达，可能受校园网放行规则或外部服务故障影响。Linux 电源监听依赖 systemd-logind。
- 后端统一处理网络变化、休眠、暂停和恢复，防止并发认证及过期任务结果覆盖状态。
- 仅本地主窗口获准调用必要 IPC；不授权 WebView 通用通知、更新、文件系统、Shell 或远程事件发送权限。CSP 禁止远程脚本。RustSec 审计及配置检查进入 CI。
- 连通性检测优先请求小米、华为 HTTPS 204 端点，不发送校园网凭据、认证 Cookie 或 MAC；外部服务可见常规连接元数据。校园 Portal 探测仍使用校方既有 HTTP 协议；认证请求使用 HTTPS。密钥库、真实校园网、托盘、通知及休眠恢复需要实机验证。

## 签名更新

关于页在配置有效公钥后启动检查一次，并提供手动检查；安装必须由用户确认。官方 updater 使用 HTTPS、Minisign 签名和签名版本绑定，禁止降级。未配置公钥时更新停用，构建仍可用于开发。GUI 自动更新仅支持 Windows/macOS；独立 CLI 提供签名压缩包，需核验签名并停止后台后手动替换。Linux 旧版 GUI 不再提供更新目标。下载更高版本的独立 CLI 归档及同名 `.sig` 后，执行 `tyut-keepalive-cli verify-update ARCHIVE SIG`（用实际文件名替换参数）。校验通过后执行 `tyut-keepalive-cli stop`，解压替换可执行文件并重新启动；不要在运行时覆盖 Windows 可执行文件。

发布维护者在可信本机运行：

```sh
npm ci
npm run tauri -- signer generate -w ~/.tauri/tyut-keepalive.key
```

仅将 .pub 文件内容填入 src-tauri/tauri.conf.json 的 plugins.updater.pubkey。私钥和密码应保存于 GitHub Actions Secrets（TAURI_SIGNING_PRIVATE_KEY、TAURI_SIGNING_PRIVATE_KEY_PASSWORD），不得提交或发送给他人。丢失私钥可能使既有安装无法安全升级。更新签名不是 Windows Authenticode 或 macOS Developer ID 签名的替代品。

正式发布须统一所有 workspace 版本。发布工作流生成签名草稿；通过 CI、系统签名及实机验收前不公开。CLI 与 GUI 共享相同构建源码。

## 源码开发

安装 Rust stable、Node.js 24、Python 3.11+ 及 [Tauri 平台依赖](https://v2.tauri.app/start/prerequisites/)。

Linux CLI 构建：
```sh
sudo apt-get install -y build-essential pkg-config cmake libdbus-1-dev
cargo build --manifest-path src-tauri/Cargo.toml -p tyut-keepalive-cli --release --locked
cargo test --manifest-path src-tauri/Cargo.toml -p tyut-keepalive-core -p tyut-keepalive-cli -p tyut-keepalive-ipc --locked
```

Windows/macOS GUI 本地开发先用同一构建模式编译 CLI，再运行 GUI，两个可执行文件须位于同一目录。

开发检查采用锁定依赖；新增依赖的提交阶段可临时由开发 CI 生成 Cargo.lock 产物，维护者校验提交后须恢复严格锁定。正式发布始终严格锁定。

开发设计记录见 [docs](docs/)。GLib 安全回移的来源、完整性与审计说明见 [GLib 回移记录](docs/v0.5.0-glib-backport.md)。

发布前检查与剩余依赖风险见 [v0.4.0 验收记录](docs/v0.4.0-release-review.md)。

## 独立测试安装包

独立测试工作流仅上传 Actions Artifacts，Windows/macOS 生成 GUI 安装包，Linux 生成 CLI 压缩包；使用独立测试标识与凭据，不启用正式更新。

### 本地故障诊断

运行记录页支持按状态、具体事件和文本联合筛选，显示匹配条数并一键重置。点击「生成诊断报告」获取可预览的本地 JSON 快照，仅包含白名单状态、时间、计数、开关与事件类型，不含账号、密码、IP、MAC、路径或原始错误；无网络发送。复制失败时可手动复制。报告时间戳仍可能暴露使用时间，分享前自行检查；它不是校园网服务器会话记录。

## 许可证

项目自有源码采用 [MPL-2.0](LICENSE)，适用范围及第三方代码例外见 [LICENSING.md](LICENSING.md)。分发修改后的受许可覆盖文件时须履行 MPL 源码提供及告知义务；第三方依赖保留各自许可证。
