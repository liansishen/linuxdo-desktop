//! 编辑器行内自动补全：支持 `@用户/群组`、`#分类/标签`、`:emoji:` 触发检测、同话题本地提及合并、内置表情词典与光标定位。

use std::collections::HashMap;

use gpui_kit::component::input::Position;
use linuxdo_discourse::{TopicParticipant, TopicPost};

use crate::workspace::RenderedPost;

/// 编辑器自动补全触发类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AutocompleteKind {
    Mention,
    Hashtag,
    Emoji,
}

/// 从光标位置提取出的自动补全触发片段（字节范围 `[replace_start, replace_end)`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AutocompleteTrigger {
    pub kind: AutocompleteKind,
    pub replace_start: usize,
    pub replace_end: usize,
    pub query: String,
}

/// 编辑器自动补全统一候选条目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AutocompleteCandidate {
    pub kind: AutocompleteKind,
    pub insert_text: String,
    pub primary_label: String,
    pub secondary_label: Option<String>,
    pub avatar_url: Option<String>,
    pub badge_color: Option<String>,
    pub glyph: Option<String>,
}

/// 编辑器内当前激活的自动补全浮窗状态。
#[derive(Debug, Clone)]
pub(crate) struct ComposerAutocompleteState {
    pub trigger: AutocompleteTrigger,
    pub candidates: Vec<AutocompleteCandidate>,
    pub selected_index: usize,
    pub loading: bool,
}

fn clamp_char_boundary(text: &str, idx: usize) -> usize {
    let mut cur = idx.min(text.len());
    while cur > 0 && !text.is_char_boundary(cur) {
        cur -= 1;
    }
    cur
}

fn detect_fence_open(trimmed_line: &str) -> Option<(u8, usize)> {
    let first = trimmed_line.as_bytes().first().copied()?;
    if first != b'`' && first != b'~' {
        return None;
    }
    let count = trimmed_line.bytes().take_while(|&b| b == first).count();
    if count < 3 {
        return None;
    }
    let info = &trimmed_line[count..];
    if first == b'`' && info.contains('`') {
        return None;
    }
    Some((first, count))
}

fn is_fence_close(trimmed_line: &str, fence_char: u8, min_len: usize) -> bool {
    let count = trimmed_line.bytes().take_while(|&b| b == fence_char).count();
    count >= min_len && trimmed_line[count..].trim().is_empty()
}

fn is_cursor_inside_code(prefix: &str) -> bool {
    let mut fence: Option<(u8, usize)> = None;
    let mut current_line_start = 0usize;

    for raw_line in prefix.split_inclusive('\n') {
        let line_no_nl = raw_line.trim_end_matches(['\r', '\n']);
        let trimmed = line_no_nl.trim_start();
        if let Some((f_ch, f_len)) = fence {
            if is_fence_close(trimmed, f_ch, f_len) {
                fence = None;
            }
        } else if let Some((f_ch, f_len)) = detect_fence_open(trimmed) {
            fence = Some((f_ch, f_len));
        }
        if raw_line.ends_with('\n') {
            current_line_start += raw_line.len();
        }
    }
    if fence.is_some() {
        return true;
    }

    let line_prefix = &prefix[current_line_start..];
    let mut backticks = 0usize;
    let mut prev_backslash = false;
    for ch in line_prefix.chars() {
        if prev_backslash {
            prev_backslash = false;
            continue;
        }
        if ch == '\\' {
            prev_backslash = true;
            continue;
        }
        if ch == '`' {
            backticks += 1;
        }
    }
    backticks % 2 == 1
}

fn is_valid_trigger_prefix(prev_char: Option<char>) -> bool {
    match prev_char {
        None => true,
        Some(ch) => {
            ch.is_whitespace()
                || matches!(
                    ch,
                    '(' | '[' | '{' | '（' | '【' | '「' | '『' | '"' | '\'' | ',' | '，' | '、'
                        | ';' | '；' | ':' | '：' | '!' | '！' | '?' | '？'
                )
        }
    }
}

/// 从编辑框全文与当前字节光标位置检测 `@`、`#`、`:` 自动补全触发窗口（自动跳过代码块）。
pub(crate) fn detect_autocomplete_trigger(
    text: &str,
    cursor_byte: usize,
) -> Option<AutocompleteTrigger> {
    let cursor = clamp_char_boundary(text, cursor_byte);
    if cursor == 0 {
        return None;
    }
    let prefix = &text[..cursor];
    if is_cursor_inside_code(prefix) {
        return None;
    }

    let line_start = prefix.rfind('\n').map_or(0, |idx| idx + 1);
    let line_prefix = &prefix[line_start..];
    let word_start_in_line = line_prefix
        .char_indices()
        .rev()
        .find(|&(_, ch)| ch.is_whitespace())
        .map_or(0, |(idx, ch)| idx + ch.len_utf8());
    let word_abs_start = line_start + word_start_in_line;
    let word = &prefix[word_abs_start..];
    if word.is_empty() {
        return None;
    }

    // 在最后一个词内从右向左扫描潜在触发起始符，取最靠近光标的一个有效触发。
    for (rel_idx, trigger_ch) in word.char_indices().rev() {
        let abs_pos = word_abs_start + rel_idx;
        let prev_char = prefix[..abs_pos].chars().next_back();
        let query = &word[rel_idx + trigger_ch.len_utf8()..];

        match trigger_ch {
            '@' => {
                if is_valid_trigger_prefix(prev_char)
                    && query.len() <= 32
                    && query
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
                {
                    return Some(AutocompleteTrigger {
                        kind: AutocompleteKind::Mention,
                        replace_start: abs_pos,
                        replace_end: cursor,
                        query: query.to_string(),
                    });
                }
            }
            '#' => {
                if is_valid_trigger_prefix(prev_char)
                    && query.len() <= 40
                    && !query.contains('#')
                    && !query.contains('@')
                {
                    return Some(AutocompleteTrigger {
                        kind: AutocompleteKind::Hashtag,
                        replace_start: abs_pos,
                        replace_end: cursor,
                        query: query.to_string(),
                    });
                }
            }
            ':' => {
                // 避免匹配 `https://` 或英文单词中的冒号，以及已经闭合的 `:emoji:`。
                let prev_blocks_emoji = prev_char
                    .is_some_and(|ch| ch.is_ascii_alphanumeric() || ch == '/' || ch == ':');
                let next_is_valid = !query.is_empty()
                    && query.len() <= 32
                    && !query.contains(':')
                    && !query.contains('/')
                    && query
                        .chars()
                        .all(|c| c.is_alphanumeric() || matches!(c, '_' | '+' | '-'));
                if !prev_blocks_emoji && next_is_valid {
                    return Some(AutocompleteTrigger {
                        kind: AutocompleteKind::Emoji,
                        replace_start: abs_pos,
                        replace_end: cursor,
                        query: query.to_string(),
                    });
                }
            }
            _ => {}
        }
    }

    None
}

/// 将 UTF-8 字节偏移精确转换为 `gpui_kit` `TextareaState::set_cursor_position` 使用的 0-based 行/字符位置。
pub(crate) fn byte_offset_to_input_position(text: &str, byte_offset: usize) -> Position {
    let clamped = clamp_char_boundary(text, byte_offset);
    let prefix = &text[..clamped];
    let line = prefix.bytes().filter(|&b| b == b'\n').count() as u32;
    let line_start = prefix.rfind('\n').map_or(0, |idx| idx + 1);
    let character = prefix[line_start..].chars().count() as u32;
    Position::new(line, character)
}

struct EmojiDef {
    shortcode: &'static str,
    glyph: &'static str,
    keywords: &'static str,
}

const BUILTIN_EMOJIS: &[EmojiDef] = &[
    EmojiDef { shortcode: "+1", glyph: "👍", keywords: "赞 同 同意 厉害 thumb up good yes" },
    EmojiDef { shortcode: "-1", glyph: "👎", keywords: "踩 反对 down bad no" },
    EmojiDef { shortcode: "heart", glyph: "❤️", keywords: "红心 爱心 喜欢 love red" },
    EmojiDef { shortcode: "laughing", glyph: "😄", keywords: "大笑 哈哈 laugh happy satisfied" },
    EmojiDef { shortcode: "joy", glyph: "😂", keywords: "笑哭 哈哈 tears funny lol" },
    EmojiDef { shortcode: "rofl", glyph: "🤣", keywords: "笑趴 狂笑 floor laugh" },
    EmojiDef { shortcode: "smile", glyph: "😁", keywords: "微笑 露齿笑 grin happy" },
    EmojiDef { shortcode: "slightly_smiling_face", glyph: "🙂", keywords: "微笑 呵 slight smile" },
    EmojiDef { shortcode: "wink", glyph: "😉", keywords: "眨眼 调皮" },
    EmojiDef { shortcode: "blush", glyph: "😊", keywords: "脸红 开心 shy happy" },
    EmojiDef { shortcode: "heart_eyes", glyph: "😍", keywords: "花痴 喜欢 爱慕 love" },
    EmojiDef { shortcode: "star_struck", glyph: "🤩", keywords: "星星眼 崇拜 amazed" },
    EmojiDef { shortcode: "partying_face", glyph: "🥳", keywords: "庆祝 派对 生日 party" },
    EmojiDef { shortcode: "sunglasses", glyph: "😎", keywords: "墨镜 酷 炫 cool" },
    EmojiDef { shortcode: "thinking", glyph: "🤔", keywords: "思考 疑惑 想想 think hmm" },
    EmojiDef { shortcode: "sweat_smile", glyph: "😅", keywords: "汗 尴尬 苦笑" },
    EmojiDef { shortcode: "upside_down_face", glyph: "🙃", keywords: "倒立 微笑 无奈" },
    EmojiDef { shortcode: "melting_face", glyph: "🫠", keywords: "融化 麻了 melt" },
    EmojiDef { shortcode: "saluting_face", glyph: "🫡", keywords: "敬礼 salute respect" },
    EmojiDef { shortcode: "woozy_face", glyph: "🥴", keywords: "晕 微醺 dizzy" },
    EmojiDef { shortcode: "exploding_head", glyph: "🤯", keywords: "头炸 震惊 震撼 mind blown" },
    EmojiDef { shortcode: "open_mouth", glyph: "😮", keywords: "惊讶 哇 wow" },
    EmojiDef { shortcode: "cry", glyph: "😢", keywords: "流泪 难过 sad" },
    EmojiDef { shortcode: "sob", glyph: "😭", keywords: "大哭 泪奔 破防" },
    EmojiDef { shortcode: "angry", glyph: "😠", keywords: "生气 愤怒 mad" },
    EmojiDef { shortcode: "rage", glyph: "😡", keywords: "暴怒 气死" },
    EmojiDef { shortcode: "relieved", glyph: "😌", keywords: "舒心 淡定" },
    EmojiDef { shortcode: "sleepy", glyph: "😴", keywords: "困 睡觉 摸鱼 sleep zzz" },
    EmojiDef { shortcode: "stuck_out_tongue_winking_eye", glyph: "😜", keywords: "吐舌 鬼脸" },
    EmojiDef { shortcode: "hugs", glyph: "🤗", keywords: "拥抱 抱抱 hug" },
    EmojiDef { shortcode: "eyes", glyph: "👀", keywords: "围观 看戏 关注 watch look" },
    EmojiDef { shortcode: "clap", glyph: "👏", keywords: "鼓掌 厉害 牛" },
    EmojiDef { shortcode: "pray", glyph: "🙏", keywords: "感谢 拜托 祈祷 please thanks" },
    EmojiDef { shortcode: "ok_hand", glyph: "👌", keywords: "好的 可以 ok" },
    EmojiDef { shortcode: "muscle", glyph: "💪", keywords: "加油 强壮 strong" },
    EmojiDef { shortcode: "handshake", glyph: "🤝", keywords: "握手 合作 deal" },
    EmojiDef { shortcode: "tada", glyph: "🎉", keywords: "撒花 庆祝 恭喜 party congrats" },
    EmojiDef { shortcode: "rocket", glyph: "🚀", keywords: "火箭 起飞 上线 launch ship" },
    EmojiDef { shortcode: "fire", glyph: "🔥", keywords: "火 热 火爆 hot lit" },
    EmojiDef { shortcode: "sparkles", glyph: "✨", keywords: "闪亮 星光 魔法 magic" },
    EmojiDef { shortcode: "100", glyph: "💯", keywords: "满分 一百 棒 perfect" },
    EmojiDef { shortcode: "bulb", glyph: "💡", keywords: "灯泡 灵感 主意 idea tip" },
    EmojiDef { shortcode: "white_check_mark", glyph: "✅", keywords: "对勾 完成 通过 check done ok" },
    EmojiDef { shortcode: "x", glyph: "❌", keywords: "叉 错 拒绝 cross fail no" },
    EmojiDef { shortcode: "warning", glyph: "⚠️", keywords: "警告 注意 alert" },
    EmojiDef { shortcode: "question", glyph: "❓", keywords: "问号 疑问" },
    EmojiDef { shortcode: "exclamation", glyph: "❗", keywords: "感叹号 重要" },
    EmojiDef { shortcode: "coffee", glyph: "☕", keywords: "咖啡 休息 提神 drink" },
    EmojiDef { shortcode: "beer", glyph: "🍺", keywords: "啤酒 干杯 cheers" },
    EmojiDef { shortcode: "trophy", glyph: "🏆", keywords: "奖杯 冠军 win" },
    EmojiDef { shortcode: "medal", glyph: "🥇", keywords: "金牌 第一 first" },
    EmojiDef { shortcode: "star", glyph: "⭐", keywords: "星星 收藏 fav" },
    EmojiDef { shortcode: "zap", glyph: "⚡", keywords: "闪电 快 性能 fast" },
    EmojiDef { shortcode: "bug", glyph: "🐛", keywords: "虫子 故障 问题 issue" },
    EmojiDef { shortcode: "wrench", glyph: "🔧", keywords: "扳手 修复 工具 fix tool" },
    EmojiDef { shortcode: "hammer", glyph: "🔨", keywords: "锤子 构建 build" },
    EmojiDef { shortcode: "gear", glyph: "⚙️", keywords: "齿轮 设置 config settings" },
    EmojiDef { shortcode: "lock", glyph: "🔒", keywords: "锁 加密 安全 security" },
    EmojiDef { shortcode: "key", glyph: "🔑", keywords: "钥匙 密码 token" },
    EmojiDef { shortcode: "link", glyph: "🔗", keywords: "链接 url" },
    EmojiDef { shortcode: "pushpin", glyph: "📌", keywords: "图钉 置顶 pin" },
    EmojiDef { shortcode: "memo", glyph: "📝", keywords: "笔记 记录 文档 note" },
    EmojiDef { shortcode: "book", glyph: "📖", keywords: "书 文档 阅读 docs" },
    EmojiDef { shortcode: "package", glyph: "📦", keywords: "包裹 发布 安装包 release" },
    EmojiDef { shortcode: "bell", glyph: "🔔", keywords: "铃铛 通知 alert" },
    EmojiDef { shortcode: "gift", glyph: "🎁", keywords: "礼物 福利 抽奖" },
    EmojiDef { shortcode: "moneybag", glyph: "💰", keywords: "钱 羊毛 积分" },
    EmojiDef { shortcode: "chart_with_upwards_trend", glyph: "📈", keywords: "上涨 增长 数据" },
    EmojiDef { shortcode: "computer", glyph: "💻", keywords: "电脑 终端 编程" },
    EmojiDef { shortcode: "keyboard", glyph: "⌨️", keywords: "键盘 输入" },
    EmojiDef { shortcode: "mag", glyph: "🔍", keywords: "放大镜 搜索 find search" },
    EmojiDef { shortcode: "trash", glyph: "🗑️", keywords: "垃圾桶 删除 clean" },
    EmojiDef { shortcode: "hourglass", glyph: "⏳", keywords: "沙漏 等待 wait" },
    EmojiDef { shortcode: "clock", glyph: "🕒", keywords: "时钟 时间 time" },
    EmojiDef { shortcode: "calendar", glyph: "📅", keywords: "日历 日期 date" },
    EmojiDef { shortcode: "dog", glyph: "🐶", keywords: "小狗 旺财 doge" },
    EmojiDef { shortcode: "cat", glyph: "🐱", keywords: "小猫 喵咪 kitty" },
    EmojiDef { shortcode: "poop", glyph: "💩", keywords: "便便 屎山" },
    EmojiDef { shortcode: "ghost", glyph: "👻", keywords: "幽灵 鬼" },
    EmojiDef { shortcode: "skull", glyph: "💀", keywords: "骷髅 寄了 dead" },
    EmojiDef { shortcode: "robot", glyph: "🤖", keywords: "机器人 AI bot" },
    EmojiDef { shortcode: "brain", glyph: "🧠", keywords: "大脑 聪明 smart" },
    EmojiDef { shortcode: "wave", glyph: "👋", keywords: "挥手 你好 再见 hi bye" },
    EmojiDef { shortcode: "point_right", glyph: "👉", keywords: "右指 这里" },
    EmojiDef { shortcode: "point_up", glyph: "☝️", keywords: "上指 楼上" },
    EmojiDef { shortcode: "shrug", glyph: "🤷", keywords: "摊手 无奈 idk" },
    EmojiDef { shortcode: "facepalm", glyph: "🤦", keywords: "捂脸 尴尬" },
    EmojiDef { shortcode: "see_no_evil", glyph: "🙈", keywords: "非礼勿视 捂眼" },
    EmojiDef { shortcode: "rainbow", glyph: "🌈", keywords: "彩虹 好运" },
    EmojiDef { shortcode: "sun", glyph: "☀️", keywords: "太阳 晴天" },
    EmojiDef { shortcode: "moon", glyph: "🌙", keywords: "月亮 夜晚" },
    EmojiDef { shortcode: "umbrella", glyph: "☔", keywords: "下雨" },
    EmojiDef { shortcode: "pill", glyph: "💊", keywords: "药丸 吃枣" },
    EmojiDef { shortcode: "gem", glyph: "💎", keywords: "钻石 精品" },
    EmojiDef { shortcode: "crown", glyph: "👑", keywords: "皇冠 大佬 king" },
    EmojiDef { shortcode: "red_circle", glyph: "🔴", keywords: "红点" },
    EmojiDef { shortcode: "green_circle", glyph: "🟢", keywords: "绿点 在线" },
    EmojiDef { shortcode: "new", glyph: "🆕", keywords: "新品 最新" },
    EmojiDef { shortcode: "sos", glyph: "🆘", keywords: "求助 救命 help" },
];

/// 从内置 Discourse 标准 Emoji 词库检索最多 `limit` 条候选（支持英文短码前缀/子串及中文别名）。
pub(crate) fn search_builtin_emojis(query: &str, limit: usize) -> Vec<AutocompleteCandidate> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() || limit == 0 {
        return Vec::new();
    }

    let mut exact = Vec::new();
    let mut prefix = Vec::new();
    let mut contains = Vec::new();

    for def in BUILTIN_EMOJIS {
        let sc = def.shortcode;
        let kw = def.keywords.to_ascii_lowercase();
        let cand = AutocompleteCandidate {
            kind: AutocompleteKind::Emoji,
            insert_text: format!(":{sc}: "),
            primary_label: format!(":{sc}:"),
            secondary_label: def.keywords.split_whitespace().next().map(str::to_string),
            avatar_url: None,
            badge_color: None,
            glyph: Some(def.glyph.to_string()),
        };

        if sc == q {
            exact.push(cand);
        } else if sc.starts_with(&q) {
            prefix.push(cand);
        } else if sc.contains(&q) || kw.contains(&q) {
            contains.push(cand);
        }
    }

    exact
        .into_iter()
        .chain(prefix)
        .chain(contains)
        .take(limit)
        .collect()
}

struct LocalMentionSource {
    username: String,
    username_lower: String,
    secondary_label: Option<String>,
    avatar_url: Option<String>,
}

fn clean_display_name(raw_name: Option<&str>, username: &str) -> Option<String> {
    raw_name
        .map(str::trim)
        .filter(|n| !n.is_empty() && !n.eq_ignore_ascii_case(username))
        .map(str::to_string)
}

fn clean_avatar_url(raw_avatar: Option<&str>) -> Option<String> {
    raw_avatar
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .map(str::to_string)
}

/// 在同话题回复或编辑上下文中，合并话题 `participants` 与已加载 `rendered_posts` 生成本地 `@` 候选。
///
/// - 严格要求 `composer_topic_id` 与 `detail_topic_id` 均存在且相等，避免 `NewTopic` 或后台切换其他话题详情时污染候选；
/// - 优先合并去重 `participants`（覆盖长贴中尚未加载到楼层的活跃参与者与题主），再补充 `rendered_posts` 中其他作者并补全缺失的显示名/头像；
/// - 非空查询按“精确用户名 -> 用户名开头 -> 用户名包含 -> 显示名包含”分层排序，同层内保持 `participants` 优先。
#[allow(dead_code)]
pub(crate) fn build_topic_local_mention_candidates(
    composer_topic_id: Option<u64>,
    detail_topic_id: Option<u64>,
    participants: &[TopicParticipant],
    rendered_posts: &[RenderedPost],
    query: &str,
    limit: usize,
) -> Vec<AutocompleteCandidate> {
    build_topic_local_mention_candidates_from_posts(
        composer_topic_id,
        detail_topic_id,
        participants,
        rendered_posts.iter().map(|rp| &rp.post),
        query,
        limit,
    )
}

/// 基于 `TopicParticipant` 与 `TopicPost` 迭代器构建同话题本地 `@` 候选（供无 `RenderedPost` 包装的场景及单元测试复用）。
#[allow(dead_code)]
pub(crate) fn build_topic_local_mention_candidates_from_posts<'a>(
    composer_topic_id: Option<u64>,
    detail_topic_id: Option<u64>,
    participants: &[TopicParticipant],
    posts: impl IntoIterator<Item = &'a TopicPost>,
    query: &str,
    limit: usize,
) -> Vec<AutocompleteCandidate> {
    if limit == 0 {
        return Vec::new();
    }
    let (Some(target_tid), Some(active_tid)) = (composer_topic_id, detail_topic_id) else {
        return Vec::new();
    };
    if target_tid != active_tid {
        return Vec::new();
    }

    let mut entries: Vec<LocalMentionSource> = Vec::new();
    let mut index_by_lower: HashMap<String, usize> = HashMap::new();

    let mut push_or_enrich =
        |raw_username: &str, raw_name: Option<&str>, raw_avatar: Option<&str>| {
            let uname = raw_username.trim();
            if uname.is_empty() {
                return;
            }
            let lower = uname.to_ascii_lowercase();
            let secondary = clean_display_name(raw_name, uname);
            let avatar = clean_avatar_url(raw_avatar);

            if let Some(&idx) = index_by_lower.get(&lower) {
                if entries[idx].secondary_label.is_none() {
                    entries[idx].secondary_label = secondary;
                }
                if entries[idx].avatar_url.is_none() {
                    entries[idx].avatar_url = avatar;
                }
                return;
            }

            let idx = entries.len();
            index_by_lower.insert(lower.clone(), idx);
            entries.push(LocalMentionSource {
                username: uname.to_string(),
                username_lower: lower,
                secondary_label: secondary,
                avatar_url: avatar,
            });
        };

    // 优先写入话题参与者概要，确保长贴仅加载尾楼层时仍能优先命中题主及前排参与者
    for p in participants {
        push_or_enrich(&p.username, p.name.as_deref(), p.avatar_url.as_deref());
    }
    for post in posts {
        push_or_enrich(
            &post.username,
            post.name.as_deref(),
            post.avatar_url.as_deref(),
        );
    }

    let q = query.trim().to_ascii_lowercase();
    let mut ranked: Vec<(u8, AutocompleteCandidate)> = Vec::new();

    for entry in entries {
        let tier = if q.is_empty() || entry.username_lower == q {
            0
        } else if entry.username_lower.starts_with(&q) {
            1
        } else if entry.username_lower.contains(&q) {
            2
        } else if entry
            .secondary_label
            .as_deref()
            .is_some_and(|n| n.to_ascii_lowercase().contains(&q))
        {
            3
        } else {
            continue;
        };

        let uname = entry.username;
        ranked.push((
            tier,
            AutocompleteCandidate {
                kind: AutocompleteKind::Mention,
                insert_text: format!("@{uname} "),
                primary_label: format!("@{uname}"),
                secondary_label: entry.secondary_label,
                avatar_url: entry.avatar_url,
                badge_color: None,
                glyph: None,
            },
        ));
    }

    ranked.sort_by_key(|(tier, _)| *tier);
    ranked
        .into_iter()
        .take(limit)
        .map(|(_, cand)| cand)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_mention_hashtag_and_emoji_triggers() {
        let t1 = "你好 @ali";
        let tr1 = detect_autocomplete_trigger(t1, t1.len()).unwrap();
        assert_eq!(tr1.kind, AutocompleteKind::Mention);
        assert_eq!(tr1.query, "ali");
        assert_eq!(&t1[tr1.replace_start..tr1.replace_end], "@ali");

        let t2 = "看看 #rus";
        let tr2 = detect_autocomplete_trigger(t2, t2.len()).unwrap();
        assert_eq!(tr2.kind, AutocompleteKind::Hashtag);
        assert_eq!(tr2.query, "rus");
        assert_eq!(&t2[tr2.replace_start..tr2.replace_end], "#rus");

        let t3 = "点赞 :rock";
        let tr3 = detect_autocomplete_trigger(t3, t3.len()).unwrap();
        assert_eq!(tr3.kind, AutocompleteKind::Emoji);
        assert_eq!(tr3.query, "rock");
        assert_eq!(&t3[tr3.replace_start..tr3.replace_end], ":rock");

        // 中文关键字也可匹配 emoji 触发
        let t4 = "太强了 :赞";
        let tr4 = detect_autocomplete_trigger(t4, t4.len()).unwrap();
        assert_eq!(tr4.kind, AutocompleteKind::Emoji);
        assert_eq!(tr4.query, "赞");

        // 刚输入 `@` 或 `#` 时也触发空查询建议列表
        let t5 = "回复 @";
        let tr5 = detect_autocomplete_trigger(t5, t5.len()).unwrap();
        assert_eq!(tr5.kind, AutocompleteKind::Mention);
        assert_eq!(tr5.query, "");
    }

    #[test]
    fn ignores_urls_emails_and_code_contexts() {
        let s_url = "访问 https://linux.do";
        assert!(detect_autocomplete_trigger(s_url, s_url.len()).is_none());
        let s_email = "邮箱 test@ex";
        assert!(detect_autocomplete_trigger(s_email, s_email.len()).is_none());
        let s_closed = "已完成 :smile:";
        assert!(detect_autocomplete_trigger(s_closed, s_closed.len()).is_none());
        let s_code = "行内代码 `@user` 中的 `@ali";
        assert!(detect_autocomplete_trigger(s_code, s_code.len()).is_none());
        let s_after_code = "行内代码 `@user` 后面的 @ali";
        let tr_after = detect_autocomplete_trigger(s_after_code, s_after_code.len()).unwrap();
        assert_eq!(tr_after.kind, AutocompleteKind::Mention);
        assert_eq!(tr_after.query, "ali");
        let fenced = "```rust\nlet a = \"@bob\";\n#标签\n";
        assert!(detect_autocomplete_trigger(fenced, fenced.len()).is_none());

        // 单行闭合的三反引号行内代码不应误开启代码块状态
        let inline_triple = "看看 ```inline``` 之后的 @ali";
        let tr_inline =
            detect_autocomplete_trigger(inline_triple, inline_triple.len()).unwrap();
        assert_eq!(tr_inline.kind, AutocompleteKind::Mention);
        assert_eq!(tr_inline.query, "ali");
    }

    fn mock_topic_post(
        id: u64,
        post_number: u32,
        username: &str,
        name: Option<&str>,
        avatar_url: Option<&str>,
    ) -> TopicPost {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "post_number": post_number,
            "post_type": 1,
            "username": username,
            "name": name,
            "avatar_url": avatar_url,
            "cooked": "",
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:00:00Z",
            "like_count": 0,
            "reply_count": 0,
            "reply_to_post_number": null,
            "moderator": false,
            "admin": false,
            "accepted_answer": false,
            "read": true
        }))
        .expect("construct mock TopicPost")
    }

    fn mock_rendered_post(
        id: u64,
        post_number: u32,
        username: &str,
        name: Option<&str>,
        avatar_url: Option<&str>,
    ) -> RenderedPost {
        RenderedPost {
            post: mock_topic_post(id, post_number, username, name, avatar_url),
            clean_html: "".into(),
            content_blocks: Vec::new(),
            toc_entries: Vec::new(),
            images: Vec::new(),
            code_blocks: Vec::new(),
        }
    }

    #[test]
    fn topic_local_mentions_reject_new_topic_and_cross_topic_details() {
        let participants = vec![TopicParticipant {
            id: 1,
            username: "op_alice".to_string(),
            name: Some("Alice".to_string()),
            avatar_url: Some("https://linux.do/a.png".to_string()),
            post_count: 10,
        }];
        let rendered = vec![mock_rendered_post(10, 1, "bob", Some("Bob"), None)];

        // NewTopic 不允许被后台详情页污染
        assert!(
            build_topic_local_mention_candidates(
                None,
                Some(42),
                &participants,
                &rendered,
                "",
                6,
            )
            .is_empty()
        );

        // 后台详情页切换到其他话题（99 != 42）时禁止返回跨话题候选
        assert!(
            build_topic_local_mention_candidates(
                Some(42),
                Some(99),
                &participants,
                &rendered,
                "",
                6,
            )
            .is_empty()
        );

        // 无详情数据时返回空
        assert!(
            build_topic_local_mention_candidates(
                Some(42),
                None,
                &participants,
                &rendered,
                "",
                6,
            )
            .is_empty()
        );
    }

    #[test]
    fn topic_local_mentions_merge_dedup_and_prioritize_unloaded_participants() {
        let participants = vec![
            TopicParticipant {
                id: 1,
                username: "op_alice".to_string(),
                name: None,
                avatar_url: Some("https://linux.do/op.png".to_string()),
                post_count: 25,
            },
            TopicParticipant {
                id: 2,
                username: "al_core".to_string(),
                name: Some("Core Dev".to_string()),
                avatar_url: None,
                post_count: 12,
            },
        ];
        // 长贴仅加载了尾部的 500..502 楼：op_alice 在尾部也发了一楼，补齐了 name；
        // loaded_only 与 malcolm 仅在尾部楼层出现
        let rendered = vec![
            mock_rendered_post(500, 500, "loaded_only", Some("Loaded User"), None),
            mock_rendered_post(
                501,
                501,
                "OP_Alice",
                Some("Alice Real Name"),
                Some("https://linux.do/ignored_dup.png"),
            ),
            mock_rendered_post(502, 502, "malcolm", Some("Mal"), None),
            mock_rendered_post(503, 503, "al_tail", Some("Tail Al"), None),
        ];

        // 空查询时优先列出 participants（保留原始大小写且去重，并合并补全缺失的 secondary_label）
        let all = build_topic_local_mention_candidates(
            Some(100),
            Some(100),
            &participants,
            &rendered,
            "",
            6,
        );
        let labels: Vec<&str> = all.iter().map(|c| c.primary_label.as_str()).collect();
        assert_eq!(
            labels,
            vec!["@op_alice", "@al_core", "@loaded_only", "@malcolm", "@al_tail"]
        );
        assert_eq!(all[0].secondary_label.as_deref(), Some("Alice Real Name"));
        assert_eq!(all[0].avatar_url.as_deref(), Some("https://linux.do/op.png"));

        // 查询 "al" 时，前缀命中 al_core（未加载楼层参与者）与 al_tail 排在子串命中 op_alice / malcolm 之前，
        // 且同为前缀命中时 participants 中的 al_core 优先于 al_tail
        let filtered = build_topic_local_mention_candidates(
            Some(100),
            Some(100),
            &participants,
            &rendered,
            "al",
            3,
        );
        let filtered_labels: Vec<&str> =
            filtered.iter().map(|c| c.primary_label.as_str()).collect();
        assert_eq!(filtered_labels, vec!["@al_core", "@al_tail", "@op_alice"]);

        // 按显示名匹配也生效
        let by_name = build_topic_local_mention_candidates(
            Some(100),
            Some(100),
            &participants,
            &rendered,
            "core dev",
            6,
        );
        assert_eq!(by_name.len(), 1);
        assert_eq!(by_name[0].primary_label, "@al_core");

        // 精确用户名命中应排在同前缀之后缀更长者之前，且 limit=0 返回空
        let exact_posts = vec![
            mock_rendered_post(600, 600, "alice_dev", Some("Alice Dev"), None),
            mock_rendered_post(601, 601, "alice", Some("Alice Exact"), None),
        ];
        let exact_res = build_topic_local_mention_candidates(
            Some(100),
            Some(100),
            &[],
            &exact_posts,
            "alice",
            6,
        );
        assert_eq!(exact_res[0].primary_label, "@alice");
        assert_eq!(exact_res[1].primary_label, "@alice_dev");
        assert!(
            build_topic_local_mention_candidates(
                Some(100),
                Some(100),
                &participants,
                &rendered,
                "",
                0,
            )
            .is_empty()
        );
    }

    #[test]
    fn computes_exact_cursor_positions_and_searches_emojis() {
        let s = "第一行\n你好🚀 @neo ";
        let pos = byte_offset_to_input_position(s, s.len());
        assert_eq!(pos.line, 1);
        assert_eq!(pos.character, 9); // "你好🚀 @neo " 共 9 个 Unicode 标量

        let rock = search_builtin_emojis("rock", 5);
        assert_eq!(rock[0].insert_text, ":rocket: ");
        assert_eq!(rock[0].glyph.as_deref(), Some("🚀"));

        let zh = search_builtin_emojis("赞", 5);
        assert!(!zh.is_empty());
        assert_eq!(zh[0].primary_label, ":+1:");
    }
}
