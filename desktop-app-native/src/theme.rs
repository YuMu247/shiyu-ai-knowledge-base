//! 运行时主题：浅色/深色两套基础调色 + 用户可覆盖主色/背景色。
//! 集中管理配色与常用控件样式，供各视图复用，保证视觉一致。
//!
//! 当前调色板存于 thread_local（UI 单线程，安全），helper 函数内部读取，
//! 因此调用方签名不变。`apply()` 把调色板写入 egui 全局样式。
#![allow(dead_code)]

use std::cell::RefCell;

use egui::{Align2, Color32, CornerRadius, FontId, Margin, Shadow, Stroke};

use crate::state::Config;

/// 运行时调色板（纯颜色 + 标志，全部 Copy）。
#[derive(Clone, Copy, PartialEq)]
pub struct Palette {
    pub accent: Color32,
    pub accent_hover: Color32,
    pub accent_soft: Color32,
    pub accent_soft_active: Color32,
    pub bg: Color32,
    pub card: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub border: Color32,
    pub success: Color32,
    pub warning: Color32,
    pub danger: Color32,
    pub dark: bool,
    /// 是否设置了背景图片（影响中央面板底色是否半透明，让图片透出）。
    pub bg_image: bool,
    /// 卡片不透明度（0.4~1.0），实现毛玻璃质感。
    pub card_opacity: f32,
    pub workflow_opacity: f32,
    pub detail_opacity: f32,
    pub ai_opacity: f32,
    pub video_opacity: f32,
}

/// 主色预设：名称 + 主色 RGB。
pub const ACCENT_PRESETS: &[(&str, [u8; 3])] = &[
    ("靛蓝", [0x4F, 0x46, 0xE5]),
    ("蓝", [0x25, 0x69, 0xEB]),
    ("青", [0x0D, 0x94, 0x88]),
    ("紫", [0x93, 0x3E, 0xAE]),
    ("玫瑰", [0xE1, 0x1D, 0x48]),
    ("绿", [0x16, 0xA3, 0x4A]),
    ("琥珀", [0xD9, 0x77, 0x06]),
    ("石板", [0x47, 0x55, 0x69]),
];

impl Palette {
    pub const fn light() -> Self {
        Self {
            accent: Color32::from_rgb(0x4F, 0x46, 0xE5),
            accent_hover: Color32::from_rgb(0x43, 0x3C, 0xCA),
            accent_soft: Color32::from_rgb(0xEE, 0xF2, 0xFF),
            accent_soft_active: Color32::from_rgb(0xE0, 0xE7, 0xFF),
            bg: Color32::from_rgb(0xF5, 0xF6, 0xFA),
            card: Color32::from_rgb(0xFF, 0xFF, 0xFF),
            text: Color32::from_rgb(0x1F, 0x24, 0x30),
            muted: Color32::from_rgb(0x6B, 0x72, 0x80),
            border: Color32::from_rgb(0xE5, 0xE7, 0xEB),
            success: Color32::from_rgb(0x2E, 0xCC, 0x71),
            warning: Color32::from_rgb(0xF5, 0x9E, 0x0B),
            danger: Color32::from_rgb(0xEF, 0x44, 0x44),
            dark: false,
            bg_image: false,
            card_opacity: 0.9,
            workflow_opacity: 0.9,
            detail_opacity: 0.9,
            ai_opacity: 0.9,
            video_opacity: 0.9,
        }
    }

    pub fn dark() -> Self {
        Self {
            // 深色下主色提亮，保证与深底有足够对比度
            accent: Color32::from_rgb(0x81, 0x8C, 0xF8),
            accent_hover: Color32::from_rgb(0xA5, 0xB4, 0xFC),
            accent_soft: Color32::from_rgb(0x31, 0x26, 0x81),
            accent_soft_active: Color32::from_rgb(0x3B, 0x30, 0x96),
            bg: Color32::from_rgb(0x0F, 0x11, 0x17),
            card: Color32::from_rgb(0x1A, 0x1D, 0x27),
            text: Color32::from_rgb(0xE5, 0xE7, 0xEB),
            muted: Color32::from_rgb(0x9C, 0xA3, 0xAF),
            border: Color32::from_rgb(0x2A, 0x2E, 0x3A),
            success: Color32::from_rgb(0x34, 0xD3, 0x99),
            warning: Color32::from_rgb(0xFB, 0xBF, 0x24),
            danger: Color32::from_rgb(0xF8, 0x71, 0x71),
            dark: true,
            bg_image: false,
            card_opacity: 0.9,
            workflow_opacity: 0.9,
            detail_opacity: 0.9,
            ai_opacity: 0.9,
            video_opacity: 0.9,
        }
    }

    /// 用主色覆盖 accent，并据当前明暗自动派生 hover/soft/active。
    pub fn with_accent(mut self, accent: Color32) -> Self {
        self.accent = accent;
        self.accent_hover = if self.dark {
            mix(accent, Color32::WHITE, 0.15)
        } else {
            mix(accent, Color32::BLACK, 0.15)
        };
        self.accent_soft = mix(self.card, accent, 0.12);
        self.accent_soft_active = mix(self.card, accent, 0.22);
        self
    }

    /// 覆盖背景色（面板底）。
    pub fn with_bg(mut self, bg: Color32) -> Self {
        self.bg = bg;
        self
    }
}

/// 从用户配置构建调色板（主色/背景色/深色模式/背景图片标志）。
pub fn palette_from_config(cfg: &Config) -> Palette {
    let mut p = if cfg.dark_mode { Palette::dark() } else { Palette::light() };
    if let Some(c) = cfg.accent.as_deref().and_then(parse_hex) {
        p = p.with_accent(c);
    }
    if let Some(c) = cfg.bg_color.as_deref().and_then(parse_hex) {
        p = p.with_bg(c);
    }
    p.bg_image = cfg.bg_image.is_some() || cfg.bg_video.is_some();
    p.card_opacity = cfg.card_opacity.clamp(0.4, 1.0);
    p.workflow_opacity = cfg.workflow_opacity.clamp(0.4, 1.0);
    p.detail_opacity = cfg.detail_opacity.clamp(0.4, 1.0);
    p.ai_opacity = cfg.ai_opacity.clamp(0.4, 1.0);
    p.video_opacity = cfg.video_opacity.clamp(0.4, 1.0);
    p
}

fn parse_hex(s: &str) -> Option<Color32> {
    let s = s.trim().trim_start_matches('#');
    if s.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&s[0..2], 16).ok()?;
    let g = u8::from_str_radix(&s[2..4], 16).ok()?;
    let b = u8::from_str_radix(&s[4..6], 16).ok()?;
    Some(Color32::from_rgb(r, g, b))
}

/// Color32 → "#RRGGBB"。
pub fn to_hex(c: Color32) -> String {
    format!("#{:02X}{:02X}{:02X}", c.r(), c.g(), c.b())
}

fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()))
}

// ---- 当前调色板（thread_local，UI 单线程）----
thread_local! {
    static CUR: RefCell<Palette> = const { RefCell::new(Palette::light()) };
}

/// 设置当前调色板（helper 函数内部读取；`apply()` 会进一步写入 egui 全局样式）。
pub fn set_palette(p: Palette) {
    CUR.with(|c| *c.borrow_mut() = p);
}

fn cur() -> Palette {
    CUR.with(|c| *c.borrow())
}

// ---- 颜色访问器（供各视图直接用）----
pub fn accent() -> Color32 { cur().accent }
pub fn accent_hover() -> Color32 { cur().accent_hover }
pub fn accent_soft() -> Color32 { cur().accent_soft }
pub fn accent_soft_active() -> Color32 { cur().accent_soft_active }
pub fn bg() -> Color32 {
    let p = cur();
    if p.bg_image {
        // 设置了背景图时让面板底半透明，透出底层背景图。
        Color32::from_rgba_unmultiplied(p.bg.r(), p.bg.g(), p.bg.b(), 200)
    } else {
        p.bg
    }
}
pub fn card_color() -> Color32 { cur().card }
/// 卡片玻璃色：卡片底按 card_opacity 半透明，透出背景图/视频形成毛玻璃。
pub fn glass() -> Color32 { glass_with(cur().card_opacity) }
/// 按给定不透明度生成玻璃底色。
pub fn glass_with(alpha: f32) -> Color32 {
    let p = cur();
    let a = (alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
    Color32::from_rgba_unmultiplied(p.card.r(), p.card.g(), p.card.b(), a)
}
pub fn card_opacity() -> f32 { cur().card_opacity }
pub fn workflow_opacity() -> f32 { cur().workflow_opacity }
pub fn detail_opacity() -> f32 { cur().detail_opacity }
pub fn ai_opacity() -> f32 { cur().ai_opacity }
pub fn video_opacity() -> f32 { cur().video_opacity }
/// 顶部标题栏玻璃底色：卡片色半透明，融入背景/主题。
pub fn title_bar_fill() -> Color32 {
    let p = cur();
    Color32::from_rgba_unmultiplied(p.card.r(), p.card.g(), p.card.b(), 205)
}
pub fn text() -> Color32 { cur().text }
pub fn muted() -> Color32 { cur().muted }
pub fn border() -> Color32 { cur().border }
pub fn success() -> Color32 { cur().success }
pub fn warning() -> Color32 { cur().warning }
pub fn danger() -> Color32 { cur().danger }
pub fn is_dark() -> bool { cur().dark }

const BTN_RADIUS: u8 = 8;
const CARD_RADIUS: u8 = 12;

/// 应用主题：按当前调色板选择 Light/Dark 并设置全局 Visuals + Spacing。
pub fn apply(ctx: &egui::Context) {
    let p = cur();
    let theme = if p.dark { egui::Theme::Dark } else { egui::Theme::Light };
    ctx.set_theme(theme);
    ctx.style_mut_of(theme, |style| {
        style.visuals = visuals(p);
        style.spacing = spacing();
    });
}

fn visuals(p: Palette) -> egui::Visuals {
    let mut v = if p.dark { egui::Visuals::dark() } else { egui::Visuals::light() };
    v.panel_fill = p.bg;
    v.window_fill = p.card;
    v.extreme_bg_color = p.bg;
    // 输入框（TextEdit）底色单独区分：否则深色模式下与面板背景融为一体。
    v.text_edit_bg_color = Some(if p.dark {
        Color32::from_rgb(0x20, 0x24, 0x30)
    } else {
        Color32::from_rgb(0xFF, 0xFF, 0xFF)
    });
    v.faint_bg_color = p.accent_soft;
    v.code_bg_color = if p.dark {
        Color32::from_rgb(0x1F, 0x22, 0x2B)
    } else {
        Color32::from_rgb(0xF3, 0xF4, 0xF8)
    };
    v.override_text_color = Some(p.text);
    v.weak_text_color = Some(p.muted);
    // 选中高亮用半透明主色：拖选复制时文字仍可读，不会整块发蓝看不清。
    v.selection.bg_fill = Color32::from_rgba_unmultiplied(p.accent.r(), p.accent.g(), p.accent.b(), 52);
    v.selection.stroke = Stroke::new(1.0, p.accent);
    v.hyperlink_color = p.accent;
    v.window_corner_radius = CornerRadius::same(12);
    v.window_shadow = Shadow::NONE;

    let r = CornerRadius::same(BTN_RADIUS);
    // 常规交互控件：静止灰、hover 浅主色、按下更深的靛蓝。
    let inactive = if p.dark {
        Color32::from_rgb(0x2A, 0x2E, 0x3A)
    } else {
        Color32::from_rgb(0xEE, 0xF0, 0xF5)
    };
    let mk = |weak: Color32, fg: Color32, exp: f32| egui::style::WidgetVisuals {
        bg_fill: weak,
        weak_bg_fill: weak,
        // 交互控件加细描边：输入框/下拉/勾选更清晰，深色下不再隐形。
        bg_stroke: Stroke::new(1.0, p.border),
        corner_radius: r,
        fg_stroke: Stroke::new(1.0, fg),
        expansion: exp,
    };
    v.widgets.inactive = mk(inactive, p.text, 2.0);
    v.widgets.hovered = mk(p.accent_soft, p.text, 2.0);
    v.widgets.active = mk(p.accent_soft_active, p.text, 2.0);
    v.widgets.open = mk(p.accent_soft_active, p.text, 2.0);
    // 非交互（标签等）：透明、无边框。
    v.widgets.noninteractive = egui::style::WidgetVisuals {
        bg_fill: Color32::TRANSPARENT,
        weak_bg_fill: Color32::TRANSPARENT,
        bg_stroke: Stroke::NONE,
        corner_radius: r,
        fg_stroke: Stroke::new(1.0, p.text),
        expansion: 0.0,
    };
    v
}

fn spacing() -> egui::style::Spacing {
    let mut s = egui::style::Spacing::default();
    s.item_spacing = egui::vec2(8.0, 8.0);
    s.button_padding = egui::vec2(12.0, 6.0);
    s.interact_size = egui::vec2(32.0, 32.0);
    s.indent = 16.0;
    s
}

// ---- 常用控件 ----

/// 卡片 Frame：卡片底 + 细描边 + 圆角 + 内边距。
pub fn card() -> egui::Frame {
    let p = cur();
    egui::Frame::new()
        .fill(p.card)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(CARD_RADIUS))
        .inner_margin(Margin::same(14))
}

/// 中央内容面板 Frame：面板底 + 宽松内边距。
/// 设置了背景图片时用半透明底，让背景图透出（卡片仍为不透明）。
pub fn central_frame() -> egui::Frame {
    let p = cur();
    let fill = if p.bg_image {
        Color32::from_rgba_unmultiplied(p.bg.r(), p.bg.g(), p.bg.b(), 205)
    } else {
        p.bg
    };
    egui::Frame::new().fill(fill).inner_margin(Margin::same(16))
}

/// 区块标题：主色圆点 + 加粗标题（bold 字体家族）。
pub fn section_title(ui: &mut egui::Ui, text: &str) {
    let p = cur();
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(8.0, 16.0), egui::Sense::hover());
        ui.painter()
            .circle_filled(rect.left_center() + egui::vec2(4.0, 0.0), 2.5, p.accent);
        ui.label(
            egui::RichText::new(text)
                .size(15.0)
                .font(bold_font_id())
                .color(p.text),
        );
    });
}

/// bold 家族 FontId（egui 不合成加粗，标题/强调用 Inter SemiBold + MiSans Semibold）。
pub fn bold_font_id() -> egui::FontId {
    egui::FontId::new(15.0, egui::FontFamily::Name("bold".into()))
}

/// 指定字号的 bold 家族 FontId。
pub fn bold_font(size: f32) -> egui::FontId {
    egui::FontId::new(size, egui::FontFamily::Name("bold".into()))
}

/// 汉堡线稿徽标（与应用图标同款线性描边风，颜色随当前文字色）。
pub fn burger_badge(ui: &mut egui::Ui, size: f32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::hover());
    paint_burger(ui.painter(), rect, ui.visuals().text_color());
}

/// 在指定矩形内画汉堡线稿（线性描边风,与应用图标一致）。
pub fn paint_burger(painter: &egui::Painter, rect: egui::Rect, color: egui::Color32) {
    let s = rect.width() / 34.0;
    let cx = rect.center().x;
    let base_y = rect.top() + 7.0 * s;
    let l = cx - 11.0 * s;
    let r = cx + 11.0 * s;
    let stroke = Stroke::new(1.7 * s, color);
    // 上圆面包:拱形贝塞尔
    painter.add(egui::epaint::CubicBezierShape::from_points_stroke(
        [
            egui::pos2(l, base_y),
            egui::pos2(l, base_y - 11.0 * s),
            egui::pos2(r, base_y - 11.0 * s),
            egui::pos2(r, base_y),
        ],
        false,
        Color32::TRANSPARENT,
        stroke,
    ));
    // 芝麻点
    for (dx, dy) in [(-6.0, 1.5), (0.0, 0.0), (6.0, 1.2)] {
        painter.circle_filled(
            egui::pos2(cx + dx * s, base_y - 7.5 * s + dy * s),
            1.1 * s,
            color,
        );
    }
    // 生菜:两道波浪
    for (k, y0) in [(0usize, 2.0), (1, 5.5)] {
        let mut pts = Vec::new();
        for i in 0..=12 {
            let x = l + 2.0 * s + i as f32 * ((r - l - 4.0 * s) / 12.0);
            let y = base_y + (y0 + if (i + k) % 2 == 0 { 1.4 } else { 0.0 }) * s;
            pts.push(egui::pos2(x, y));
        }
        painter.add(egui::Shape::line(pts, stroke));
    }
    // 番茄:直线
    let ty = base_y + 8.2 * s;
    painter.line_segment(
        [egui::pos2(l + 2.0 * s, ty), egui::pos2(r - 2.0 * s, ty)],
        stroke,
    );
    // 肉饼:圆角矩形描边
    let py0 = base_y + 10.6 * s;
    let patty = egui::Rect::from_min_max(egui::pos2(l, py0), egui::pos2(r, py0 + 5.4 * s));
    painter.rect_stroke(
        patty,
        egui::CornerRadius::same((3.0 * s) as u8),
        stroke,
        egui::StrokeKind::Inside,
    );
    // 下圆面包:向下拱
    let by0 = py0 + 5.4 * s;
    painter.add(egui::epaint::CubicBezierShape::from_points_stroke(
        [
            egui::pos2(l, by0),
            egui::pos2(l, by0 + 6.5 * s),
            egui::pos2(r, by0 + 6.5 * s),
            egui::pos2(r, by0),
        ],
        false,
        Color32::TRANSPARENT,
        stroke,
    ));
}

/// 关键词 chip：主色浅底 + 主色文字的圆角标签。
pub fn chip(ui: &mut egui::Ui, text: &str) {
    let p = cur();
    egui::Frame::new()
        .fill(p.accent_soft)
        .corner_radius(CornerRadius::same(255))
        .inner_margin(Margin::symmetric(10, 4))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(text).color(p.accent).size(12.5));
        });
}

/// 主操作按钮（实心主色 + 白字，hover 加深）。返回是否被点击。
pub fn primary_button(ui: &mut egui::Ui, text: &str) -> bool {
    let p = cur();
    let font = FontId::proportional(14.0);
    let galley = ui
        .ctx()
        .fonts_mut(|f| f.layout_no_wrap(text.to_owned(), font.clone(), Color32::WHITE));
    let padding = egui::vec2(16.0, 8.0);
    let size = egui::vec2(
        galley.size().x + padding.x * 2.0,
        galley.size().y + padding.y * 2.0,
    );
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    let pressed = resp.is_pointer_button_down_on();
    let fill = if pressed || resp.hovered() {
        p.accent_hover
    } else {
        p.accent
    };
    // 按压微缩反馈（150ms 视觉节奏由 egui 帧间平滑呈现）
    let draw_rect = if pressed { rect.shrink(1.0) } else { rect };
    ui.painter()
        .rect_filled(draw_rect, CornerRadius::same(BTN_RADIUS), fill);
    ui.painter()
        .text(draw_rect.center(), Align2::CENTER_CENTER, text, font, Color32::WHITE);
    resp.clicked()
}

/// 标题栏菜单按钮：绘制线稿汉堡（与应用图标同款），替代依赖字形的 "☰"。
pub fn titlebar_burger_button(ui: &mut egui::Ui, hover_text: &str) -> bool {
    let p = cur();
    let desired = egui::vec2(38.0, 28.0);
    let (rect, resp) = ui.allocate_exact_size(desired, egui::Sense::click());
    let bg = if resp.hovered() {
        p.border
    } else {
        Color32::TRANSPARENT
    };
    if bg != Color32::TRANSPARENT {
        ui.painter().rect_filled(rect, CornerRadius::same(6), bg);
    }
    let icon_rect = egui::Rect::from_center_size(rect.center(), egui::vec2(20.0, 20.0));
    paint_burger(ui.painter(), icon_rect, p.text);
    resp.on_hover_text(hover_text).clicked()
}

/// 标题栏按钮：透明底、hover 出浅色圆角底，danger 时 hover 变红（关闭按钮）。
pub fn titlebar_button(ui: &mut egui::Ui, glyph: &str, hover_text: &str, danger: bool) -> bool {
    let p = cur();
    let desired = egui::vec2(38.0, 28.0);
    let (rect, resp) = ui.allocate_exact_size(desired, egui::Sense::click());
    let (bg, fg) = if resp.hovered() {
        if danger {
            (p.danger, Color32::WHITE)
        } else {
            (p.border, p.text)
        }
    } else {
        (Color32::TRANSPARENT, p.text)
    };
    if bg != Color32::TRANSPARENT {
        ui.painter().rect_filled(rect, CornerRadius::same(6), bg);
    }
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        glyph,
        FontId::proportional(15.0),
        fg,
    );
    resp.on_hover_text(hover_text).clicked()
}

/// 主色小色块（设置页预设选择）。选中时外圈用主文字色加粗描边。返回 Response 供调用方判断点击。
pub fn color_swatch(ui: &mut egui::Ui, color: Color32, selected: bool) -> egui::Response {
    let p = cur();
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(26.0, 26.0), egui::Sense::click());
    let ring = if selected { p.text } else { p.border };
    ui.painter().rect_filled(rect, CornerRadius::same(7), ring);
    ui.painter()
        .rect_filled(rect.shrink(2.0), CornerRadius::same(5), color);
    resp
}
