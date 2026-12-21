# 更新日志

所有值得注意的功能迭代、问题修复与构建变更均记录在本文件中。

格式基于 [Keep a Changelog](https://keepachangelog.com/zh-CN/1.0.0/)，版本号遵循 [语义化版本 (SemVer)](https://semver.org/lang/zh-CN/)。

## [0.9.3] - 2026-12-22

### 核心亮点

`Linux.do Desktop v0.9.3` 新增多格式话题导出中心（Markdown / 自包含离线 HTML / 纯 Rust 原生 PDF）与导出历史、Markdown 导出 CDN 直链还原与 BBCode 规范化，并修复已打开帖子在遇到 Cloudflare 门禁挑战或页面切换后不更新已读楼层数的问题。

### 新增功能（Added）

- **多格式话题导出中心（Markdown / HTML / 纯 Rust 原生 PDF）与导出历史**
  - 支持「仅主帖 / 仅楼主 / 已加载 / 全部楼层」4 种导出范围、可选 YAML Frontmatter、HTML 亮暗自适应与离线图片 Base64 内嵌、单楼一键复制为 Markdown，以及最多 50 条本地导出历史管理与格式筛选。
  - Markdown 导出与单楼复制自动将 Discourse `upload://` 图片短链还原为无 Cloudflare 拦截的真实 CDN 直链，缺失原始 `raw` 时自动由 HTML 结构化无截断转换。
  - 基于 `cosmic-text` + `krilla` 实现零 WebView2 依赖的纯 Rust 原生 PDF 导出，支持 A4 自动分页、系统 CJK / 等宽字体子集嵌入、代码块与跨页表格重绘表头、可选离线原图嵌入、可点击原文链接与页脚页码；同步修复导出浮层三列格式卡片宽度与裁剪布局问题。
- **Markdown 导出 Discourse BBCode 规范化**
  - 在严格保护围栏代码块（`` ``` `` / `~~~`）、行内代码与行尾硬换行的前提下，将 `[details="..."]`、`[quote="..."]`、`[spoiler]`、`[center]` / `[left]` / `[right]` / `[wrap=...]` 转换为标准 Markdown / HTML 语法并清理空标签残渣。

### 稳定性与阅读体验修复（Fixed）

- **修复已打开帖子不更新已读楼层数与阅读上报撞盾问题**
  - 修复 `POST /topics/timings` 触发 Cloudflare 403 门禁挑战时被静默忽略且被 1 秒轮询误解冻导致后台持续撞盾的问题，改为按 `credential_epoch` 独立冻结并归一化 `/challenge` 入口接入统一自动/手动过盾流程，过盾成功后自动清零恢复并在 2 秒内补报未确认楼层。
  - 修复从设置 / 个人中心 / 发布新帖 / LD 士多等非话题页切回已打开帖子时漏重启阅读追踪器的问题。

### 安装与升级说明

- **安装版（推荐）**：下载并运行 `linuxdo-desktop-v0.9.3-windows-x64-setup.exe`，支持非管理员用户当前目录安装、可选桌面快捷方式及深链协议注册。
- **便携版**：下载 `linuxdo-desktop-v0.9.3-windows-x64-portable.zip`，解压至任意可写目录后直接运行 `linuxdo-desktop.exe`。
- **校验完整性**：可通过同目录发布的 `SHA256SUMS.txt` 核验压缩包与安装包的 SHA-256 哈希值。

## [0.9.2] - 2026-12-19

### 核心亮点

`Linux.do Desktop v0.9.2` 带来重构后的多模式全功能发帖 / 回复 / 私信编辑器、可自定义左侧导航轨与快捷面板、磁盘媒体缓存无阻塞读写加速，以及针对超长/超大图片防爆显存崩溃、S3 直传上传与限流恢复稳定性的全面加固。

### 新增功能（Added）

- **全新多模式编辑器与完整创作工作流**
  - 新建话题改在独立单例工作区标签页中打开，支持可搜索分类选择器、分类模板自动预填、实时标签搜索与多选验证、私信（PM）撰写模式、扩展发帖选项、实时预览及快捷关闭保护。
- **本地 + 服务端草稿管理与 `@` 提及自动补全**
  - 在本地状态引入 `LocalDraftEntry` 草稿账本并与服务端草稿生命周期对齐；支持按当前话题范围补全 `@` 提及用户。
- **多任务附件 / 图片上传与审核 / 修订生态**
  - 新增多任务上传管理与编辑 / 删除 / 回复同步；帖子详情新增话题状态徽章、回复门控、帖子状态与待审核帖子（Pending Posts）区域；支持编辑历史元数据 Diff 对比视图及个人资料 / 浮层入口扩展。
- **可自定义左侧导航轨与快捷面板**
  - 支持自定义左侧导航轨快捷入口与标签徽章元数据，新增一键收藏夹 / 稍后阅读快捷面板。

### 性能与体验优化（Changed & Performance）

- **媒体磁盘缓存读写解耦与头像加载提速**
  - 将 `DiskMediaCache` 全局粗锁拆分为独立读写锁与两阶段非阻塞淘汰（缓存读取不再被淘汰扫描阻塞），内存媒体缓存默认上限提升至 `64 MiB`，自动清理旧版 `.bin` / `.meta` 遗留缓存并移除 UI 线程同步统计阻塞；独立 CDN 媒体滑动窗口上限由每 3 秒 `24` 次扩宽至 `48` 次。

### 稳定性与安全加固（Fixed & Hardened）

- **超长 / 超大图片防爆显存崩溃三道防线**
  - 在 GPUI HTTP 代理出口对单边 `> 8192 px` 或总像素 `> 16.77M` 的栅格图自动后台等比降采样（磁盘缓存仍保留完整原图供另存 / 复制），主动拦截超限像素炸弹文件头；加固灯箱旋转预览尺寸保护；在 `LruImageCache` 加装 `12,288 px` GPU 图集物理安全闸门，根治 DirectX 11 `DirectXAtlas` 每帧显存泄漏引发的 Device Lost 崩溃。
- **S3 直传上传与错误反馈修复**
  - 对齐直传 S3 Multipart 上传流程，在 pre-complete 403 场景自动回退传统上传并修正上传错误提示。
- **请求头净化、限流恢复与细节修复**
  - 剥离 API 请求中的浏览器默认导航头并加固启动阶段 429 恢复；优化静默通知拉取时序与无基线 Toast 提醒定位；修复代码围栏闭合切片在尾随换行与 UTF-8 缩进下的越界问题；加固编辑器标签验证与本地状态持久化。

### 安装与升级说明

- **安装版（推荐）**：下载并运行 `linuxdo-desktop-v0.9.2-windows-x64-setup.exe`，支持非管理员用户当前目录安装、可选桌面快捷方式及深链协议注册。
- **便携版**：下载 `linuxdo-desktop-v0.9.2-windows-x64-portable.zip`，解压至任意可写目录后直接运行 `linuxdo-desktop.exe`。
- **校验完整性**：可通过同目录发布的 `SHA256SUMS.txt` 核验压缩包与安装包的 SHA-256 哈希值。

## [0.9.1] - 2026-12-06

### 核心亮点

`Linux.do Desktop v0.9.1` 聚焦列表未读增量追踪、帖子代码块阅读体验、全站点（含独立 CDN 域与无独立 CDN 的 IDC Flare 同源站）头像高并发加载与磁盘缓存优化、最新浏览器 TLS 指纹对齐，以及启动过盾恢复和后台实时推送稳定性修复。

### 新增功能（Added）

- **帖子列表实时未读增量追踪与 `ScreenTrack` 计时对齐**
  - 已读帖子在帖子列表页实时计算并展示新增未读楼层数（与 `topic-list-tracking` 实时对账），贴合实际网页端未读提示行为。
  - 按 Discourse `ScreenTrack` 机制对齐阅读计时上报循环与列表渐暗展示逻辑，阅读完最新楼层后自动同步清零与写回状态。
- **帖子代码块高度上限与展开切换**
  - 帖子详情中的代码块默认限制最大高度为 `400px` 并支持块内滚动，超长代码块提供一键「展开完整代码 / 收起代码块」切换，避免超长代码撑爆阅读视口。

### 性能与网络优化（Changed & Performance）

- **独立 CDN 媒体高吞吐分流与头像优先**
  - 为权威独立 CDN 媒体主机分配独立高吞吐限流桶（8 并发 / 每 3 秒 24 次）、优先队列调度与复用 `http_cdn` 连接池，不抢占主站 API 限流配额。
- **无独立 CDN 站点同源公开头像专项加速（IDC Flare 等）**
  - 新增同源公开头像独立限流桶 `MainAvatar`（8 并发 / 每 3 秒 24 次），既不与主站 API 争抢槽位，又与主站过盾和 429 冷却及恢复期严格双向联动。
  - 解除 `http_adapter` 外层同源 2 并发闸门对公开头像的阻塞（受保护与普通直连上传图维持安全上限），并复用零 Cookie 仓连接池配合只读 Cookie 注入实现 HTTP/2 多路复用。
  - 安全开放同源公开头像 `pub:v1:` 公共磁盘缓存读写（严格校验 `200` + 无 `private` / `no-store` / `Set-Cookie` + 排除受保护上传及安全重定向路径）。
- **升级底层网络引擎与浏览器指纹映射**
  - 升级 `wreq` 至 `0.16.1` 主线版本，并将 `Edge 150+` 映射至 `Chrome 157` TLS / Client Hints 指纹配置。

### 稳定性修复（Fixed）

- **统一启动期 Cloudflare 恢复与后台轮询门控**：启动阶段统一通过首页预加载快照执行 Cloudflare 恢复，并对后台积分 / LDC 等静默轮询加装过盾与恢复期门控。
- **修复后台帖子列表实时游标丢失问题**：后台驻留期间保留帖子列表 `MessageBus` 频道游标并过滤过期更新事件，确保恢复前台后不错漏最新话题增量。

### 安装与升级说明

- **安装版（推荐）**：下载并运行 `linuxdo-desktop-v0.9.1-windows-x64-setup.exe`，支持非管理员用户当前目录安装、可选桌面快捷方式及深链协议注册。
- **便携版**：下载 `linuxdo-desktop-v0.9.1-windows-x64-portable.zip`，解压至任意可写目录后直接运行 `linuxdo-desktop.exe`。
- **校验完整性**：可通过同目录发布的 `SHA256SUMS.txt` 核验压缩包与安装包的 SHA-256 哈希值。

## [0.9.0] - 2026-12-05

### 核心亮点

`Linux.do Desktop v0.9.0` 是首个面向 Windows 桌面端的功能完备准正式版里程碑，基于 Rust + GPUI 原生 GPU 渲染引擎构建，在完整支持 **LINUX DO** 与 **IDC Flare** 双站点、社区生态工具与高并发会话隔离的基础上，内建 **DoH 加密解析 + 本地真 ECH 网关 + 纯本地 Cloudflare 边缘优选**，大幅提升高风控与复杂网络环境下的可用性与阅读体验。

### 新增功能（Added）

- **原生 GPUI 三栏工作区与多标签阅读体验**
  - 可折叠左侧导航栏（72px 窄图标栏 / 180px 图文栏）、多标签页管理（固定、关闭、历史回退/前进）、系统托盘最小化驻留与 15 项可录制全局快捷键。
  - 居中限宽阅读视图（支持专注阅读模式、树形嵌套楼层视图、右栏常驻阅读进度轨 / 目录）、盘古之白中英文自动排版、代码块一键复制、Mermaid / KaTeX 安全渲染、WebView2 HTML 预览器与增强原图灯箱。
  - Markdown 发帖 / 回复编辑器（含草稿账本与表情/用户/话题自动补全）、点赞 / 表情回应 / Boost / 投票 / 书签收藏、全文高级搜索、分类与屏蔽词/黑名单过滤。
- **实时通讯、通知中心与多账号 / 双站点切换**
  - 接入 Discourse `MessageBus` 实时通道，支持通知中心（高优提醒、未读角标同步与 Windows 原生通知弹窗）及完整 Discourse Chat（频道浏览、消息发送、楼中楼线程与搜索）。
  - 原生支持 **LINUX DO** 与 **IDC Flare** 站点无重启切换（显示对应站点 Favicon）以及多账号无缝切换、账号中心、私信对话、徽章与活跃度热力图统计。
- **Linux.do 生态中心与 AI 助手**
  - 集成信任等级进度查询、LDC 积分看板与流水、CDK 分发项目查询与领取、LD 士多商品瀑布流与隔离 OAuth 授权会话。
  - 内置多模型 AI 助手浮层与编辑器辅助（帖子总结、内容润色、翻译、自定义 Base URL / 系统提示词与凭据安全存储）。
- **纯内嵌 DoH、进程内真 ECH 网关与本地 Cloudflare 优选**
  - 支持 **关闭** / **仅 DoH 加密解析** / **DoH + ECH 加速网关** 三档热切换，内置 DNSPod、腾讯、阿里、360、Cloudflare、Quad9、Google 7 家预设 DoH 与自定义 DoH 服务器管理。
  - 集成 RFC 7830 EDNS(0) Padding、Bootstrap IP 防 DNS 死锁、DoH 延迟测速、IPv4/IPv6 地址族偏好与本地 DNS/ECH 缓存可视化观测、强制刷新及清空控制。
  - 开启本地 ECH 网关时基于 `rustls 0.23 + aws-lc-rs` 对命中域名协商真实 Encrypted ClientHello（反 SNI 阻断）并支持 Cloudflare 公共 ECH 入口策略（`cloudflare-ech.com`）；对 WebView2 仅通过启动参数 `--ignore-certificate-errors-spki-list` 进行应用内 SPKI 信任（零系统根证书库修改，只读降级态 CA 零落盘）。
  - 纯本地 Cloudflare 边缘节点竞速优选与自定义节点支持（最多 8 个），支持与用户自定义 HTTP/SOCKS5 代理自动让路与恢复联动。
- **可搜索设置中心、分级日志与自动更新**
  - 双栏可搜索设置中心与 JSON 配置导入/导出备份、限流并发预设（省心 / 均衡 / 极速 / 自定义滑动窗口）。
  - 支持日志级别热切换（`Error` / `Warn` / `Info` / `Debug` / `Trace`，默认 `Info`）与设置页实时日志预览。
  - 接入 GitHub Releases 自动检查更新与镜像加速前缀支持，提供流式下载管理器与 Windows 安装包 / 便携版构建流水线。

### 稳定性、并发与风控加固（Fixed & Hardened）

- **多实例与多账号隔离**：经过多轮并发加固（Round 1 – Round 7），实现 Windows 凭据管理器按站点隔离存储、独占写租约与只读降级门控、写操作不确定态对账、MessageBus 上下文与 epoch 防串音，以及深链 `discourse://` / `linuxdo-desktop://` 单实例与退出交接协议。
- **Cloudflare 429 与风控治理**：严格对齐浏览器 TLS/HTTP 指纹与动态 `Client Hints`、区分 CF 速率质询与常规 429 冷却窗口、媒体 CDN 无 Cookie 分流降低请求频率，并修复无独立 CDN 站点下的嵌套限流调度器死锁问题。
- **WebView2 过盾与生态稳定性**：支持静默后台自动过盾与手动过盾（含子域重定向与断路器冷却），修复外链重入、静态图片预览及只读模式保护。

### 安装与升级说明

- **安装版（推荐）**：下载并运行 `linuxdo-desktop-v0.9.0-windows-x64-setup.exe`，支持非管理员用户当前目录安装、可选桌面快捷方式及深链协议注册。
- **便携版**：下载 `linuxdo-desktop-v0.9.0-windows-x64-portable.zip`，解压至任意可写目录后直接运行 `linuxdo-desktop.exe`。
- **校验完整性**：可通过同目录发布的 `SHA256SUMS.txt` 核验压缩包与安装包的 SHA-256 哈希值。

[0.9.3]: https://github.com/liansishen/linuxdo-desktop/releases/tag/v0.9.3
[0.9.2]: https://github.com/liansishen/linuxdo-desktop/releases/tag/v0.9.2
[0.9.1]: https://github.com/liansishen/linuxdo-desktop/releases/tag/v0.9.1
[0.9.0]: https://github.com/liansishen/linuxdo-desktop/releases/tag/v0.9.0
