//! Stage 0 确定性万条仿真数据生成器与高效筛选逻辑。

use linuxdo_core::time::{now_unix_secs, now_utc_rfc3339, timestamp_to_rfc3339_utc};

use crate::models::{CategoryDef, PostReply, TopicSummary};

/// 仿真数据集默认话题数量。
pub const MOCK_TOPIC_COUNT: usize = 10_000;

struct CategorySeed {
    id: u32,
    slug: &'static str,
    name: &'static str,
    color_hex: &'static str,
}

const CATEGORY_SEEDS: &[CategorySeed] = &[
    CategorySeed {
        id: 1,
        slug: "develop",
        name: "开发调优",
        color_hex: "#DA7756",
    },
    CategorySeed {
        id: 2,
        slug: "news",
        name: "前沿快讯",
        color_hex: "#2563EB",
    },
    CategorySeed {
        id: 3,
        slug: "gossip",
        name: "搞七捻三",
        color_hex: "#7C3AED",
    },
    CategorySeed {
        id: 4,
        slug: "welfare",
        name: "福利羊毛",
        color_hex: "#16A34A",
    },
    CategorySeed {
        id: 5,
        slug: "resource",
        name: "资源荟萃",
        color_hex: "#0891B2",
    },
    CategorySeed {
        id: 6,
        slug: "docs",
        name: "文档共建",
        color_hex: "#D97706",
    },
    CategorySeed {
        id: 7,
        slug: "feedback",
        name: "运营反馈",
        color_hex: "#DC2626",
    },
    CategorySeed {
        id: 8,
        slug: "trade",
        name: "二手交易",
        color_hex: "#4F46E5",
    },
];

const AUTHORS: &[&str] = &[
    "liansishen",
    "neo_rustacean",
    "linus_fan",
    "cloud_architect",
    "v8_explorer",
    "shuiyuan_dev",
    "k8s_pilot",
    "gpui_craftsman",
    "claude_reader",
    "night_owl",
    "tiny_kernel",
    "prompt_artist",
];

const TITLE_PREFIXES: &[&str] = &[
    "[经验分享]",
    "[深度测评]",
    "[求助排错]",
    "[开源自荐]",
    "[性能优化]",
    "[架构探讨]",
    "[踩坑记录]",
    "[桌面改造]",
];

const TITLE_TOPICS: &[&str] = &[
    "Windows 4K 165Hz 下 GPUI 与 Direct3D 11 渲染帧时间对比实测",
    "Rust 编写原生 Discourse 客户端：为什么放弃 Skia 转译路径",
    "微软拼音输入法在自绘 GPU 界面中的候选框定位坑点总结",
    "Tree-sitter 与 ropey 在万行长帖高亮场景的内存开销剖析",
    "本地部署 Qwen / Claude API 代理网关的并发调度实践",
    "Linux.do 夜间护眼暖色调色板：Warm Charcoal 对比度校准",
    "使用 reqwest + CookieJar 处理 Cloudflare 盾后的会话保活策略",
    "高刷显示器桌面静置 0% GPU 占用的关键原则：彻底消灭空转 Ticker",
    "Win32 WebView2 独立弹窗认证：登录完成即释放进程设计",
    "SQLite WAL 模式存储万条浏览历史与全文检索性能基准测试",
];

const TAG_POOL: &[&str] = &[
    "Rust",
    "GPUI",
    "Windows",
    "4K165Hz",
    "性能优化",
    "前端工程",
    "AI工具",
    "开源项目",
    "Linux.do",
    "中文IME",
];

const RICH_MARKDOWN_SAMPLES: &[&str] = &[
    r#"# Windows 4K @ 165Hz 原生 GPU 渲染实测报告

在 `3840 × 2160 @ 165Hz` 显示器上，单帧预算只有 **`6.06 ms`**。要让社区客户端真正做到「跟手」，必须同时把控 **CPU 排版延迟** 与 **GPU 提交路径**。

## 一、渲染管线差异对比

> 桌面端 UI 不跟手的根因往往不是语言慢，而是每帧需要跨越多层图形抽象（例如 Skia → OpenGL ES → ANGLE → D3D11）。
>
> > 在纯事件驱动架构下：鼠标停住时提交 **0 帧**，GPU 引擎占空比自然回落至 `0.00%`。

| 技术方案 | Windows 图形后端 | 4K 滚屏帧稳定性 | 静置 GPU 占用 | 内存占用 |
| :--- | :--- | :--- | :--- | :--- |
| Flutter Windows | Skia + ANGLE (D3D11) | 良好（偶发缓存驱逐脉冲） | 0% ~ 0.4% | ~180 MB |
| Electron / WebView2 | Chromium DirectComposition | 良好（受 DOM 重排影响） | 0% ~ 1% | ~450 MB |
| **Rust + GPUI** | **原生 Direct3D 11 + HLSL** | **极佳（无 GC / 无转译层）** | **0.00%** | **< 80 MB** |

## 二、核心代码片段示例

### 1. Rust 异步后台解析，绝不阻塞 UI 线程

```rust
use linuxdo_discourse::{filter_topics, generate_mock_dataset};

pub fn load_channel_snapshot(category_id: Option<u32>, query: &str) -> usize {
    let (_categories, topics) = generate_mock_dataset(10_000);
    let matched = filter_topics(&topics, category_id, query);
    matched.len()
}
```

### 2. Python 采集脚本验证 GPU 数据口径

```python
def summarize_gpu_samples(samples: list[float]) -> dict[str, float]:
    idle = [v for v in samples if v < 0.5]
    return {
        "max": max(samples, default=0.0),
        "idle_ratio": len(idle) / max(len(samples), 1),
    }
```

### 3. PowerShell / Bash 构建校验命令

```bash
cargo test --workspace
cargo clippy --workspace --all-targets
cargo build --release -p linuxdo-desktop
```

## 三、阶段 0 验证清单

1. **虚拟列表滚动**：在 10,000 条中文/中英混排卡片间高速拖动滚动条，观察掉帧与跟手表现。
2. **中文输入法（CJK IME）**：
   - 在顶部搜索框键入拼音（例如 `开发`、`性能`、`Rust`），检查候选窗位置；
   - 在下方多行回帖框连续输入长段落并换行，测试组合字符上屏稳定性。
3. **静置零消耗**：手离开鼠标与键盘 10 秒后，通过任务管理器或 `monitor_gpu.ps1` 核查 GPU 归零。"#,
    r##"# Discourse 富文本引擎与虚拟楼层设计笔记

处理上百楼的图文混排长帖时，传统 WebView 会一次性挂载大量 DOM 节点，而自研原生渲染管线可以通过 **结构化 AST + 按需测量** 控制每一帧的成本。

## 重点特性拆解

- **跨段落划词选区**：直接复用 `TextView::selectable(true)` 与全局选区管理。
- **Tree-sitter 代码高亮**：支持 `rust`、`python`、`javascript`、`bash`、`json` 等常见语言即时着色。
- **统一时间口径**：所有 UTC 字符串进入模型层前统一按本地时区换算。

> 引用规范提醒：当回复某位佬友时，点击「模拟发送回复」即可在下方实时追加新楼层，用于验证长帖流式追加重排表现。

```javascript
// Discourse MessageBus 增量消息结构示例
const payload = {
  channel: "/notification/12345",
  message_id: 98,
  data: { unread_notifications: 3, unread_high_priority: 1 },
};
console.log(JSON.stringify(payload, null, 2));
```

```json
{
  "theme": "claude-parchment",
  "surface": "#F3EFEA",
  "accent": "#DA7756",
  "target_refresh_hz": 165
}
```"##,
    r#"# Linux.do 桌面客户端键盘流操作构想

在 4K 大屏上频繁移动鼠标跨半个屏幕点按钮很累，Stage 4 会引入完整的键盘快捷键驱动：

1. `Ctrl + K`：全局命令面板与全站话题搜索
2. `J / K`：话题列表或帖子楼层上下跳转
3. `R`：直接聚焦到底部回复编辑器（自动唤醒中文 IME）
4. `Esc`：快速关闭当前浮层或返回上一级

> **提示**：Stage 0 目前聚焦底层渲染与中文 IME 验证，欢迎在底部多行框里敲一段中文然后点击「模拟发送回复」，观察右侧详情滚动区域和 Markdown 渲染效果。"#,
];

/// 生成确定性的万条仿真数据，供 Stage 0 渲染压力与输入测试使用。
pub fn generate_mock_dataset(count: usize) -> (Vec<CategoryDef>, Vec<TopicSummary>) {
    let base_unix_secs = now_unix_secs();
    let now_rfc3339 = now_utc_rfc3339();
    let mut category_counts = vec![0usize; CATEGORY_SEEDS.len()];
    let mut topics = Vec::with_capacity(count);

    for i in 0..count {
        let cat_idx = i % CATEGORY_SEEDS.len();
        category_counts[cat_idx] += 1;
        let cat = &CATEGORY_SEEDS[cat_idx];

        let prefix = TITLE_PREFIXES[i % TITLE_PREFIXES.len()];
        let core_title = TITLE_TOPICS[(i / TITLE_PREFIXES.len()) % TITLE_TOPICS.len()];
        let author = AUTHORS[(i * 7 + cat_idx) % AUTHORS.len()];
        let topic_id = 3_300_000_u64 + (count - i) as u64;
        let pinned = i < 3;
        let unread = i % 3 == 0;
        let replies_count = ((i * 13 + 5) % 240) as u32;
        let views_count = replies_count * 38 + ((i * 29) % 500) as u32 + 120;

        let minutes_ago = (i as i64) * 7 + 1;
        let last_posted_at_utc = timestamp_to_rfc3339_utc(base_unix_secs - minutes_ago * 60);

        let tag_a = TAG_POOL[i % TAG_POOL.len()].to_string();
        let tag_b = TAG_POOL[(i + 3) % TAG_POOL.len()].to_string();
        let tags = if tag_a == tag_b {
            vec![tag_a]
        } else {
            vec![tag_a, tag_b]
        };

        let sample_md = RICH_MARKDOWN_SAMPLES[i % RICH_MARKDOWN_SAMPLES.len()];
        let title = format!("#{topic_id} {prefix} {core_title}");
        let excerpt = format!(
            "{} · {} 分享关于「{}」的实战记录与指标对比，含完整配置与代码片段。",
            cat.name, author, core_title
        );
        let markdown_body = format!(
            "{sample_md}\n\n---\n\n- **话题编号**：`#{topic_id}`\n- **所属频道**：{}\n- **发起佬友**：`@{author}`\n",
            cat.name
        );

        let initial_replies = vec![
            PostReply {
                id: topic_id * 10 + 1,
                floor: 2,
                author: AUTHORS[(i + 2) % AUTHORS.len()].to_string(),
                created_at_utc: timestamp_to_rfc3339_utc(
                    base_unix_secs - (minutes_ago.max(2) - 1) * 60,
                ),
                markdown_body: format!(
                    "感谢 `@{author}` 佬友的实测数据！我在 Windows 11 + 4K 屏下最关心两个指标：\n\n1. **滚轮跟手度**是否完全消除卡顿；\n2. **微软拼音候选框**会不会漂移到左上角。"
                ),
            },
            PostReply {
                id: topic_id * 10 + 2,
                floor: 3,
                author: AUTHORS[(i + 5) % AUTHORS.len()].to_string(),
                created_at_utc: now_rfc3339.clone(),
                markdown_body: "> 建议直接用 `cargo build --release` 后在主桌面跑一轮 `monitor_gpu.ps1`。\n\n如果静置稳定 `0.00%` 且手写输入顺畅，基本就可以进入 **Stage 1 网络与 WebView2 登录** 了。"
                    .to_string(),
            },
        ];

        topics.push(TopicSummary {
            id: topic_id,
            title,
            category_id: cat.id,
            tags,
            author: author.to_string(),
            replies_count,
            views_count,
            unread,
            pinned,
            last_posted_at_utc,
            excerpt,
            markdown_body,
            initial_replies,
        });
    }

    let categories = CATEGORY_SEEDS
        .iter()
        .enumerate()
        .map(|(idx, seed)| CategoryDef {
            id: seed.id,
            slug: seed.slug.to_string(),
            name: seed.name.to_string(),
            color_hex: seed.color_hex.to_string(),
            topic_count: category_counts[idx],
        })
        .collect();

    (categories, topics)
}

/// 按分类与关键词筛选话题，返回匹配话题在原列表中的下标集合。
pub fn filter_topics(
    topics: &[TopicSummary],
    category_id: Option<u32>,
    keyword: &str,
) -> Vec<usize> {
    let needle = keyword.trim().to_lowercase();
    topics
        .iter()
        .enumerate()
        .filter(|(_, topic)| {
            if let Some(cid) = category_id
                && topic.category_id != cid
            {
                return false;
            }
            if needle.is_empty() {
                return true;
            }
            topic.title.to_lowercase().contains(&needle)
                || topic.author.to_lowercase().contains(&needle)
                || topic.excerpt.to_lowercase().contains(&needle)
                || topic
                    .tags
                    .iter()
                    .any(|tag| tag.to_lowercase().contains(&needle))
        })
        .map(|(idx, _)| idx)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_exact_ten_thousand_topics() {
        let (categories, topics) = generate_mock_dataset(MOCK_TOPIC_COUNT);
        assert_eq!(categories.len(), 8);
        assert_eq!(topics.len(), MOCK_TOPIC_COUNT);
        let sum: usize = categories.iter().map(|c| c.topic_count).sum();
        assert_eq!(sum, MOCK_TOPIC_COUNT);
    }

    #[test]
    fn filters_by_category_and_keyword() {
        let (_categories, topics) = generate_mock_dataset(200);
        let dev_only = filter_topics(&topics, Some(1), "");
        assert_eq!(dev_only.len(), 25);
        assert!(dev_only.iter().all(|&i| topics[i].category_id == 1));

        let ime_hits = filter_topics(&topics, None, "拼音");
        assert!(!ime_hits.is_empty());

        let author_hits = filter_topics(&topics, None, "liansishen");
        assert!(!author_hits.is_empty());
    }
}
