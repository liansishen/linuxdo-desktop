# Linux.do Desktop (Rust + GPUI)

[![CI](https://github.com/liansishen/linuxdo-desktop/actions/workflows/ci.yml/badge.svg)](https://github.com/liansishen/linuxdo-desktop/actions/workflows/ci.yml)
[![Release](https://github.com/liansishen/linuxdo-desktop/actions/workflows/release.yml/badge.svg)](https://github.com/liansishen/linuxdo-desktop/actions/workflows/release.yml)
[![License](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)

面向 Windows 桌面的原生 GPU 渲染（Rust + GPUI）社区客户端，同时支持 **LINUX DO** 与 **IDC Flare** 双站点，集成真 ECH 反 SNI 阻断网关、纯本地 DoH 与 Cloudflare 边缘优选、多账号存储隔离及社区生态工具。

最新变更请参阅 [更新日志 (CHANGELOG.md)](CHANGELOG.md)。

## 核心功能特性

1. **原生 GPU 渲染三栏工作区**
   - 基于 GPUI 与 `gpui-kit` 构建，适配高分高刷显示器（如 4K @ 165Hz），支持极简顶栏、可折叠导航轨（72px 窄图标 / 180px 图文模式）、多标签页管理、系统托盘驻留及 15 项可录制全局快捷键。
   - 居中限宽阅读列、专注阅读模式、树形嵌套楼层、右栏目录与楼层进度轨、盘古之白自动排版、代码块一键复制、Mermaid / KaTeX 安全视图及增强原图灯箱。
   - 完整发帖与回复 Markdown 编辑器（支持草稿账本与自动补全）、点赞 / 表情回应 / Boost / 投票 / 收藏、全文搜索以及关键词 / 用户屏蔽过滤。

2. **双站点与完整社区生态**
   - 原生支持 **LINUX DO** (`linux.do`) 与 **IDC Flare** (`idcflare.com`) 无重启切换。
   - 接入 `MessageBus` 实时通信、高优通知中心、Windows 原生 Toast 通知弹窗与 Discourse Chat 实时频道/楼中楼。
   - 内置 **Linux.do 生态中心**（信任等级进度、LDC 积分与流水、CDK 项目领取、LD 士多商品瀑布流与隔离 OAuth 会话）及 **多模型 AI 助手**（帖子摘要、文本润色与翻译）。

3. **内嵌 DoH、本地真 ECH 网关与 Cloudflare 边缘优选**
   - 支持 **关闭** / **仅 DoH** / **DoH + ECH 网关** 三档热切换，内置 7 家常用公共 DoH 服务器与自定义 DoH 管理（支持 RFC 7830 EDNS(0) Padding、Bootstrap IP、单点/全部测速、IPv4/IPv6 偏好及 DNS/ECH 缓存诊断）。
   - 开启本地网关后基于 `rustls 0.23 + aws-lc-rs` 对命中域名启用 Encrypted ClientHello（支持 Cloudflare 公共 ECH 入口策略 `cloudflare-ech.com`），并向 WebView2 注入 `--ignore-certificate-errors-spki-list` 应用内信任（不向系统根证书库安装证书）。
   - 纯本地 Cloudflare 边缘节点竞速优选与自定义节点支持（无任何第三方私有后端依赖），开启 HTTP/SOCKS5 自定义代理时自动让路以免流量回环。

4. **多实例隔离、防风控与自动过盾**
   - 多账号与双站点凭据通过 Windows Credential Manager 隔离存储，配备写租约与只读降级保护，支持静默 / 手动 WebView2 过盾及浏览器指纹与动态 Client Hints 对齐。
   - 支持双栏可搜索设置中心、4 档请求限流预设、热生效分级日志（`Error` / `Warn` / `Info` / `Debug` / `Trace`，默认 `Info`）以及 GitHub Releases 自动更新与流式下载。

## Workspace 架构

- `crates/core` (`linuxdo-core`)：应用路径、设置持久化、Windows 凭据与租约存储、日志级别控制、`discourse://` / `linuxdo-desktop://` 单实例深链转发与更新器。
- `crates/doh-gateway` (`linuxdo-doh-gateway`)：纯内嵌 RFC 8484 DoH 解析器、纯本地 Cloudflare 节点优选、`aws-lc-rs` 真 ECH 拨号、每设备 CA 与回环 CONNECT/MITM 网关。
- `crates/discourse` (`linuxdo-discourse`)：Discourse REST API 客户端、请求优先级调度器、Cookie 存储、MessageBus 与生态/AI 接口。
- `crates/auth-webview` (`linuxdo-auth-webview`)：浏览器 OAuth 回调引擎及按需拉起/销毁的 Win32 STA WebView2 会话。
- `crates/richtext` (`linuxdo-richtext`)：Discourse `cooked` HTML 清洗、盘古之白排版、内部话题解析与富文本分块渲染。
- `crates/media` (`linuxdo-media`)：基于内存 + 磁盘 LRU 的跨隔离站点媒体缓存与并发防重入管理。
- `crates/app` (`linuxdo-desktop`)：GPUI 主桌面端入口、工作区状态机、设置中心及全部业务视图。

## 安装与下载

前往 [GitHub Releases](https://github.com/liansishen/linuxdo-desktop/releases) 下载对应版本的 Windows x64 构建产物：

- **安装版（推荐）**：`linuxdo-desktop-v<版本号>-windows-x64-setup.exe`（支持当前用户无管理员权限安装、可选桌面快捷方式与深链注册）。
- **便携版**：`linuxdo-desktop-v<版本号>-windows-x64-portable.zip`（解压至可写目录即可运行 `linuxdo-desktop.exe`）。
- 可配合同目录的 `SHA256SUMS.txt` 校验文件完整性。

## 从源码构建（Windows x64）

1. 安装 [Rustup](https://rustup.rs/)（仓库已通过 `rust-toolchain.toml` 锁定稳定版 **`1.100.1`**，含 `clippy` 与 `rustfmt`）。
2. 安装 Visual Studio 2022（含「使用 C++ 的桌面开发」工作负载、Windows SDK、CMake 与 Ninja），以及 **NASM**（用于编译 `aws-lc-sys`）。
3. 若需打包 `.exe` 安装程序，可安装 **Inno Setup 6**。
4. 在仓库根目录执行校验与构建：

```powershell
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --no-fail-fast
cargo build --release -p linuxdo-desktop
# 或一键生成便携版 zip、安装程序及 SHA256 校验清单（输出至 dist/）：
.\scripts\package-windows.ps1
```

## CI 与自动发布流水线

- **持续集成（`.github/workflows/ci.yml`）**：推送到 `main` 或发起 Pull Request 时自动在 `windows-latest` 执行 `clippy`、全工作区单元测试和 `release` 二进制编译。
- **自动发布（`.github/workflows/release.yml`）**：推送 `v*` 标签或手动触发时自动完成编译与 Windows 打包，调用 `scripts/extract-release-notes.ps1` 从 `CHANGELOG.md` 提取对应版本的中文更新日志并附带 `SHA256SUMS.txt` 发布至 GitHub Releases。

## 开源许可

本项目采用 [Apache License 2.0](LICENSE) 开源。
