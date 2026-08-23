//! 总结风格预设：内置若干风格（提示词 + PDF 主题 + 预览样本），供设置页选择。
#![allow(dead_code)]
//!
//! 每个预设的 `prompt` 会写入 config.style_prompt（由后端 prepend 到 AI 系统提示词前），
//! `theme` 是 PDF 导出的卡片主题 id（cute/cool/fresh/warm/minimal），
//! `sample` 是一段轻量 markdown，在设置页渲染成可视预览。

#[derive(Clone, Copy)]
pub struct StylePreset {
    pub id: &'static str,
    pub name: &'static str,
    pub emoji: &'static str,
    pub desc: &'static str,
    pub prompt: &'static str,
    pub theme: &'static str,
    pub sample: &'static str,
}

pub const STYLE_PRESETS: &[StylePreset] = &[
    StylePreset {
        id: "symbols",
        name: "多标识符号",
        emoji: "🏷️",
        desc: "大量 emoji/符号标记分类，层次分明",
        prompt: "请大量使用 emoji 和符号（如 📌 ⭐ 🔥 💡 🧩 ⚠️ ✅ 等）装饰各章节标题与要点，让笔记一眼扫过去层次分明、活泼醒目。",
        theme: "cute",
        sample: "🏷️ 本期定位\n⭐ 核心要点\n📌 01 · 关键分类\n💡 02 · 进阶技巧",
    },
    StylePreset {
        id: "multicat",
        name: "多分类详析",
        emoji: "🗂️",
        desc: "按主题拆成更多更细的小类",
        prompt: "请把内容按主题拆分成更多、更细的小类别，每类独立成一章，章节标题用「编号 + emoji + 关键词」格式；同一主题的内容尽量归并到同一类。",
        theme: "fresh",
        sample: "🗂️ 01 · 背景\n🗂️ 02 · 核心概念\n🗂️ 03 · 实践步骤\n🗂️ 04 · 常见误区",
    },
    StylePreset {
        id: "insight",
        name: "深度洞察",
        emoji: "💡",
        desc: "加入 AI 自己的归纳与启示",
        prompt: "请在核心结论与总结中加入你自己的归纳、洞察与启示：指出内容背后的关键逻辑、适用边界与潜在影响，并给出值得读者进一步思考或行动的点。洞察要具体、有依据，禁止空泛的套话。",
        theme: "warm",
        sample: "💡 关键逻辑\n💡 潜在影响\n💡 延伸思考",
    },
    StylePreset {
        id: "academic",
        name: "学术严谨",
        emoji: "🎓",
        desc: "客观、结构化、少花哨符号",
        prompt: "请采用学术、客观、严谨的语气，减少 emoji 与花哨符号，突出论点、论据与结论，结构清晰、用词准确。",
        theme: "minimal",
        sample: "一、研究背景\n二、核心论点\n三、结论与局限",
    },
    StylePreset {
        id: "minimal",
        name: "极简要点",
        emoji: "⚡",
        desc: "只留最核心的要点，快速浏览",
        prompt: "请极度精简：只保留最核心的要点与结论，正文尽量短小精炼，删去冗余细节，适合快速浏览。",
        theme: "minimal",
        sample: "⚡ 核心结论\n⚡ 关键步骤\n⚡ 一句话总结",
    },
    StylePreset {
        id: "cute",
        name: "可爱治愈",
        emoji: "🧸",
        desc: "温柔可爱的语气，轻松愉快",
        prompt: "请用温柔、可爱、治愈的语气组织笔记，适当使用可爱系 emoji（如 🧸 ✨ 🌸 🍀 等），让读者读起来轻松愉快。",
        theme: "cute",
        sample: "🧸 今天讲什么呀\n✨ 好用的几个小技巧\n🌸 结尾的小确幸",
    },
    StylePreset {
        id: "cyber",
        name: "酷炫赛博",
        emoji: "🌶️",
        desc: "赛博朋克风，犀利有力",
        prompt: "请采用酷炫、赛博朋克的风格：用词犀利有力、节奏感强，配合 ⚡ 🖥️ 🌐 💾 等科技感符号，营造未来感与冲击力。",
        theme: "cool",
        sample: "🖥️ 接入\n⚡ 爆发\n🌐 升维\n💾 存档",
    },
    StylePreset {
        id: "meeting",
        name: "会议纪要",
        emoji: "📋",
        desc: "议题 → 结论 → 待办，便于执行",
        prompt: "请以会议纪要的形式整理：按「议题 → 讨论要点 → 结论/决议 → 待办事项」组织，条理清晰、便于执行。",
        theme: "minimal",
        sample: "📋 议题一\n　· 结论\n　· 待办",
    },
];

/// 按 id 查找预设。
pub fn preset_by_id(id: &str) -> Option<&'static StylePreset> {
    STYLE_PRESETS.iter().find(|p| p.id == id)
}

/// 当前预设对应的 PDF 主题 id；未选预设时默认 "cute"。
pub fn theme_for_preset(preset_id: Option<&str>) -> &'static str {
    preset_id
        .and_then(preset_by_id)
        .map(|p| p.theme)
        .unwrap_or("cute")
}
