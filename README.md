# TYUT Keepalive

太原理工大学校园网自动认证与保活工具，采用原生 Rust CLI 后台与 Tauri 2 GUI 客户端。官方仓库：[NoRegret-L/tyut-keepalive](https://github.com/NoRegret-L/tyut-keepalive)。

> CLI-first 正式版本以 Releases 页面为准。Windows/macOS 提供 GUI 与独立 CLI；Linux 仅提供 CLI。

## 安装与使用

从官方 [Releases](https://github.com/NoRegret-L/tyut-keepalive/releases) 下载实际已发布的对应平台安装包。旧版发布资产的名称可能不同，不要把开发分支当成已发布安装包。

### Windows（Scoop，默认方式）

首次安装可先安装官方 Scoop，再安装应用：

```powershell
scoop install https://github.com/NoRegret-L/tyut-keepalive/releases/latest/download/tyut-keepalive.json
```

应用内更新通过官方签名 Scoop 清单执行，仅更新 `tyut-keepalive`，不会批量更新其他 Scoop 软件。若当前用户尚未安装 Scoop，更新辅助进程会通过官方安装脚本安装并配置 Scoop。更新会保留账号、系统凭据库、应用数据目录和后台自启设置；新版本通过后台健康检查后才会完成切换。

| 平台 | 计划提供的安装包 | 注意事项 |
| --- | --- | --- |
| Windows x64 | Scoop（GUI + Rust CLI）；独立 CLI ZIP | 应用内更新仅更新本应用；需要 WebView2 |
| macOS Universal（Intel / Apple Silicon） | DMG（内置 CLI）或独立 CLI tar.gz | 拖入应用程序目录；实际兼容性和系统签名仍需验证 |
| Linux x64 | CLI tar.gz | Ubuntu 20.04 / GLIBC 2.31 为 CI 基线；不需要 WebView |

1. 打开应用，在连接设置中输入校园网账号和密码，保存凭据。
2. 概览页查看实时状态、最近检测和认证时间、观测中断及在线时长。
3. 设置页可切换浅色、深色及系统主题，开启自启和系统通知（通知默认关闭）。
4. 关闭窗口会隐藏至托盘；无托盘时降级为最小化。彻底退出才结束后台服务，自启需单独关闭。
5. 暂停保活不会注销当前网络，且仅对本次运行有效；唤醒和网络变化不会自动解除暂停。密码被拒绝后自动重试停止。

### 独立 CLI
```sh
tyut-keepalive-cli setup
tyut-keepalive-cli start
tyut-keepalive-cli status --json
tyut-keepalive-cli pause
tyut-keepalive-cli resume
tyut-keepalive-cli dns list
tyut-keepalive-cli autostart enable
tyut-keepalive-cli stop
```
Linux 默认使用应用私有持久化凭据文件，不依赖 Secret Service 或桌面会话解锁。不要 sudo 运行。升级后若账号未配置，直接运行 `tyut-keepalive-cli setup` 一次即可，不需要解锁旧密钥库。升级前退出旧 GUI；旧版 Linux DEB/AppImage 自启需手动关闭。独立 CLI 与 GUI 共用用户数据、服务及凭据，不要并行运行旧版独立后台。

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
