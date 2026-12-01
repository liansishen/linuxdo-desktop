# Linux.do Desktop (Rust + GPUI)

面向 Windows 高分高刷桌面（4K @ 165Hz）的原生 GPU 渲染 Linux.do 客户端。

## Workspace 结构

- `crates/core` (`linuxdo-core`)：应用目录、Windows 凭据管理器会话持久化、`discourse://` 协议注册与单实例深链转发、`ShellExecuteW` 安全外链、日志与统一 UTC→本地时间（含发帖年龄分桶）处理
- `crates/discourse` (`linuxdo-discourse`)：真实 Discourse REST API 客户端（含 `/session/otp/{otp}` 兑换、临时 Key 吊销）、Cloudflare 挑战识别、共享 `CookieStore` 与容错数据模型
- `crates/auth-webview` (`linuxdo-auth-webview`)：系统默认浏览器 OAuth（User API Key + RSA-2048）协议引擎，以及按需拉起的 Win32 STA WebView2 登录/过盾弹窗（支持 `NewWindowRequested` 承接，完成即销毁）
- `crates/richtext` (`linuxdo-richtext`)：Discourse `cooked` HTML 清洗、相对 URL 绝对化与站内 `/t/...` 链接解析
- `crates/media` (`linuxdo-media`)：异步图片下载与缓存抽象（后续阶段持续扩展磁盘缓存）
- `crates/app` (`linuxdo-desktop`)：GPUI + `gpui-kit` 对齐 CFluxDo 桌面骨架的原生客户端（极简顶栏 + 可折叠窄图标 `NavigationRail` + 紧凑话题卡片 + 800px 居中阅读列与右侧常驻 `TopicReadingRail`）

## 已实现核心能力（Stage 1.5：布局对齐 + 浏览器 OAuth）

1. **真实 Discourse REST 网络层与会话持久化**：通过共享后台 Tokio 运行时与 `oneshot` 异步桥接通信，Windows Credential Manager 加密持久核心凭据，主线程零阻塞。
2. **系统默认浏览器 OAuth 一键授权 + WebView2 兜底**：
   - 支持注册当前用户 `discourse://` 协议与本地单实例深链转发，在 Chrome / Edge 等常用浏览器直接完成授权（复用已有登录态或 Google / GitHub / Passkey）并 RSA 解密兑换 `_t` 会话，临时 API Key 用完即焚；
   - 按需弹窗式原生 WebView2（支持过 `/challenge` CF 盾与弹窗内 OAuth 跳转），退出即销毁进程，平时零常驻 GPU/内存开销。
3. **对齐 CFluxDo 桌面布局与阅读体验**：
   - 默认 `72px` 窄图标 `NavigationRail`（支持切换 `180px` 图文栏），顶部极简标题栏，中部常用分类直达，全部分类与热门标签收进按需侧滑抽屉；
   - 中栏紧凑独立圆角话题卡片（无摘要、两行完整标题、未读数字/圆点标，以及对齐 fork 的发帖时间分桶着色 + 最后回复相对时间）；
   - 右栏正文按 `800px` 居中限宽排版，宽屏右侧常驻可折叠 `TopicReadingRail`（楼层进度轨与快捷阅读操作），轻量 Toast 浮层提示。
4. **GPUI 图片代理与图文混排**：通过注入自定义 `HttpClient` 自动携带站点 Cookie 加载内联图片与头像，支持站内 `/t/...` 原生切帖、每批 20 楼增量拉取与静默 `timings` 上报。

## 构建与运行

项目已通过 `rust-toolchain.toml` 锁定使用 Rust 稳定版 **`1.100.1`**（不影响系统默认工具链）。

```powershell
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo build --release -p linuxdo-desktop
```

Release 可执行文件位于：`target/release/linuxdo-desktop.exe`。
