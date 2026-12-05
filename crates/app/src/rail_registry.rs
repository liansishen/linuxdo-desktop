//! 左侧导航栏（`NavigationRail`）快捷功能声明式注册表与标签视觉辅助。

use std::collections::HashSet;

use linuxdo_core::settings::RailShortcutItemConfig;

pub const RAIL_SHORTCUT_NEW_TOPIC: &str = "new_topic";
pub const RAIL_SHORTCUT_DOWNLOADS: &str = "downloads";
pub const RAIL_SHORTCUT_CHAT: &str = "chat";
pub const RAIL_SHORTCUT_BOOKMARKS: &str = "bookmarks";
pub const RAIL_SHORTCUT_READ_LATER: &str = "read_later";

/// 左侧快捷栏功能入口动作标识（按稳定字符串 ID 解耦持久化与渲染）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RailFeatureAction {
    NewTopic,
    Downloads,
    Chat,
    Bookmarks,
    ReadLater,
}

/// 单个左侧快捷功能入口的声明式元数据。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RailFeatureDescriptor {
    pub id: &'static str,
    pub action: RailFeatureAction,
    pub label: &'static str,
    pub description: &'static str,
    pub default_visible: bool,
}

/// 当前版本已实装的左侧功能快捷入口注册表（后续新增微应用等只需追加注册项）。
pub const BUILTIN_RAIL_FEATURES: [RailFeatureDescriptor; 5] = [
    RailFeatureDescriptor {
        id: RAIL_SHORTCUT_NEW_TOPIC,
        action: RailFeatureAction::NewTopic,
        label: "发布新帖",
        description: "快速打开新话题编辑器撰写帖子",
        default_visible: true,
    },
    RailFeatureDescriptor {
        id: RAIL_SHORTCUT_DOWNLOADS,
        action: RailFeatureAction::Downloads,
        label: "下载管理",
        description: "查看与管理资源下载任务（支持活跃任务角标）",
        default_visible: false,
    },
    RailFeatureDescriptor {
        id: RAIL_SHORTCUT_CHAT,
        action: RailFeatureAction::Chat,
        label: "聊天室",
        description: "打开社区实时聊天室（支持未读消息角标）",
        default_visible: false,
    },
    RailFeatureDescriptor {
        id: RAIL_SHORTCUT_BOOKMARKS,
        action: RailFeatureAction::Bookmarks,
        label: "我的书签",
        description: "打开独立我的书签面板并直达收藏楼层与提醒",
        default_visible: true,
    },
    RailFeatureDescriptor {
        id: RAIL_SHORTCUT_READ_LATER,
        action: RailFeatureAction::ReadLater,
        label: "稍后阅读",
        description: "打开独立稍后阅读队列面板并随时继续阅读",
        default_visible: false,
    },
];

/// 解析合并用户配置后的最终左侧快捷功能条目。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedRailFeature {
    pub descriptor: &'static RailFeatureDescriptor,
    pub visible: bool,
}

fn find_descriptor(id: &str) -> Option<&'static RailFeatureDescriptor> {
    let trimmed = id.trim();
    BUILTIN_RAIL_FEATURES.iter().find(|d| d.id == trimmed)
}

/// 将用户持久化的有序显隐配置与内置注册表合并解析：
/// - 已配置条目按用户设定顺序与 `visible` 生效（自动去重）；
/// - 注册表中新加入但尚未写入配置的条目自动按默认显隐补齐到末尾；
/// - 未知 ID（例如未来版本的微应用扩展字段）在写回时原样保留而不在此处渲染。
pub fn resolve_rail_features(configured: &[RailShortcutItemConfig]) -> Vec<ResolvedRailFeature> {
    let mut resolved = Vec::with_capacity(BUILTIN_RAIL_FEATURES.len());
    let mut seen: HashSet<&'static str> = HashSet::new();

    for item in configured {
        if let Some(desc) = find_descriptor(&item.id)
            && seen.insert(desc.id)
        {
            resolved.push(ResolvedRailFeature {
                descriptor: desc,
                visible: item.visible,
            });
        }
    }

    for desc in &BUILTIN_RAIL_FEATURES {
        if seen.insert(desc.id) {
            resolved.push(ResolvedRailFeature {
                descriptor: desc,
                visible: desc.default_visible,
            });
        }
    }

    resolved
}

fn materialize_editable_feature_list(configured: &[RailShortcutItemConfig]) -> Vec<RailShortcutItemConfig> {
    let mut out = Vec::with_capacity(configured.len().max(BUILTIN_RAIL_FEATURES.len()));
    let mut seen: HashSet<String> = HashSet::new();

    for item in configured {
        let trimmed = item.id.trim();
        if trimmed.is_empty() || !seen.insert(trimmed.to_string()) {
            continue;
        }
        out.push(RailShortcutItemConfig {
            id: trimmed.to_string(),
            visible: item.visible,
        });
    }

    for desc in &BUILTIN_RAIL_FEATURES {
        if seen.insert(desc.id.to_string()) {
            out.push(RailShortcutItemConfig {
                id: desc.id.to_string(),
                visible: desc.default_visible,
            });
        }
    }

    out
}

/// 切换指定功能快捷入口在左侧栏中的可见状态，保留既定顺序与未知条目。
pub fn toggle_rail_feature_visibility(
    configured: &[RailShortcutItemConfig],
    id: &str,
) -> Vec<RailShortcutItemConfig> {
    let mut list = materialize_editable_feature_list(configured);
    let target = id.trim();
    if let Some(entry) = list.iter_mut().find(|item| item.id == target) {
        entry.visible = !entry.visible;
    }
    list
}

/// 在已注册功能条目间按相对偏移量 `delta` 上移或下移指定入口，未知条目保持原地留存。
pub fn move_rail_feature(
    configured: &[RailShortcutItemConfig],
    id: &str,
    delta: isize,
) -> Vec<RailShortcutItemConfig> {
    let mut list = materialize_editable_feature_list(configured);
    let target = id.trim();
    if delta == 0 || find_descriptor(target).is_none() {
        return list;
    }

    let known_indices: Vec<usize> = list
        .iter()
        .enumerate()
        .filter_map(|(idx, item)| find_descriptor(&item.id).map(|_| idx))
        .collect();
    let Some(mut known_pos) = known_indices
        .iter()
        .position(|&idx| list[idx].id == target)
    else {
        return list;
    };

    let target_pos =
        (known_pos as isize + delta).clamp(0, known_indices.len().saturating_sub(1) as isize) as usize;
    while known_pos != target_pos {
        let next_pos = if known_pos < target_pos {
            known_pos + 1
        } else {
            known_pos - 1
        };
        list.swap(known_indices[known_pos], known_indices[next_pos]);
        known_pos = next_pos;
    }

    list
}

/// 提取快捷标签的第一个可见字符作为图标字标（自动剥离前导 `#`，ASCII 英文字母转大写）。
pub fn rail_tag_initial(tag: &str) -> String {
    let cleaned = tag.trim().trim_start_matches('#').trim();
    let Some(ch) = cleaned.chars().next() else {
        return "#".to_string();
    };
    if ch.is_ascii_alphabetic() {
        ch.to_ascii_uppercase().to_string()
    } else {
        ch.to_string()
    }
}

/// 根据标签名计算稳定且高对比度的主题配色 Hex，供快捷标签图标与预览共用。
pub fn rail_tag_accent_hex(tag: &str) -> &'static str {
    const PALETTE_HEX: [&str; 8] = [
        "1D76DB", "0E8A16", "D93F0B", "5319E7", "006B75", "B60205", "C26D00", "7F3FBF",
    ];
    let normalized = tag.trim().trim_start_matches('#').trim().to_ascii_lowercase();
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in normalized.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    PALETTE_HEX[(hash as usize) % PALETTE_HEX.len()]
}

#[cfg(test)]
mod tests {
    use linuxdo_core::settings::RailShortcutItemConfig;

    use super::{
        RAIL_SHORTCUT_BOOKMARKS, RAIL_SHORTCUT_CHAT, RAIL_SHORTCUT_DOWNLOADS,
        RAIL_SHORTCUT_NEW_TOPIC, RAIL_SHORTCUT_READ_LATER, move_rail_feature,
        rail_tag_accent_hex, rail_tag_initial, resolve_rail_features,
        toggle_rail_feature_visibility,
    };

    #[test]
    fn resolves_defaults_appends_new_entries_and_preserves_unknown_ids() {
        let default_resolved = resolve_rail_features(&[]);
        let summary: Vec<(&str, bool)> = default_resolved
            .iter()
            .map(|r| (r.descriptor.id, r.visible))
            .collect();
        assert_eq!(
            summary,
            vec![
                (RAIL_SHORTCUT_NEW_TOPIC, true),
                (RAIL_SHORTCUT_DOWNLOADS, false),
                (RAIL_SHORTCUT_CHAT, false),
                (RAIL_SHORTCUT_BOOKMARKS, true),
                (RAIL_SHORTCUT_READ_LATER, false),
            ]
        );

        // 模拟老配置仅含部分自定义条目与未来微应用扩展条目
        let partial = vec![
            RailShortcutItemConfig {
                id: RAIL_SHORTCUT_CHAT.to_string(),
                visible: true,
            },
            RailShortcutItemConfig {
                id: "micro_apps".to_string(),
                visible: true,
            },
            RailShortcutItemConfig {
                id: RAIL_SHORTCUT_NEW_TOPIC.to_string(),
                visible: false,
            },
        ];
        let merged = resolve_rail_features(&partial);
        let merged_summary: Vec<(&str, bool)> =
            merged.iter().map(|r| (r.descriptor.id, r.visible)).collect();
        assert_eq!(
            merged_summary,
            vec![
                (RAIL_SHORTCUT_CHAT, true),
                (RAIL_SHORTCUT_NEW_TOPIC, false),
                (RAIL_SHORTCUT_DOWNLOADS, false),
                (RAIL_SHORTCUT_BOOKMARKS, true),
                (RAIL_SHORTCUT_READ_LATER, false),
            ]
        );

        // 显隐切换与移动必须完整保留未知 ID `micro_apps`
        let toggled = toggle_rail_feature_visibility(&partial, RAIL_SHORTCUT_READ_LATER);
        assert!(toggled.iter().any(|i| i.id == "micro_apps" && i.visible));
        assert!(
            toggled
                .iter()
                .any(|i| i.id == RAIL_SHORTCUT_READ_LATER && i.visible)
        );

        let moved = move_rail_feature(&toggled, RAIL_SHORTCUT_NEW_TOPIC, -1);
        assert!(moved.iter().any(|i| i.id == "micro_apps"));
        let known_order: Vec<&str> = resolve_rail_features(&moved)
            .into_iter()
            .map(|r| r.descriptor.id)
            .collect();
        assert_eq!(
            known_order,
            vec![
                RAIL_SHORTCUT_NEW_TOPIC,
                RAIL_SHORTCUT_CHAT,
                RAIL_SHORTCUT_DOWNLOADS,
                RAIL_SHORTCUT_BOOKMARKS,
                RAIL_SHORTCUT_READ_LATER,
            ]
        );
    }

    #[test]
    fn tag_initial_and_accent_color_handle_cjk_ascii_and_symbols() {
        assert_eq!(rail_tag_initial("rust"), "R");
        assert_eq!(rail_tag_initial("#gpui"), "G");
        assert_eq!(rail_tag_initial("  ##开源分享 "), "开");
        assert_eq!(rail_tag_initial("AI工具"), "A");
        assert_eq!(rail_tag_initial("  ### "), "#");
        assert_eq!(rail_tag_accent_hex("Rust"), rail_tag_accent_hex("#rust"));
    }
}
