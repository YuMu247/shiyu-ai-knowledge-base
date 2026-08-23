//! 工作台（v0.6）：独立视图 —— 卡片墙 + 详情面板（文档流）+ 左栏精简工作流。
//!
//! 本模块自成一体，不依赖 / 不修改现有视图逻辑。接入点仅在 app.rs：
//! `View::Workbench` 变体、侧栏导航项「工作台」、`main_panel` 一个分支调
//! `self.workbench_view(ui)`、`wb: workbench::State` 字段并在 `new()` 初始化。
//! 以及 main.rs 的 `mod workbench;`。
//!
//! 说明 / 已知简化：
//! - 详情面板顶部滑下用 egui::Area + 自绘插值（简化实现，无缓动曲线）。
//! - 视频预览条为占位：封面缩略图 + 进度条 + 时间文本，点击文档流 [来源 mm:ss]
//!   胶囊会按 sec/总时长 百分比动画定位。不含真实播放器（方向二，本阶段不做）。
//! - 图片走后台线程 + 本模块自带纹理表（不占用 app.rs 的 textures 机制）。
//! - 分P批量提交 payload 与 app.rs `submit_batch_pages` 一致（已核对后端结构）。

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::thread;
use std::time::Duration;

use egui::{Align2, Color32, CornerRadius, Margin, RichText, Stroke};

use crate::app::{DocBlock, NoteCard, NoteDetail, SeriesOverview};
use crate::http::{BatchCreated, BatchStatus, Http, Page, ResolveResult};
use crate::images;
use crate::state::Config;

// ---------------- 工作台浅色调色板（仅本模块使用；不污染 theme.rs） ----------------
// 逐值对照 v0.6 原型 :root：
//   --bg:#F5F6F8 --card:#FFFFFF --card-hover:#F0F1F5 --line:#E7E9EF
//   --text:#141824 --text-2:#5A6478 --text-3:#9AA3B5
//   --accent:#4F46E5 --accent-soft:#EEF0FF --blue:#2563EB
//   --green:#16A34A --red:#DC2626 --orange:#EA580C

pub const WB_BG: Color32 = Color32::from_rgb(0xF5, 0xF6, 0xF8);

mod theme {
    use egui::{CornerRadius, FontId, Margin, Shadow, Stroke};

    pub fn bg() -> egui::Color32 { egui::Color32::from_rgb(0xF5, 0xF6, 0xF8) }
    pub fn card_color() -> egui::Color32 { egui::Color32::from_rgb(0xFF, 0xFF, 0xFF) }
    pub fn text() -> egui::Color32 { egui::Color32::from_rgb(0x14, 0x18, 0x24) }
    pub fn muted() -> egui::Color32 { egui::Color32::from_rgb(0x5A, 0x64, 0x78) }
    #[allow(dead_code)]
    pub fn faint() -> egui::Color32 { egui::Color32::from_rgb(0x9A, 0xA3, 0xB5) }
    pub fn border() -> egui::Color32 { egui::Color32::from_rgb(0xE7, 0xE9, 0xEF) }
    pub fn accent() -> egui::Color32 { egui::Color32::from_rgb(0x4F, 0x46, 0xE5) }
    pub fn accent_soft() -> egui::Color32 { egui::Color32::from_rgb(0xEE, 0xF0, 0xFF) }
    pub fn accent_soft_active() -> egui::Color32 { egui::Color32::from_rgb(0xE0, 0xE7, 0xFF) }
    pub fn success() -> egui::Color32 { egui::Color32::from_rgb(0x16, 0xA3, 0x4A) }
    pub fn warning() -> egui::Color32 { egui::Color32::from_rgb(0xDC, 0x77, 0x06) }
    pub fn danger() -> egui::Color32 { egui::Color32::from_rgb(0xDC, 0x26, 0x26) }
    pub fn blue() -> egui::Color32 { egui::Color32::from_rgb(0x25, 0x63, 0xEB) }

    pub fn bold_font(size: f32) -> FontId { FontId::new(size, egui::FontFamily::Name("bold".into())) }

    /// 白底大圆角卡片（原型 .card）：白底 + 细描边 + r20 + 柔和投影。
    pub fn card() -> egui::Frame {
        egui::Frame::new()
            .fill(card_color())
            .stroke(Stroke::new(1.0, border()))
            .corner_radius(CornerRadius::same(20))
            .inner_margin(Margin::same(14))
            .shadow(Shadow {
                offset: [0, 2],
                blur: 10,
                spread: 0,
                color: egui::Color32::from_rgba_unmultiplied(20, 24, 36, 12),
            })
    }
}

/// 把工作台 ui 的 Visuals 替换为浅色（只影响本视图，不污染全局 theme）。
fn apply_light_visuals(ui: &mut egui::Ui) {
    let mut v = egui::Visuals::light();
    v.panel_fill = theme::bg();
    v.window_fill = theme::card_color();
    v.extreme_bg_color = theme::bg();
    v.text_edit_bg_color = Some(Color32::from_rgb(0xFF, 0xFF, 0xFF));
    v.override_text_color = Some(theme::text());
    v.weak_text_color = Some(theme::muted());
    v.selection.bg_fill = theme::accent();
    v.selection.stroke = Stroke::new(1.0, theme::accent());
    v.hyperlink_color = theme::accent();
    v.window_corner_radius = CornerRadius::same(20);
    v.window_shadow = egui::Shadow::NONE;
    v.faint_bg_color = theme::accent_soft();
    v.code_bg_color = Color32::from_rgb(0xF3, 0xF4, 0xF8);
    let r = CornerRadius::same(10);
    let mk = |weak: Color32, fg: Color32, exp: f32| egui::style::WidgetVisuals {
        bg_fill: weak,
        weak_bg_fill: weak,
        bg_stroke: Stroke::new(1.0, theme::border()),
        corner_radius: r,
        fg_stroke: Stroke::new(1.0, fg),
        expansion: exp,
    };
    v.widgets.inactive = mk(theme::card_color(), theme::text(), 2.0);
    v.widgets.hovered = mk(theme::accent_soft(), theme::text(), 2.0);
    v.widgets.active = mk(theme::accent_soft_active(), theme::text(), 2.0);
    v.widgets.open = mk(theme::accent_soft_active(), theme::text(), 2.0);
    v.widgets.noninteractive = egui::style::WidgetVisuals {
        bg_fill: Color32::TRANSPARENT,
        weak_bg_fill: Color32::TRANSPARENT,
        bg_stroke: Stroke::NONE,
        corner_radius: r,
        fg_stroke: Stroke::new(1.0, theme::text()),
        expansion: 0.0,
    };
    *ui.visuals_mut() = v;
}


// ---------------- 后台事件 ----------------

enum WbEvent {
    NotesLoaded(Result<Vec<NoteCard>, String>),
    NoteLoaded(Result<NoteDetail, String>),
    SeriesLoaded(Result<SeriesOverview, String>),
    Resolved(Result<ResolveResult, String>),
    BatchCreated(Result<BatchCreated, String>),
    BatchPoll(BatchStatus),
    /// (纹理 key, 解码结果)。
    ImageLoaded(String, Result<egui::ColorImage, String>),
    /// ask 结果：(note_id, 回答)。
    AskResult(String, Result<AiAnswer, String>),
    /// 成本估算结果：(提交快照, 估算值)。
    CostEstimated(WbCostConfirm, serde_json::Value),
}

// ---------------- M3：AI 助手 / 知识之树 / 窄列 类型 ----------------

/// 一条对话消息。
#[derive(Clone)]
struct AiMsg {
    role: String, // "q" | "a"
    text: String,
    cost: Option<f32>, // 仅"a"消息：本次回答成本（人民币）
}

/// ask 接口返回解析结果。
#[derive(Clone)]
struct AiAnswer {
    answer: String,
    cost: Option<f32>,
}

/// 回答里的文本片段：[来源 mm:ss] 抽成可点击胶囊。
enum Seg {
    Text(String),
    Src(String, u32),
}

/// 全文阅读分组：标题 + 归入该标题的文档块。
#[derive(Clone)]
struct ReaderSection {
    heading: String,
    blocks: Vec<crate::app::DocBlock>,
}

/// 枯树枝干：每条为 4 个控制点（viewbox 坐标）。
const TRUNK_SEGMENTS: &[[(f32, f32); 4]] = &[
    // 主树干
    [(150.0, 14.0), (146.0, 60.0), (150.0, 120.0), (150.0, 470.0)],
    // 上部两支
    [(150.0, 70.0), (128.0, 88.0), (108.0, 102.0), (88.0, 112.0)],
    [(150.0, 84.0), (172.0, 100.0), (190.0, 110.0), (206.0, 118.0)],
    // 上部子支
    [(88.0, 112.0), (80.0, 122.0), (68.0, 130.0), (56.0, 136.0)],
    [(206.0, 118.0), (216.0, 126.0), (226.0, 132.0), (236.0, 138.0)],
    // 中部两支
    [(150.0, 160.0), (132.0, 176.0), (112.0, 188.0), (94.0, 196.0)],
    [(150.0, 172.0), (170.0, 186.0), (188.0, 196.0), (202.0, 204.0)],
    // 中部子支
    [(94.0, 196.0), (86.0, 206.0), (76.0, 214.0), (64.0, 220.0)],
    [(202.0, 204.0), (212.0, 212.0), (222.0, 218.0), (232.0, 224.0)],
    // 下部两支
    [(150.0, 250.0), (134.0, 264.0), (116.0, 274.0), (98.0, 282.0)],
    [(150.0, 258.0), (168.0, 272.0), (184.0, 282.0), (198.0, 288.0)],
    // 下部子支
    [(98.0, 282.0), (90.0, 292.0), (80.0, 300.0), (68.0, 306.0)],
    [(198.0, 288.0), (208.0, 296.0), (218.0, 302.0), (228.0, 308.0)],
    // 底部两支
    [(150.0, 330.0), (138.0, 342.0), (124.0, 350.0), (110.0, 356.0)],
    [(150.0, 336.0), (164.0, 348.0), (178.0, 356.0), (192.0, 360.0)],
    // 底部子支
    [(110.0, 356.0), (102.0, 366.0), (92.0, 372.0), (82.0, 378.0)],
    [(192.0, 360.0), (202.0, 368.0), (212.0, 374.0), (222.0, 380.0)],
];

/// 叶子位置（viewbox 坐标）。
const LEAF_SLOTS: &[(f32, f32)] = &[
    (150.0, 96.0), (120.0, 140.0), (185.0, 150.0), (95.0, 196.0), (200.0, 208.0),
    (150.0, 236.0), (75.0, 250.0), (220.0, 262.0), (130.0, 286.0), (180.0, 300.0),
    (60.0, 306.0), (250.0, 306.0), (105.0, 330.0), (210.0, 334.0), (150.0, 352.0),
    (80.0, 356.0), (235.0, 360.0), (170.0, 378.0), (120.0, 384.0), (200.0, 392.0),
    (60.0, 396.0), (254.0, 398.0), (140.0, 404.0), (185.0, 410.0), (105.0, 412.0),
    (228.0, 414.0), (160.0, 420.0), (95.0, 420.0), (205.0, 422.0), (132.0, 426.0),
];

// ---------------- 本地任务条（左栏工作流轮询用） ----------------

#[derive(Clone)]
struct TaskItem {
    index: u32,
    part: String,
    status: String,
    progress: f32,
    msg: String,
    title: String,
}

// ---------------- 状态 ----------------

pub struct State {
    http: Http,
    tx: Sender<WbEvent>,
    rx: Receiver<WbEvent>,

    // 调试截图（SHIYU_AUTOVIEW=workbench）：1.2s/5.0s 两次截帧 → 卡片墙+树 / 详情+窄列+AI 卡
    debug_autoview: bool,
    debug_opened: bool,
    debug_asked: bool,
    debug_start: std::time::Instant,

    // 卡片墙
    notes: Vec<NoteCard>,
    notes_loading: bool,
    notes_error: Option<String>,
    notes_loaded: bool,

    // 筛选 / 搜索
    search: String,
    filter: String, // all / series / single

    // 详情面板
    active_id: Option<String>,
    active: Option<NoteDetail>,
    active_loading: bool,
    active_error: Option<String>,
    series: Option<SeriesOverview>,
    active_page: usize,

    // 视频预览条（占位）：seek_target = 目标秒，seek_display = 动画进度。
    seek_target: f32,
    seek_display: f32,

    // 封面 / 图片纹理（本模块自带，与 app.rs 解耦）
    textures: HashMap<String, egui::TextureHandle>,
    img_requested: HashSet<String>,
    img_failed: HashSet<String>,

    // 左栏工作流
    wf_url: String,
    wf_resolve: Option<ResolveResult>,
    wf_resolving: bool,
    wf_resolve_error: Option<String>,
    wf_pages_checked: Vec<bool>,
    wf_submitting: bool,
    wf_batch_error: Option<String>,
    wf_batch_id: Option<String>,
    wf_batch_title: String,
    wf_batch_jobs: Vec<TaskItem>,

    // 详情面板滑入滑出动画（0..1）
    detail_open: bool,
    detail_slide: f32,

    // 右列 AI 助手卡滑入滑出动画（0..1；0=树常驻，1=AI 卡完全滑入）
    ai_slide: f32,
    // AI 对话
    ai_input: String,
    ai_log: Vec<AiMsg>,
    ai_asking: bool,
    ai_overview_open: bool,
    // 详情面板 tabs：0=总览 / 1=思维导图 / 2=全文（原窄列内容并入 tabs）。
    detail_tab: usize,
    // 思维导图 tab 交互
    mid_mm_selected: Option<usize>,
    // 全文 tab 折叠章节
    mid_reader_open_idx: HashSet<usize>,
    // 左栏底部「设置 / AI 设置」→ 置位，app.rs 检测后打开对应弹窗。
    open_settings: bool,
    open_ai_settings: bool,
    // 工具栏动作意图（app.rs 消费并执行：删除/导出/发布），重新生成在本模块内完成。
    action: Option<WbAction>,
    // 左栏「一键提交」前的成本确认弹窗（复用后端 cost-estimate 接口）。
    cost_confirm: Option<WbCostConfirm>,
    // 待二次确认删除的笔记 id（弹窗确认后向上层发 WbAction::Delete）。
    confirm_delete_id: Option<String>,
    // 布局：中列（详情面板 overlay）与右列（AI 卡 overlay）的分配区域
    mid_rect: egui::Rect,
    right_rect: egui::Rect,
}

/// 工作台向上层（app.rs）发出的用户动作意图。
pub enum WbAction {
    /// 发布/导出：携带 note_id 与标题。
    Publish(String, String),
    Export(String, String),
    /// 删除：仅需 note_id。
    Delete(String),
}

/// 成本确认弹窗快照（复用后端 /api/jobs/cost-estimate + CostConfirm 思路）。
#[derive(Clone)]
struct WbCostConfirm {
    url: String,
    title: String,
    bvid: String,
    pages: Vec<serde_json::Value>,
    est: serde_json::Value,
}

impl State {
    pub fn new(http: Http) -> Self {
        let (tx, rx) = channel::<WbEvent>();
        State {
            http,
            tx,
            rx,
            notes: Vec::new(),
            notes_loading: false,
            notes_error: None,
            notes_loaded: false,
            search: String::new(),
            filter: "all".to_string(),
            active_id: None,
            active: None,
            active_loading: false,
            active_error: None,
            series: None,
            active_page: 0,
            seek_target: 0.0,
            seek_display: 0.0,
            textures: HashMap::new(),
            img_requested: HashSet::new(),
            img_failed: HashSet::new(),
            wf_url: String::new(),
            wf_resolve: None,
            wf_resolving: false,
            wf_resolve_error: None,
            wf_pages_checked: Vec::new(),
            wf_submitting: false,
            wf_batch_error: None,
            wf_batch_id: None,
            wf_batch_title: String::new(),
            wf_batch_jobs: Vec::new(),
            detail_open: false,
            detail_slide: 0.0,
            ai_slide: 0.0,
            ai_input: String::new(),
            ai_log: Vec::new(),
            ai_asking: false,
            ai_overview_open: true,
            detail_tab: 0,
            mid_mm_selected: None,
            mid_reader_open_idx: HashSet::new(),
            mid_rect: egui::Rect::ZERO,
            right_rect: egui::Rect::ZERO,
            open_settings: false,
            open_ai_settings: false,
            action: None,
            cost_confirm: None,
            confirm_delete_id: None,
            debug_autoview: std::env::var("SHIYU_AUTOVIEW").as_deref() == Ok("workbench"),
            debug_opened: false,
            debug_asked: false,
            debug_start: std::time::Instant::now(),
        }
    }

    /// 左栏「设置 / AI 设置」被点击后，app.rs 在每次渲染后调用以打开对应弹窗。
    pub fn take_open_settings(&mut self) -> bool {
        let v = self.open_settings;
        self.open_settings = false;
        v
    }

    /// 是否请求打开 AI 设置弹窗。
    pub fn take_open_ai_settings(&mut self) -> bool {
        let v = self.open_ai_settings;
        self.open_ai_settings = false;
        v
    }

    /// 取走一个待上层执行的动作（删除/导出/发布）。
    pub fn take_action(&mut self) -> Option<WbAction> {
        self.action.take()
    }

    /// 供上层删除/发布后同步刷新卡片墙（也作为本模块的加载入口）。
    pub fn reload_notes(&mut self) {
        if self.notes_loading {
            return;
        }
        self.notes_loaded = false;
        self.notes_error = None;
        self.notes_loading = true;
        let http = self.http.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let r = http
                .get_json("/api/notes")
                .and_then(|b| parse_notes(&b));
            let _ = tx.send(WbEvent::NotesLoaded(r));
        });
    }

    // ---------------- 顶层渲染入口 ----------------

    pub fn show(&mut self, ui: &mut egui::Ui) {
        // 工作台整体浅色：覆盖 app 的深色 Visuals，仅影响本视图。
        apply_light_visuals(ui);
        self.drain(ui.ctx());

        // 首次进入（或强制重载后）拉取卡片墙
        if !self.notes_loaded && !self.notes_loading && self.notes_error.is_none() {
            self.reload_notes();
        }

        // 调试：SHIYU_AUTOVIEW=workbench 时，8 秒后自动打开第一条笔记（配合 SHIYU_SHOT 截帧：
        // 第 1 帧=卡片墙+树(idle)，第 3 帧=详情+窄列+AI 卡）。
        if self.debug_autoview {
            if self.notes_error.is_some() && !self.notes_loading && !self.notes_loaded {
                self.reload_notes(); // 后端启动慢：自动重试直到拉通
            }
            if !self.debug_opened && self.notes_loaded && !self.notes.is_empty()
                && self.debug_start.elapsed().as_secs_f32() > 8.0
                && self.active.is_none() && self.active_id.is_none()
            {
                let card = self.notes[0].clone();
                self.open_note(&card);
                self.debug_opened = true;
            }
            // 9.5s 自动提问（真实 ask 调用）→ 第三帧可截到真实 AI 回答
            if self.debug_opened && !self.debug_asked
                && self.debug_start.elapsed().as_secs_f32() > 9.5
            {
                self.debug_asked = true;
                self.ai_input = "营销里客户关系怎么管？一句话".into();
                self.ai_ask();
            }
        }

        // 动画 / 加载中持续重绘（若非 busy，以下动画收敛后自会停止调度，空闲帧零重绘）。
        if self.notes_loading || self.active_loading || self.wf_resolving || self.wf_submitting || self.ai_asking {
            ui.ctx().request_repaint_after(Duration::from_millis(120));
        }
        // 详情面板滑入滑出（0..1）：阻尼收敛，结束后 snap 到目标并停止 repaint。
        let target = if self.detail_open { 1.0 } else { 0.0 };
        let diff = target - self.detail_slide;
        if diff.abs() > 0.004 {
            self.detail_slide += diff * 0.28;
            if self.detail_slide.abs() < 0.004 {
                self.detail_slide = 0.0;
            }
            ui.ctx().request_repaint_after(Duration::from_millis(16));
        } else if self.detail_slide != target {
            self.detail_slide = target;
            if !self.detail_open && self.active.is_some() {
                // 滑出完成 → 清空详情数据
                self.active = None;
                self.series = None;
                self.active_id = None;
                self.active_page = 0;
                self.detail_tab = 0;
                self.seek_target = 0.0;
                self.seek_display = 0.0;
            }
        }
        // AI 助手卡滑入滑出（0..1）
        let ai_target = if self.detail_open { 1.0 } else { 0.0 };
        let adiff = ai_target - self.ai_slide;
        if adiff.abs() > 0.004 {
            self.ai_slide += adiff * 0.28;
            if self.ai_slide.abs() < 0.004 {
                self.ai_slide = 0.0;
            }
            ui.ctx().request_repaint_after(Duration::from_millis(16));
        } else if self.ai_slide != ai_target {
            self.ai_slide = ai_target;
        }
        // 预览条动画
        let seek_diff = self.seek_target - self.seek_display;
        if seek_diff.abs() > 0.08 {
            self.seek_display += seek_diff * 0.22;
            ui.ctx().request_repaint_after(Duration::from_millis(16));
        } else if self.seek_display != self.seek_target {
            self.seek_display = self.seek_target;
        }

        self.split(ui);

        // 右列 AI 助手卡 overlay（从右滑入，覆盖知识之树）
        if self.ai_slide > 0.01 {
            self.ai_card_overlay(ui.ctx(), self.right_rect);
        }
        // 详情面板 overlay（只盖中列区域）
        if self.detail_open || self.detail_slide > 0.02 {
            self.detail_panel(ui.ctx(), self.mid_rect);
        }

        // 删除二次确认弹窗（浅色大圆角）
        if self.confirm_delete_id.is_some() {
            self.delete_confirm_dialog(ui.ctx());
        }
        // 左栏「一键提交」成本确认弹窗
        if self.cost_confirm.is_some() {
            self.cost_confirm_dialog(ui.ctx());
        }
    }

    // ---------------- 弹窗：删除二次确认 / 成本确认 ----------------

    fn delete_confirm_dialog(&mut self, ctx: &egui::Context) {
        let Some(id) = self.confirm_delete_id.clone() else {
            return;
        };
        let title = self
            .active
            .as_ref()
            .filter(|d| d.entry.id == id)
            .map(|d| d.entry.title.clone())
            .unwrap_or_default();
        let mut close = false;
        let mut confirmed = false;
        egui::Window::new("wb_delete_confirm")
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .collapsible(false)
            .resizable(false)
            .title_bar(false)
            .frame(
                egui::Frame::new()
                    .fill(theme::card_color())
                    .stroke(Stroke::new(1.0, theme::border()))
                    .corner_radius(CornerRadius::same(18))
                    .inner_margin(Margin::same(20)),
            )
            .show(ctx, |ui| {
                ui.set_min_width(340.0);
                ui.label(RichText::new("删除笔记").strong().size(15.0));
                ui.add_space(6.0);
                ui.label(
                    RichText::new(format!("确认删除《{}》？此操作不可恢复。", zh(&title)))
                        .size(12.5)
                        .color(theme::muted()),
                );
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    if ui.button("取消").clicked() {
                        close = true;
                    }
                    if ui
                        .add(
                            egui::Button::new(RichText::new("确认删除").color(Color32::WHITE))
                                .fill(theme::danger()),
                        )
                        .clicked()
                    {
                        confirmed = true;
                    }
                });
            });
        if close {
            self.confirm_delete_id = None;
        }
        if confirmed {
            self.confirm_delete_id = None;
            self.action = Some(WbAction::Delete(id));
        }
    }

    /// 左栏「一键提交」成本确认弹窗（复用后端 /api/jobs/cost-estimate 思路）。
    fn cost_confirm_dialog(&mut self, ctx: &egui::Context) {
        let Some(cc) = self.cost_confirm.clone() else {
            return;
        };
        let est = &cc.est;
        let cny = est.get("cny").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let peak = est.get("peak").and_then(|v| v.as_bool()).unwrap_or(false);
        let peak_text = est.get("peak_text").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let n_blocks = est.get("n_blocks").and_then(|v| v.as_i64()).unwrap_or(0);
        let in_tok = est.get("tokens").and_then(|t| t.get("input")).and_then(|v| v.as_i64()).unwrap_or(0);
        let out_tok = est.get("tokens").and_then(|t| t.get("output")).and_then(|v| v.as_i64()).unwrap_or(0);
        let jobs = est.get("jobs").and_then(|v| v.as_i64()).unwrap_or(1);
        let mut close = false;
        let mut confirmed = false;
        egui::Window::new("wb_cost_confirm")
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .collapsible(false)
            .resizable(false)
            .title_bar(false)
            .frame(
                egui::Frame::new()
                    .fill(theme::card_color())
                    .stroke(Stroke::new(1.0, theme::border()))
                    .corner_radius(CornerRadius::same(18))
                    .inner_margin(Margin::same(20)),
            )
            .show(ctx, |ui| {
                ui.set_min_width(360.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("💰").size(22.0));
                    ui.label(RichText::new("确认 AI 总结成本").strong().size(15.0));
                });
                ui.add_space(8.0);
                ui.label(format!("预计花费 **¥{:.2}**（{}）", cny, peak_text));
                ui.label(
                    RichText::new(format!(
                        "约 {n_blocks} 个文本片段 · 输入约 {}k / 输出约 {}k token · {jobs} 个任务",
                        in_tok / 1000,
                        out_tok / 1000,
                    ))
                    .size(12.0)
                    .color(theme::muted()),
                );
                ui.add_space(4.0);
                ui.label(
                    RichText::new(if peak {
                        "当前为高峰时段(9:00-12:00 / 14:00-18:00),价格为高峰价。"
                    } else {
                        "当前为空闲时段,享受半价。"
                    })
                    .size(11.5)
                    .color(theme::muted()),
                );
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    if ui.button("取消").clicked() {
                        close = true;
                    }
                    if ui
                        .add(
                            egui::Button::new(RichText::new("确认开始").color(Color32::WHITE))
                                .fill(theme::accent()),
                        )
                        .clicked()
                    {
                        confirmed = true;
                    }
                });
            });
        if close {
            self.cost_confirm = None;
        }
        if confirmed {
            self.cost_confirm = None;
            self.wf_submit_confirm(cc);
        }
    }

    // ---------------- 事件处理 ----------------

    fn drain(&mut self, ctx: &egui::Context) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                WbEvent::NotesLoaded(r) => {
                    self.notes_loading = false;
                    match r {
                        Ok(n) => {
                            self.notes = n;
                            self.notes_error = None;
                            self.notes_loaded = true;
                        }
                        Err(e) => {
                            self.notes_loaded = true; // 避免死循环重试；用户可点重载
                            self.notes_error = Some(e);
                        }
                    }
                }
                WbEvent::NoteLoaded(r) => {
                    self.active_loading = false;
                    match r {
                        Ok(d) => {
                            self.active_error = None;
                            self.active = Some(d);
                            // 首次进入该笔记时，AI 助手给一条欢迎语
                            if self.ai_log.is_empty() {
                                let t = self.active.as_ref().map(|x| x.entry.title.clone()).unwrap_or_default();
                                let kind = self.active.as_ref().map(|x| x.entry.kind.clone()).unwrap_or_default();
                                let greet = if kind == "series" {
                                    format!("你好！已关联系列《{}》。可询问本系列相关问题，或让我替你记录笔记。", t)
                                } else {
                                    format!("你好！已关联《{}》。可询问本内容相关问题，或让我替你记录笔记。", t)
                                };
                                self.ai_log.push(AiMsg { role: "a".into(), text: greet, cost: None });
                            }
                        }
                        Err(e) => self.active_error = Some(e),
                    }
                }
                WbEvent::SeriesLoaded(r) => {
                    match r {
                        Ok(s) => self.series = Some(s),
                        Err(_) => self.series = None,
                    }
                }
                WbEvent::Resolved(r) => {
                    self.wf_resolving = false;
                    match r {
                        Ok(res) => {
                            self.wf_resolve_error = None;
                            self.wf_pages_checked = vec![true; res.pages.len()];
                            self.wf_batch_id = None;
                            self.wf_batch_jobs.clear();
                            self.wf_batch_error = None;
                            self.wf_resolve = Some(res);
                        }
                        Err(e) => self.wf_resolve_error = Some(e),
                    }
                }
                WbEvent::BatchCreated(r) => {
                    self.wf_submitting = false;
                    match r {
                        Ok(b) => {
                            self.wf_batch_error = None;
                            self.wf_batch_id = Some(b.batch_id.clone());
                            self.wf_batch_jobs = b
                                .jobs
                                .iter()
                                .map(|j| TaskItem {
                                    index: j.index,
                                    part: j.part.clone(),
                                    status: "pending".into(),
                                    progress: 0.0,
                                    msg: "排队中".into(),
                                    title: String::new(),
                                })
                                .collect();
                            let batch_id = b.batch_id.clone();
                            self.start_batch_poll(batch_id);
                        }
                        Err(e) => self.wf_batch_error = Some(e),
                    }
                }
                WbEvent::BatchPoll(st) => {
                    self.wf_batch_jobs = st
                        .jobs
                        .iter()
                        .map(|j| TaskItem {
                            index: j.index,
                            part: j.part.clone(),
                            status: j.status.clone(),
                            progress: j.progress,
                            msg: j.msg.clone(),
                            title: j.title.clone(),
                        })
                        .collect();
                }
                WbEvent::ImageLoaded(key, r) => {
                    match r {
                        Ok(img) => {
                            let tex = ctx.load_texture(key.clone(), img, egui::TextureOptions::LINEAR);
                            self.textures.insert(key.clone(), tex);
                            self.img_requested.remove(&key);
                        }
                        Err(_) => {
                            self.img_failed.insert(key.clone());
                            self.img_requested.remove(&key);
                        }
                    }
                }
                WbEvent::AskResult(note_id, r) => {
                    // 过期响应忽略（用户已切到其它笔记）
                    if self.active_id.as_deref() != Some(note_id.as_str()) {
                        continue;
                    }
                    self.ai_asking = false;
                    let msg = match r {
                        Ok(ans) => AiMsg { role: "a".into(), text: ans.answer, cost: ans.cost },
                        Err(e) => {
                            let friendly = if e.contains("HTTP 400") || e.contains("api_key") || e.contains("API Key") {
                                "未配置 AI Key，请到 设置/AI 设置 填写".to_string()
                            } else {
                                format!("回答失败：{e}")
                            };
                            AiMsg { role: "a".into(), text: friendly, cost: None }
                        }
                    };
                    self.ai_log.push(msg);
                }
                WbEvent::CostEstimated(snapshot, est) => {
                    self.cost_confirm = Some(WbCostConfirm { est, ..snapshot });
                }
            }
        }
    }

    // ---------------- 数据加载 ----------------

    fn load_note(&mut self, id: String) {
        self.active_id = Some(id.clone());
        self.active_loading = true;
        self.active_error = None;
        self.seek_target = 0.0;
        self.seek_display = 0.0;
        // 切换笔记 → 清空 / 重置 AI 对话与窄列状态（ask 围绕当前笔记）
        self.reset_m3_context();
        let http = self.http.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let r = http
                .get_json(&format!("/api/notes/{id}"))
                .and_then(|b| parse_detail(&b));
            let _ = tx.send(WbEvent::NoteLoaded(r));
        });
    }

    fn load_overview(&mut self, sid: String) {
        let http = self.http.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let r = http
                .get_json(&format!("/api/series/{sid}/overview"))
                .and_then(|b| parse_overview(&b));
            let _ = tx.send(WbEvent::SeriesLoaded(r));
        });
    }

    fn open_note(&mut self, card: &NoteCard) {
        self.detail_open = true;
        self.load_note(card.id.clone());
        if card.kind == "series" {
            if let Some(s) = &card.series {
                self.load_overview(s.id.clone());
            }
        }
    }

    fn close_detail(&mut self) {
        self.detail_open = false;
    }

    /// 重新生成当前笔记：重新拉取详情 + 重置 AI 概览（触发后台 /api/notes/{id} 重建概要）。
    fn regen_active(&mut self) {
        let Some(id) = self.active_id.clone() else {
            return;
        };
        self.load_note(id);
    }

    /// 切换笔记时重置 AI 对话 / 详情 tabs 交互状态（ask 围绕当前笔记）。
    fn reset_m3_context(&mut self) {
        self.ai_log.clear();
        self.ai_input.clear();
        self.ai_asking = false;
        self.ai_overview_open = true;
        self.detail_tab = 0;
        self.mid_mm_selected = None;
        self.mid_reader_open_idx.clear();
    }

    // ---------------- 右列：知识之树（常驻，未选中笔记） ----------------

    fn tree_card(&mut self, ui: &mut egui::Ui, h: f32) {
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new("知识之树").strong().size(15.0));
            });
            ui.label(RichText::new("每片叶子 = 一个知识点").color(theme::muted()).size(12.0));
            ui.add_space(4.0);
            // 画树区域：给下方计数 + 图例预留空间，保证不被截断
            let reserve = 150.0;
            let draw_h = (h - reserve).max(140.0);
            let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), draw_h), egui::Sense::hover());
            self.paint_tree(ui.painter(), rect);
            ui.add_space(6.0);
            // 计数（原型 .tree-cap）
            let n = self.notes.len();
            ui.vertical_centered(|ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("已生长").color(theme::muted()).size(12.0));
                    ui.label(RichText::new(format!("{n}")).strong().size(13.5).color(theme::accent()));
                    ui.label(RichText::new("/ 上限 30 片").color(theme::muted()).size(12.0));
                    if n > 30 {
                        ui.label(RichText::new(format!("+{}", n - 30)).size(12.5).strong().color(theme::warning()));
                    }
                });
            });
            ui.add_space(6.0);
            // 四色图例
            ui.horizontal_wrapped(|ui| {
                for (color, label) in [(leaf_gold(), "历史"), (leaf_blue(), "AI"), (leaf_purple(), "营销"), (leaf_orange(), "书")] {
                    ui.horizontal(|ui| {
                        let (r, _) = ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
                        ui.painter().circle_filled(r.center(), 4.0, color);
                        ui.label(RichText::new(label).size(12.0).color(theme::muted()));
                    });
                }
            });
        });
    }

    /// 用 painter 画枯树：枝干（cubic）+ 叶/种子圆点。整体居中、按卡内区域缩放，不越界。
    fn paint_tree(&self, painter: &egui::Painter, rect: egui::Rect) {
        const VB_LEFT: f32 = 40.0;
        const VB_TOP: f32 = 8.0;
        const VB_W: f32 = 230.0;
        const VB_H: f32 = 480.0;
        // 留白：上下左右各让出一点，避免贴边
        let pad = egui::vec2(rect.width() * 0.04, rect.height() * 0.04);
        let inner = rect.shrink2(pad);
        let scale = (inner.width() / VB_W).min(inner.height() / VB_H);
        let view = egui::Rect::from_center_size(inner.center(), egui::vec2(VB_W * scale, VB_H * scale));
        let sx = |x: f32| view.left() + (x - VB_LEFT) * scale;
        let sy = |y: f32| view.top() + (y - VB_TOP) * scale;

        // 枝干：浅灰细描边，避免形成色块
        let branch_color = Color32::from_rgb(0x94, 0xA3, 0xB8);
        let sw = Stroke::new((1.8 * scale).clamp(1.2, 2.4), branch_color);
        for seg in TRUNK_SEGMENTS {
            let pts = [
                egui::pos2(sx(seg[0].0), sy(seg[0].1)),
                egui::pos2(sx(seg[1].0), sy(seg[1].1)),
                egui::pos2(sx(seg[2].0), sy(seg[2].1)),
                egui::pos2(sx(seg[3].0), sy(seg[3].1)),
            ];
            painter.add(egui::epaint::CubicBezierShape::from_points_stroke(
                pts, false, Color32::TRANSPARENT, sw,
            ));
        }
        // 叶子：<=30 片着色（按 category 四色），其余为浅灰虚线种子位
        let n = self.notes.len();
        let shown = n.min(LEAF_SLOTS.len());
        for (i, &(lx, ly)) in LEAF_SLOTS.iter().enumerate() {
            let c = egui::pos2(sx(lx), sy(ly));
            if i < shown {
                let color = leaf_color_for(&self.notes[i].category);
                let r = (6.5 * scale).clamp(3.5, 7.5);
                painter.circle_filled(c, r, color);
            } else {
                let r = (5.5 * scale).clamp(3.0, 6.0);
                painter.circle_stroke(c, r, Stroke::new(1.0, Color32::from_rgb(0xCB, 0xD5, 0xE1)));
            }
        }
        // 超过上限的「＋N」：放在树区底部中央
        if n > LEAF_SLOTS.len() {
            painter.text(
                egui::pos2(view.center().x, view.bottom() - 8.0),
                Align2::CENTER_BOTTOM,
                format!("+{}", n - LEAF_SLOTS.len()),
                egui::FontId::proportional(13.0),
                theme::warning(),
            );
        }
    }

    // ---------------- 右列：AI 助手卡（选中笔记后滑入） ----------------

    fn ai_card_overlay(&mut self, ctx: &egui::Context, rect: egui::Rect) {
        let w = rect.width();
        let x = rect.left() + (1.0 - self.ai_slide.clamp(0.0, 1.0)) * w;
        let pos = egui::pos2(x, rect.top());
        egui::Area::new(egui::Id::new("wb_ai"))
            .fixed_pos(pos)
            .constrain(false)
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(theme::card_color())
                    .stroke(Stroke::new(1.0, theme::border()))
                    .corner_radius(CornerRadius::same(20))
                    .inner_margin(Margin::same(0))
                    .shadow(egui::Shadow { offset: [0, 6], blur: 24, spread: 0, color: Color32::from_rgba_unmultiplied(20, 24, 36, 24) })
                    .show(ui, |ui| {
                        ui.set_width(w);
                        ui.set_height(rect.height());
                        self.ai_content(ui);
                    });
            });
    }

    fn ai_content(&mut self, ui: &mut egui::Ui) {
        let w = ui.available_width();
        let det = self.active.clone();
        let kind = match &det {
            Some(d) => d.entry.kind.clone(),
            None => "single".to_string(),
        };
        // 头部
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(egui::vec2(26.0, 26.0), egui::Sense::hover());
            ui.painter().rect_filled(r, CornerRadius::same(8), theme::accent());
            ui.painter().text(r.center(), Align2::CENTER_CENTER, "AI", egui::FontId::proportional(12.0), Color32::WHITE);
            ui.label(RichText::new(format!("AI 助手 · {}", if kind == "series" { "系列" } else { "知识" })).size(15.0).strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button("×").on_hover_text("关闭").clicked() {
                    self.close_detail();
                }
            });
        });
        ui.label(
            RichText::new(format!(
                "对话范围：当前所选{} · Notebook Assistant",
                if kind == "series" { "系列（自动含全部分P）" } else { "知识库条目" }
            ))
            .color(theme::muted())
            .size(11.0),
        );
        ui.separator();
        ui.add_space(4.0);

        // 对话区（滚动，上限 190）
        egui::ScrollArea::vertical()
            .id_salt("wb_ai_chat")
            .max_height(190.0)
            .stick_to_bottom(true)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.set_width(w - 24.0);
                let log = self.ai_log.clone();
                if log.is_empty() && !self.ai_asking {
                    ui.vertical_centered(|ui| {
                        ui.add_space(24.0);
                        if det.is_none() {
                            ui.label(RichText::new("正在加载笔记…").color(theme::muted()).size(12.0));
                        } else {
                            ui.label(RichText::new("已关联本知识库，试试提问吧").color(theme::muted()).size(12.0));
                            ui.label(RichText::new("例如：本视频的核心结论是什么？").color(theme::muted()).size(11.0));
                        }
                    });
                }
                for m in &log {
                    self.ai_bubble(ui, m, w - 24.0);
                }
                if self.ai_asking {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(RichText::new("思考中…").color(theme::muted()).size(11.5));
                    });
                }
            });
        ui.add_space(6.0);

        // AI 概况
        if let Some(d) = &det {
            self.ai_overview(ui, d, w - 24.0);
        }

        // 输入框 + 发送
        ui.add_space(6.0);
        let editing_w = (w - 82.0).max(110.0);
        ui.horizontal(|ui| {
            let send = ui.add(
                egui::TextEdit::singleline(&mut self.ai_input)
                    .hint_text("针对当前知识提问…")
                    .desired_width(editing_w),
            );
            let enter = send.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let btn = ui.add_enabled(
                !self.ai_asking && !self.ai_input.trim().is_empty(),
                egui::Button::new(RichText::new("发送").color(Color32::WHITE))
                    .fill(theme::accent())
                    .min_size(egui::vec2(64.0, 28.0)),
            );
            if btn.clicked() || enter {
                self.ai_ask();
            }
        });
        ui.label(RichText::new("按 Enter 发送 · 对话围绕当前笔记").color(theme::muted()).size(10.5));
    }

    fn ai_bubble(&mut self, ui: &mut egui::Ui, m: &AiMsg, w: f32) {
        if m.role == "q" {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                egui::Frame::new()
                    .fill(theme::accent())
                    .corner_radius(CornerRadius::same(12))
                    .inner_margin(Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.add(egui::Label::new(RichText::new(zh(&m.text)).color(Color32::WHITE).size(13.0)).wrap());
                    });
            });
            ui.add_space(2.0);
            return;
        }
        egui::Frame::new()
            .fill(theme::bg())
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::symmetric(10, 8))
            .show(ui, |ui| {
                ui.set_width(w - 16.0);
                let text = m.text.clone();
                self.render_answer_wrap(ui, &text);
                if let Some(c) = m.cost {
                    ui.add_space(4.0);
                    ui.label(RichText::new(format!("本次回答约 ¥{:.4}", c)).color(theme::muted()).size(10.5));
                }
            });
        ui.add_space(4.0);
    }

    /// 把回答切段渲染：文本 + 可点击 [来源 mm:ss] 胶囊。
    fn render_answer_wrap(&mut self, ui: &mut egui::Ui, text: &str) {
        let segs = parse_answer_segs(text);
        ui.horizontal_wrapped(|ui| {
            for seg in &segs {
                match seg {
                    Seg::Text(t) => {
                        ui.add(egui::Label::new(RichText::new(zh(t)).size(13.0).color(theme::text())).wrap());
                    }
                    Seg::Src(label, sec) => {
                        if src_pill(ui, label) {
                            self.seek_target = *sec as f32;
                        }
                    }
                }
            }
        });
    }

    fn ai_overview(&mut self, ui: &mut egui::Ui, det: &NoteDetail, w: f32) {
        egui::Frame::new()
            .fill(theme::bg())
            .stroke(Stroke::new(1.0, theme::border()))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::symmetric(10, 8))
            .show(ui, |ui| {
                ui.set_width(w - 4.0);
                let header = ui
                    .horizontal(|ui| {
                        ui.label(RichText::new("AI 概况").strong().size(12.5));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(RichText::new(if self.ai_overview_open { "▾" } else { "▸" }).color(theme::muted()));
                        });
                    })
                    .response
                    .interact(egui::Sense::click());
                if header.clicked() {
                    self.ai_overview_open = !self.ai_overview_open;
                }
                if self.ai_overview_open {
                    let summary = det.structured.summary.clone();
                    let hl = det.structured.highlights.clone();
                    if summary.is_empty() && hl.is_empty() {
                        ui.label(RichText::new("暂无 AI 概况").color(theme::muted()).size(11.5));
                    }
                    if !summary.is_empty() {
                        ui.add_space(4.0);
                        ui.add(egui::Label::new(RichText::new(zh(&summary)).size(12.0).color(theme::text())).wrap());
                    }
                    for h in hl.iter().take(3) {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new("•").color(theme::accent()).size(12.0));
                            ui.label(RichText::new(zh(h)).size(12.0).color(theme::muted()));
                        });
                    }
                }
            });
    }

    /// 发起 ask：后台线程 POST /api/notes/{id}/ask。
    fn ai_ask(&mut self) {
        let q = self.ai_input.trim().to_string();
        if q.is_empty() || self.ai_asking {
            return;
        }
        let Some(id) = self.active_id.clone() else { return; };
        self.ai_input.clear();
        self.ai_log.push(AiMsg { role: "q".into(), text: q.clone(), cost: None });
        self.ai_asking = true;
        let http = self.http.clone();
        let tx = self.tx.clone();
        let cfg = Config::load();
        let mut obj = serde_json::Map::new();
        obj.insert("question".into(), q.into());
        if !cfg.api_key.is_empty() {
            obj.insert("api_key".into(), cfg.api_key.clone().into());
        }
        if !cfg.base_url.is_empty() {
            obj.insert("base_url".into(), cfg.base_url.clone().into());
        }
        if !cfg.api_model.is_empty() {
            obj.insert("api_model".into(), cfg.api_model.clone().into());
        }
        let payload = serde_json::Value::Object(obj);
        thread::spawn(move || {
            let r = http
                .post_json(&format!("/api/notes/{id}/ask"), &payload)
                .and_then(|b| parse_ask(&b));
            let _ = tx.send(WbEvent::AskResult(id, r));
        });
    }

    // ---------------- 中间窄列：思维导图 / 全文阅读 ----------------

    // ---------------- 详情面板 Tabs：总览 / 思维导图 / 全文 ----------------

    /// Tab 0：总览 —— 现有文档流概要。
    fn tab_overview(&mut self, ui: &mut egui::Ui, det: &NoteDetail) {
        if det.doc.is_empty() {
            ui.weak("暂无文档流。");
            return;
        }
        for b in &det.doc {
            self.doc_block(ui, b, det.entry.duration());
        }
    }

    /// Tab 1：思维导图 —— mindmap.children 胶囊 + 点击说明。
    fn tab_mindmap(&mut self, ui: &mut egui::Ui, det: &NoteDetail) {
        let children = det.structured.mindmap.children.clone();
        if children.is_empty() {
            ui.vertical_centered(|ui| {
                ui.add_space(16.0);
                ui.label(RichText::new("暂无聊点").color(theme::muted()).size(12.5));
            });
            return;
        }
        ui.horizontal_wrapped(|ui| {
            for (i, node) in children.iter().enumerate() {
                let selected = self.mid_mm_selected == Some(i);
                if mid_chip(ui, &node.title, selected).clicked() {
                    self.mid_mm_selected = Some(i);
                }
            }
        });
        if let Some(i) = self.mid_mm_selected {
            if let Some(node) = children.get(i) {
                ui.add_space(6.0);
                egui::Frame::new()
                    .fill(theme::bg())
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(12, 10))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(
                            RichText::new(&node.title)
                                .strong()
                                .size(13.0)
                                .color(theme::accent()),
                        );
                        if !node.detail.is_empty() {
                            ui.add_space(4.0);
                            ui.add(
                                egui::Label::new(
                                    RichText::new(zh(&node.detail)).size(13.0).color(theme::text()),
                                )
                                .wrap(),
                            );
                        } else {
                            ui.add_space(4.0);
                            ui.label(RichText::new("暂无说明").color(theme::muted()).size(12.0));
                        }
                    });
            }
        }
    }

    /// Tab 2：全文 —— 按 heading 折叠章节，[来源 mm:ss] 可点定位。
    fn tab_fulltext(&mut self, ui: &mut egui::Ui, det: &NoteDetail) {
        let sections = group_doc(&det.doc);
        if sections.is_empty() {
            ui.vertical_centered(|ui| {
                ui.add_space(16.0);
                ui.label(RichText::new("暂无全文").color(theme::muted()).size(12.5));
            });
            return;
        }
        for (i, sec) in sections.iter().enumerate() {
            let open = self.mid_reader_open_idx.contains(&i);
            let header_resp = ui
                .horizontal(|ui| {
                    ui.label(
                        RichText::new(zh(&sec.heading))
                            .size(14.0)
                            .strong()
                            .color(if open { theme::accent() } else { theme::text() }),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new(if open { "▾" } else { "▸" }).color(theme::muted()),
                        );
                    });
                })
                .response
                .interact(egui::Sense::click());
            if header_resp.clicked() {
                if open {
                    self.mid_reader_open_idx.remove(&i);
                } else {
                    self.mid_reader_open_idx.insert(i);
                }
            }
            if open {
                ui.add_space(4.0);
                for b in &sec.blocks {
                    self.reader_block(ui, b);
                    ui.add_space(2.0);
                }
                ui.add_space(6.0);
            }
        }
    }

    /// 全文读取的单个文档块（[来源 mm:ss] 蓝/紫胶囊可点 → 预览条定位）。
    fn reader_block(&mut self, ui: &mut egui::Ui, b: &crate::app::DocBlock) {
        let t = b.time.as_ref();
        match b.block_type.as_str() {
            "bullet" => {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("•").color(theme::accent()).size(13.0));
                    ui.add(
                        egui::Label::new(RichText::new(zh(&b.text)).size(13.0).color(theme::text()))
                            .wrap(),
                    );
                    if let Some(t) = t {
                        if src_pill(ui, &format!("[来源 {}]", t.mmss)) {
                            self.seek_target = t.sec as f32;
                        }
                    }
                });
            }
            "para" => {
                ui.horizontal_wrapped(|ui| {
                    ui.add(
                        egui::Label::new(RichText::new(zh(&b.text)).size(13.0).color(theme::text()))
                            .wrap(),
                    );
                    if let Some(t) = t {
                        if src_pill(ui, &format!("[来源 {}]", t.mmss)) {
                            self.seek_target = t.sec as f32;
                        }
                    }
                });
            }
            _ => {
                ui.label(RichText::new(zh(&b.text)).size(13.0).color(theme::text()));
            }
        }
    }

    // ---------------- 左右分栏（v0.6 单屏：左 360 | 中弹性 | 右 412，无窄列） ----------------

    fn split(&mut self, ui: &mut egui::Ui) {
        let avail_h = ui.available_height();
        let body_w = ui.available_width();
        let left_w = 360.0;
        let right_w_default = 412.0;
        let gap = 14.0;

        // 固定三栏：左 360 | 弹性中栏 | 右 412。窗口收窄时右列收缩（下限 240），保证中栏可用。
        let mut right_w = right_w_default;
        let mut mid_w = body_w - left_w - right_w - gap * 2.0;
        let mid_min = 240.0;
        while mid_w < mid_min && right_w > 240.0 {
            right_w -= 24.0;
            mid_w = body_w - left_w - right_w - gap * 2.0;
        }
        if mid_w < 200.0 {
            right_w = (body_w - left_w - gap * 2.0 - 200.0).max(220.0);
            mid_w = body_w - left_w - right_w - gap * 2.0;
        }
        mid_w = mid_w.max(0.0);

        use egui::{Layout, UiBuilder};
        let sense = egui::Sense::hover();
        let draw_sep = |ui: &egui::Ui, x: f32| {
            ui.painter().line_segment(
                [egui::pos2(x, 8.0), egui::pos2(x, avail_h - 8.0)],
                Stroke::new(1.0, theme::border()),
            );
        };

        ui.horizontal_top(|ui| {
            // 左栏：工作流（固定宽，白色侧栏）
            let (left_rect, _) = ui.allocate_exact_size(egui::vec2(left_w, avail_h), sense);
            ui.painter().rect_filled(left_rect, CornerRadius::ZERO, theme::card_color());
            let mut lu = ui.new_child(UiBuilder::new().max_rect(left_rect).layout(Layout::top_down(egui::Align::Min)));
            self.workflow_brand(&mut lu, left_w);
            egui::ScrollArea::vertical()
                .id_salt("wb_left")
                .max_height((avail_h - 124.0).max(120.0))
                .auto_shrink([false, false])
                .show(&mut lu, |ui| self.workflow(ui));
            self.workflow_footer(&mut lu, left_w);
            drop(lu);
            draw_sep(ui, left_rect.right() + gap * 0.5);
            ui.add_space(gap);

            // 中栏：顶部工具栏（固定 header）+ 卡片墙 / 详情内容（弹性，可滚动）
            let (mid_rect, _) = ui.allocate_exact_size(egui::vec2(mid_w, avail_h), sense);
            let mut mu = ui.new_child(UiBuilder::new().max_rect(mid_rect).layout(Layout::top_down(egui::Align::Min)));
            // ① 固定 header：标题行 + 搜索/动作行 + 筛选行（不随卡片滚动）
            self.mid_header(&mut mu, mid_w);
            // ② 内容区：详情打开时被详情面板覆盖；否则卡片墙滚动
            let content_top = mu.min_rect().bottom().max(mid_rect.top());
            let content_rect = egui::Rect::from_min_max(
                egui::pos2(mid_rect.left(), content_top),
                mid_rect.right_bottom(),
            );
            self.mid_rect = content_rect;
            let mut cu = ui.new_child(UiBuilder::new().max_rect(content_rect).layout(Layout::top_down(egui::Align::Min)));
            egui::ScrollArea::vertical()
                .id_salt("wb_grid")
                .max_height(content_rect.height())
                .auto_shrink([false, false])
                .show(&mut cu, |ui| self.cardwall(ui));
            drop(cu);
            drop(mu);
            draw_sep(ui, mid_rect.right() + gap * 0.5);
            ui.add_space(gap);

            // 右列：知识之树（常驻）/ AI 卡（选中后由 overlay 滑入覆盖）
            let (right_rect, _) = ui.allocate_exact_size(egui::vec2(right_w, avail_h), sense);
            self.right_rect = right_rect;
            let mut ru = ui.new_child(UiBuilder::new().max_rect(right_rect).layout(Layout::top_down(egui::Align::Min)));
            self.tree_card(&mut ru, avail_h);
            let _ = ru;
        });
    }

    fn workflow_brand(&mut self, ui: &mut egui::Ui, _w: f32) {
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(28.0, 28.0), egui::Sense::hover());
            ui.painter().rect_filled(rect, CornerRadius::same(8), theme::accent());
            ui.painter().text(
                rect.center(),
                Align2::CENTER_CENTER,
                "拾",
                egui::FontId::proportional(13.0),
                Color32::WHITE,
            );
            ui.add_space(2.0);
            ui.label(RichText::new("拾语").size(16.5).strong().color(theme::text()));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(RichText::new("v0.6 · 工作台").color(theme::muted()).size(12.0));
            });
        });
        ui.add_space(6.0);
        ui.separator();
        ui.add_space(4.0);
    }

    fn workflow_footer(&mut self, ui: &mut egui::Ui, _w: f32) {
        ui.separator();
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let half = ((ui.available_width() - 8.0) / 2.0).max(120.0);
            let mut mk = |txt: &str| {
                ui.add_sized(
                    egui::vec2(half, 40.0),
                    egui::Button::new(RichText::new(txt).size(14.0).strong().color(theme::muted()))
                        .fill(theme::card_color())
                        .stroke(Stroke::new(1.0, theme::border())),
                )
                .clicked()
            };
            if mk("⚙ 设置") {
                self.open_settings = true;
            }
            if mk("🎛 AI 设置") {
                self.open_ai_settings = true;
            }
        });
        ui.add_space(4.0);
    }

    fn sec_label(ui: &mut egui::Ui, text: &str) {
        ui.add_space(8.0);
        ui.label(RichText::new(text).size(12.5).strong().color(theme::muted()));
        ui.add_space(6.0);
    }

    fn workflow(&mut self, ui: &mut egui::Ui) {
        // 「＋ 添加视频」
        Self::sec_label(ui, "＋ 添加视频");

        // URL + 解析
        ui.horizontal(|ui| {
            let w = (ui.available_width() - 82.0).max(120.0);
            ui.add(
                egui::TextEdit::singleline(&mut self.wf_url)
                    .hint_text("粘贴 B站 / 视频链接…")
                    .desired_width(w),
            );
            if ui
                .add_sized(
                    egui::vec2(72.0, 36.0),
                    egui::Button::new(
                        RichText::new("解析").color(Color32::WHITE).size(13.0).strong(),
                    )
                    .fill(theme::accent()),
                )
                .clicked()
            {
                self.wf_resolve_action();
            }
        });
        ui.add_space(6.0);

        if self.wf_resolving {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(RichText::new("解析中…").color(theme::muted()));
            });
        }
        if let Some(e) = &self.wf_resolve_error {
            ui.label(RichText::new(format!("解析失败: {e}"))
                .color(theme::danger())
                .size(12.0));
        }

        if let Some(r) = self.wf_resolve.clone() {
            ui.add_space(8.0);
            self.mini_rcard(ui, &r);
            ui.add_space(4.0);

            // 分P勾选列表（.prow）
            let checked = wf_page_rows(ui, &r.pages, &self.wf_pages_checked);
            if let Some((i, newc)) = checked {
                self.wf_pages_checked[i] = newc;
            }
            ui.add_space(8.0);

            // 一键分P总结
            let selected = self
                .wf_pages_checked
                .iter()
                .enumerate()
                .filter(|(i, v)| **v && i < &r.pages.len())
                .count();
            let btn_label = if selected > 0 {
                format!("一键分P总结（已选 {selected} 讲）")
            } else {
                "请先勾选分P".to_string()
            };
            let btn_enabled = selected > 0 && !self.wf_submitting;
            let resp = ui.add_enabled(
                btn_enabled,
                egui::Button::new(
                    RichText::new(btn_label).color(Color32::WHITE).size(13.5).strong(),
                )
                .fill(theme::accent())
                .min_size(egui::vec2(ui.available_width(), 38.0)),
            );
            if resp.clicked() {
                self.wf_submit();
            }
            if self.wf_submitting {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new("提交中…").color(theme::muted()));
                });
            }
            ui.label(
                RichText::new("提交后成本弹窗「预计费用 · 空闲」，进度见下方任务")
                    .color(theme::muted())
                    .size(10.5),
            );
        }

        // 任务列表（轮询）
        let jobs = self.wf_batch_jobs.clone();
        if !jobs.is_empty() {
            ui.add_space(10.0);
            let mut working = 0usize;
            for j in &jobs {
                if j.status == "running" || j.status == "pending" {
                    working += 1;
                }
            }
            Self::sec_label(ui, &format!("◉ 任务  ·  {}", working));
            for j in &jobs {
                self.task_item(ui, j);
            }
            let done = jobs
                .iter()
                .filter(|j| j.status == "done" || j.status == "error")
                .count();
            if done == jobs.len() && done > 0 {
                ui.label(RichText::new("全部结束 ✓").color(theme::success()));
            }
        }

        if let Some(e) = &self.wf_batch_error {
            ui.label(RichText::new(format!("提交失败: {e}"))
                .color(theme::danger())
                .size(12.0));
        }
    }


    fn mini_rcard(&mut self, ui: &mut egui::Ui, r: &ResolveResult) {
        let dur = r.duration as u32;
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                // 封面（渐变 + 播放线稿图标）
                let (rect, _) = ui.allocate_exact_size(egui::vec2(92.0, 58.0), egui::Sense::hover());
                fill_gradient_rect(
                    ui.painter(),
                    rect,
                    Color32::from_rgb(0x93, 0xB8, 0xF8),
                    Color32::from_rgb(0x4C, 0x7A, 0xE0),
                    9,
                );
                paint_cover_icon(ui.painter(), rect, "series", Color32::WHITE, 22.0);
                ui.vertical(|ui| {
                    ui.set_width(ui.available_width());
                    let title = clamp_two_lines(&r.title, ui.available_width(), 13.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(zh(&title)).size(13.0).strong().color(theme::text()),
                        )
                        .wrap(),
                    );
                    let plat = if r.platform.is_empty() {
                        "视频".to_string()
                    } else {
                        r.platform.clone()
                    };
                    ui.label(
                        RichText::new(format!("{} · {} 分P · 约 {} 分钟", plat, r.pages.len(), (dur / 60).max(1)))
                            .color(theme::muted())
                            .size(11.0),
                    );
                    ui.label(
                        RichText::new("✓ 官方字幕 / 封面")
                            .color(theme::success())
                            .size(11.0)
                            .strong(),
                    );
                });
            });
        });
    }

    fn task_item(&mut self, ui: &mut egui::Ui, j: &TaskItem) {
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            let pct = (j.progress * 100.0).round() as u32;
            let title = if !self.wf_batch_title.is_empty() {
                let full = format!("{} · P{}", self.wf_batch_title, j.index);
                let t: String = full.chars().take(22).collect();
                if full.chars().count() > 22 { format!("{t}…") } else { t }
            } else {
                format!("P{} {}", j.index, j.part)
            };
            let (st, color) = match j.status.as_str() {
                "done" => ("完成".to_string(), theme::success()),
                "error" => ("失败".to_string(), theme::danger()),
                "running" => (format!("{pct}%"), theme::accent()),
                _ => ("排队中".to_string(), theme::muted()),
            };
            ui.horizontal(|ui| {
                ui.label(RichText::new(title).size(13.0).strong().color(theme::text()));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(RichText::new(st).color(color).size(11.0).strong());
                });
            });
            let frac = if j.status == "done" { 1.0 } else { j.progress.clamp(0.0, 1.0) };
            ui.add_space(4.0);
            ui.add(
                egui::ProgressBar::new(frac)
                    .fill(theme::accent())
                    .desired_width(ui.available_width()),
            );
            let meta = if j.status == "error" {
                j.msg.clone()
            } else if j.status == "done" {
                format!("已存文库 · {}", j.title)
            } else {
                j.msg.clone()
            };
            if !meta.is_empty() {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(meta).color(theme::muted()).size(10.5));
                    if j.status == "running" {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(RichText::new("进行中").color(theme::accent()).size(10.5));
                        });
                    }
                });
            }
        });
        ui.add_space(4.0);
    }

    // ---------------- 音视频封面 / 占位 ----------------

    /// 卡片封面：按 v0.6 原型 —— 淡色渐变底 + 居中紫色线稿图标（不用视频缩略图）。
    /// 顶部叠加「类别」+「状态」两个徽标；失败/无数据同走渐变+图标，绝不显示「[」占位字符。
    fn card_cover(&mut self, ui: &mut egui::Ui, n: &NoteCard, w: f32) {
        let h = 118.0;
        let (c1, c2) = category_gradient(&n.category);
        let (rect, _) = ui.allocate_exact_size(egui::vec2(w, h), egui::Sense::hover());
        let painter = ui.painter_at(rect);

        // 封面底：淡渐变 + 线稿图标（原型约定：不显示缩略图）
        fill_gradient_rect(ui.painter(), rect, c1, c2, 8);
        paint_cover_icon(ui.painter(), rect, &n.kind, theme::accent(), 30.0);

        // 左上角类别徽标（半透明白底 + 紫色文字）
        paint_badge(
            &painter,
            egui::pos2(rect.left() + 10.0, rect.top() + 9.0),
            kind_badge_label(&n.kind, &n.category),
            Color32::from_rgba_unmultiplied(255, 255, 255, 205),
            theme::accent(),
        );
        // 右上角状态徽标（浅色底 + 深色字）
        let f = egui::FontId::proportional(10.5);
        let g = painter.layout_no_wrap(card_status_text(n), f.clone(), card_status_color(n));
        let pad = egui::vec2(7.0, 2.5);
        let sz = g.size() + pad * 2.0;
        let r = egui::Rect::from_min_size(
            egui::pos2(rect.right() - 10.0 - sz.x, rect.top() + 9.0),
            sz,
        );
        painter.rect_filled(r, CornerRadius::same(255), status_badge_bg(n));
        painter.galley(
            egui::pos2(r.left() + pad.x, r.center().y - g.size().y / 2.0),
            g,
            card_status_color(n),
        );
    }

    fn cover_url(&self, cover: &str) -> String {
        if cover.starts_with("http") {
            cover.to_string()
        } else {
            format!("{}{}", self.http.base(), cover)
        }
    }

    fn request_image(&mut self, key: &str, url: &str) {
        if self.textures.contains_key(key)
            || self.img_requested.contains(key)
            || self.img_failed.contains(key)
        {
            return;
        }
        self.img_requested.insert(key.to_string());
        let k = key.to_string();
        let u = url.to_string();
        let http = self.http.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let r = http.get_bytes(&u).and_then(|b| images::decode_image(&b));
            let _ = tx.send(WbEvent::ImageLoaded(k, r));
        });
    }

    // ---------------- 右栏：卡片墙 ----------------

    fn cardwall(&mut self, ui: &mut egui::Ui) {
        if self.notes_loading && self.notes.is_empty() {
            ui.vertical_centered(|ui| {
                ui.add_space(40.0);
                ui.spinner();
                ui.label(RichText::new("加载笔记中…").color(theme::muted()));
            });
            return;
        }
        if let Some(e) = self.notes_error.clone() {
            ui.vertical_centered(|ui| {
                ui.add_space(30.0);
                ui.label(RichText::new(format!("加载失败: {e}")).color(theme::danger()));
                ui.add_space(8.0);
                if ui.button("重试").clicked() {
                    self.reload_notes();
                }
            });
            return;
        }
        if self.notes.is_empty() {
            ui.vertical_centered(|ui| {
                ui.add_space(40.0);
                ui.label(RichText::new("暂无笔记。完成一次转录后会自动入库。").color(theme::muted()));
            });
            return;
        }

        // 顶部 header（标题/搜索/动作/筛选）已在 split() 的 mid_header 渲染，此处仅卡片网格。
        let filtered = filter_notes(&self.notes, &self.search, &self.filter);
        if filtered.is_empty() {
            ui.label(RichText::new("没有符合条件的笔记。").color(theme::muted()));
            return;
        }

        let gap = 20.0;
        let full = ui.available_width();
        let target = 260.0;
        // 列数 ≤4
        let cols = (((full + gap) / (target + gap)).floor() as usize).clamp(1, 4);
        let card_w = ((full - gap * (cols as f32 - 1.0)) / cols as f32).max(220.0);

        let mut start = 0usize;
        while start < filtered.len() {
            ui.horizontal_top(|ui| {
                for c in 0..cols {
                    if let Some(n) = filtered.get(start + c) {
                        ui.vertical(|ui| {
                            ui.set_width(card_w);
                            ui.set_min_width(card_w);
                            self.note_card(ui, n, card_w);
                        });
                        if c + 1 < cols {
                            ui.add_space(gap);
                        }
                    }
                }
            });
            start += cols;
            ui.add_space(gap);
        }
    }

    /// 中栏顶部工具栏（固定 header，不随卡片滚动）：
    /// 第 1 行：知识库（27px 居中）｜第 2 行：搜索框(居中) + 右侧动作区(重新生成/导出/发布/删除)｜第 3 行：筛选胶囊 + 「共 N 条记录」。
    fn mid_header(&mut self, ui: &mut egui::Ui, w: f32) {
        let body_w = w.max(120.0);

        // 第 1 行：标题
        ui.vertical_centered(|ui| {
            ui.label(RichText::new("知识库").size(27.0).strong().color(theme::text()));
        });
        ui.add_space(8.0);

        // 第 2 行：搜索框(居中, 上限 640) + 右侧动作区（窄宽降级为纯图标，宽 1240+ 才带文字）。
        // 动作区仅选中笔记（detail_open 且有 active）时启用。
        let detail = self.active.clone();
        let has_sel = self.detail_open && detail.is_some();
        let mut do_regenerate = false;
        let mut do_export = false;
        let mut do_publish = false;
        let mut do_delete = false;
        let selected_id = has_sel.then(|| detail.as_ref().map(|d| d.entry.id.clone())).flatten();

        let wide = body_w >= 900.0;
        let actions_w = if wide { 300.0 } else { 124.0 };
        let gap = 8.0;
        let avail = (body_w - actions_w - gap).max(100.0);
        let box_w = avail.min(640.0);
        // 搜索框在「剩余空间」内居中（避免与右侧动作区重叠/溢出中栏）
        ui.horizontal(|ui| {
            let lead = ((body_w - box_w - actions_w - gap) / 2.0).max(0.0);
            ui.add_space(lead);
            ui.add_sized(
                egui::vec2(box_w, 38.0),
                egui::TextEdit::singleline(&mut self.search)
                    .hint_text("搜索标题 / 来源 / 平台…"),
            );
            ui.add_space(gap);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                do_delete = tool_action(ui, "🗑", "删除", has_sel, theme::danger(), wide);
                do_publish = tool_action(ui, "📤", "发布飞书", has_sel, theme::muted(), wide);
                do_export = tool_action(ui, "⬇", "导出 MD", has_sel, theme::muted(), wide);
                do_regenerate = tool_action(ui, "↻", "重新生成", has_sel, theme::muted(), wide);
            });
        });
        ui.add_space(10.0);

        // 第 3 行：筛选胶囊（全部/系列/单视频/书）+ 右侧「共 N 条记录」（胶囊足够时靠右）
        let (all, series, single) = counts_by_kind(&self.notes);
        let book = self.notes.iter().filter(|n| n.kind == "book").count();
        let total = self.notes.len();
        ui.horizontal(|ui| {
            let mut cur = self.filter.clone();
            if filter_chip(ui, &format!("全部 {all}"), self.filter == "all").clicked() {
                cur = "all".into();
            }
            if filter_chip(ui, &format!("系列 {series}"), self.filter == "series").clicked() {
                cur = "series".into();
            }
            if filter_chip(ui, &format!("单视频 {single}"), self.filter == "single").clicked() {
                cur = "single".into();
            }
            if filter_chip(ui, &format!("书 {book}"), self.filter == "book").clicked() {
                cur = "book".into();
            }
            self.filter = cur;
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if self.notes_loading {
                    ui.spinner();
                }
                ui.label(
                    RichText::new(format!("共 {total} 条记录"))
                        .color(theme::muted())
                        .size(12.5),
                );
            });
        });
        ui.add_space(8.0);
        ui.separator();
        ui.add_space(4.0);

        // ---- 动作处理 ----
        let sel_title = detail
            .as_ref()
            .map(|d| d.entry.title.clone())
            .unwrap_or_default();
        if do_export {
            if let Some(id) = &selected_id {
                self.action = Some(WbAction::Export(id.clone(), sel_title.clone()));
            }
        }
        if do_publish {
            if let Some(id) = &selected_id {
                self.action = Some(WbAction::Publish(id.clone(), sel_title.clone()));
            }
        }
        if do_regenerate {
            if self.active.is_some() {
                self.regen_active();
            }
        }
        if do_delete {
            if let Some(id) = &selected_id {
                self.confirm_delete_id = Some(id.clone());
            }
        }
        let _ = w;
    }

    fn note_card(&mut self, ui: &mut egui::Ui, n: &NoteCard, card_w: f32) {
        let inner_w = (card_w - 28.0).max(150.0);
        let inner = theme::card().show(ui, |ui| {
            ui.set_width(inner_w);
            // 封面（渐变+图标+badge）
            self.card_cover(ui, n, inner_w);
            ui.add_space(8.0);
            // 标题（最多 2 行）
            let title = clamp_two_lines(&n.title, inner_w, 14.5);
            ui.add(
                egui::Label::new(
                    RichText::new(zh(&title)).size(14.5).strong().color(theme::text()),
                )
                .wrap(),
            );
            ui.add_space(6.0);
            // meta：日期 · 系列
            let date = if n.date.is_empty() {
                n.created_at.to_string()
            } else {
                n.date.clone()
            };
            let series_label = n
                .series
                .as_ref()
                .map(|s| s.title.clone())
                .unwrap_or_else(|| {
                    if n.platform.is_empty() {
                        "视频".to_string()
                    } else {
                        n.platform.clone()
                    }
                });
            ui.horizontal(|ui| {
                ui.label(RichText::new(zh(&date)).size(11.5).color(theme::muted()));
                ui.label(RichText::new("·").size(11.5).color(theme::muted()));
                ui.label(RichText::new(zh(&series_label)).size(11.5).color(theme::muted()));
            });
            // tags
            if !n.tags.is_empty() {
                ui.add_space(7.0);
                ui.horizontal_wrapped(|ui| {
                    for t in n.tags.iter().take(4) {
                        card_tag(ui, t);
                    }
                });
            }
        });
        if inner.response.interact(egui::Sense::click()).clicked() {
            self.open_note(n);
        }
        // hover 态：紫描边高亮（上移动画简化为描边变化）
        if inner.response.hovered() {
            ui.painter().rect_stroke(
                inner.response.rect,
                CornerRadius::same(20),
                Stroke::new(1.5, theme::accent_soft_active()),
                egui::StrokeKind::Inside,
            );
        }
    }

    // ---------------- 详情面板 ----------------

    fn detail_panel(&mut self, ctx: &egui::Context, mid_rect: egui::Rect) {
        let inset = 10.0f32;
        let target_w = (mid_rect.width() - inset * 2.0).max(240.0f32);
        // 面板右缘最多到右列左缘：保证右列（知识之树/AI 卡）始终可见；
        // 面板可压住窄列区域，但绝不超过右列。
        let max_right = self.right_rect.left();
        let available_w = max_right - mid_rect.left() - inset;
        let min_w = 240.0f32.min(available_w);
        let w = target_w.min(available_w).max(min_w);
        let h = (mid_rect.height() - inset * 2.0).max(240.0f32);
        let target_top = mid_rect.top() + inset;
        let y = target_top - (1.0 - self.detail_slide) * h;
        let pos = egui::pos2(mid_rect.left() + inset, y);

        egui::Area::new(egui::Id::new("wb_detail"))
            .fixed_pos(pos)
            .constrain(false)
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(theme::card_color())
                    .stroke(Stroke::new(1.0, theme::border()))
                    .corner_radius(CornerRadius::same(20))
                    .inner_margin(Margin::same(0))
                    .shadow(egui::Shadow { offset: [0, 6], blur: 24, spread: 0, color: Color32::from_rgba_unmultiplied(20, 24, 36, 24) })
                    .show(ui, |ui| {
                        ui.set_width(w);
                        ui.set_height(h);
                        ui.set_clip_rect(egui::Rect::from_min_size(pos, egui::vec2(w, h)));
                        self.detail_content(ui, w);
                    });
            });
    }

    fn detail_content(&mut self, ui: &mut egui::Ui, w: f32) {
        // 顶部：标题 + 关闭按钮（重新生成/导出/发布/删除已移到中栏顶部工具栏）
        ui.horizontal_top(|ui| {
            ui.set_width(w);
            let title = self
                .active
                .as_ref()
                .map(|d| d.entry.title.clone())
                .unwrap_or_else(|| "加载中…".to_string());
            let btn_w = 40.0f32;
            ui.vertical(|ui| {
                ui.set_width((w - btn_w - 8.0).max(120.0));
                ui.add(
                    egui::Label::new(RichText::new(zh(&title)).size(17.0).strong().color(theme::text()))
                        .wrap(),
                );
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::TOP), |ui| {
                if ui.button("✕").on_hover_text("关闭").clicked() {
                    self.close_detail();
                }
            });
        });
        if let Some(d) = &self.active {
            ui.add(
                egui::Label::new(
                    RichText::new(format!(
                        "{} · {} · {}",
                        if d.entry.platform.is_empty() { "视频" } else { &d.entry.platform },
                        d.entry.id,
                        if d.entry.date.is_empty() { "" } else { &d.entry.date }
                    ))
                    .color(theme::muted())
                    .size(11.5),
                )
                .wrap(),
            );
        }
        ui.separator();
        ui.add_space(6.0);

        if self.active_loading && self.active.is_none() {
            ui.vertical_centered(|ui| {
                ui.add_space(24.0);
                ui.spinner();
                ui.label(RichText::new("加载详情…").color(theme::muted()));
            });
            return;
        }
        if let Some(e) = self.active_error.clone() {
            ui.vertical_centered(|ui| {
                ui.add_space(20.0);
                ui.label(RichText::new(format!("加载失败: {e}")).color(theme::danger()));
                ui.add_space(8.0);
                if let Some(id) = self.active_id.clone() {
                    if ui.button("重试").clicked() {
                        self.load_note(id);
                    }
                }
            });
            return;
        }
        let Some(d) = self.active.clone() else {
            return;
        };

        // 分P条（仅系列）：压入一个限高滚动区，大量分P不把面板正文顶出视口。
        // 去重：同 P 存在多条重复笔记（历史重跑）时按 page 只显示一次（取第一条第记录）。
        if d.entry.kind == "series" {
            if let Some(ov) = self.series.clone() {
                let mut seen = std::collections::HashSet::new();
                let mut unique: Vec<_> = Vec::new();
                for p in &ov.pages {
                    let key = p.page.clone().unwrap_or_else(|| p.note_id.clone());
                    if seen.insert(key) {
                        unique.push(p.clone());
                    }
                }
                if !unique.is_empty() {
                    egui::ScrollArea::vertical()
                        .id_salt("wb_pagepills")
                        .max_height(96.0)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.set_width(w - 34.0);
                            for p in &unique {
                                let current = p.note_id == d.entry.id;
                                let pn = p.page.as_deref().unwrap_or("").to_string();
                                let pt: String = p.page_title.chars().take(16).collect();
                                let label = format!("P{} {}", pn, if pt.is_empty() { "" } else { &pt });
                                if chip_button(ui, &label, current).clicked() {
                                    if p.note_id != d.entry.id && !p.note_id.is_empty() {
                                        self.load_note(p.note_id.clone());
                                    }
                                }
                            }
                        });
                    ui.add_space(6.0);
                }
            }
        }

        // 视频预览条（占位）
        self.vpbar(ui, &d.entry);
        ui.add_space(8.0);
        ui.separator();
        ui.add_space(6.0);

        // Tabs：总览 / 思维导图 / 全文
        let tabs = ["总览", "思维导图", "全文"];
        ui.horizontal(|ui| {
            for (i, t) in tabs.iter().enumerate() {
                if detail_tab(ui, t, self.detail_tab == i).clicked() {
                    self.detail_tab = i;
                }
            }
        });
        ui.add_space(8.0);

        // Tab 内容（滚动，填充剩余高度）
        egui::ScrollArea::vertical()
            .id_salt("wb_detail_tab")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.set_width(w - 34.0);
                match self.detail_tab {
                    1 => self.tab_mindmap(ui, &d),
                    2 => self.tab_fulltext(ui, &d),
                    _ => self.tab_overview(ui, &d),
                }
            });
    }

    // 占位视频预览条
    fn vpbar(&mut self, ui: &mut egui::Ui, entry: &NoteCard) {
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                // 缩略图：图片加载成功用图，否则浅灰占位 + 紫色播放线稿
                if let Some(cover) = &entry.cover {
                    let url = self.cover_url(cover);
                    self.request_image(&entry.id, &url);
                }
                if let Some(tex) = self.textures.get(&entry.id) {
                    draw_img_fit(ui, tex, 110.0, 62.0);
                } else {
                    let (rect, _) = ui.allocate_exact_size(egui::vec2(110.0, 62.0), egui::Sense::hover());
                    ui.painter().rect_filled(rect, CornerRadius::same(8), Color32::from_rgb(0xEE, 0xF1, 0xF6));
                    paint_cover_icon(ui.painter(), rect, "series", theme::accent(), 22.0);
                }
                ui.add_space(10.0);
                // 信息 + 进度条
                ui.vertical(|ui| {
                    ui.set_width(ui.available_width());
                    ui.add(
                        egui::Label::new(RichText::new(zh(&entry.title)).size(12.5).strong()).wrap(),
                    );
                    let total = entry.duration();
                    let frac = if total > 0.0 {
                        (self.seek_display / total).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    ui.add_space(4.0);
                    ui.add(
                        egui::ProgressBar::new(frac)
                            .fill(theme::accent())
                            .desired_width(ui.available_width()),
                    );
                    ui.add_space(2.0);
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!(
                                "{} / {}",
                                mmss(self.seek_display as u32),
                                mmss(total as u32)
                            ))
                            .color(theme::muted())
                            .size(10.5),
                        );
                        ui.label(
                            RichText::new("预览占位 · 点击 [来源 mm:ss] 定位")
                                .color(theme::muted())
                                .size(10.5),
                        );
                    });
                });
            });
        });
    }

    fn doc_block(&mut self, ui: &mut egui::Ui, b: &DocBlock, _total: f32) {
        match b.block_type.as_str() {
            "heading" => {
                ui.add_space(8.0);
                ui.add(
                    egui::Label::new(
                        RichText::new(zh(&b.text))
                            .font(theme::bold_font(16.5))
                            .color(theme::text()),
                    )
                    .wrap(),
                );
            }
            "para" => {
                ui.horizontal_wrapped(|ui| {
                    ui.add(egui::Label::new(RichText::new(zh(&b.text)).size(13.5).color(theme::text())).wrap());
                    if let Some(t) = &b.time {
                        if time_pill(ui, t) {
                            self.seek_target = t.sec as f32;
                        }
                    }
                });
            }
            "bullet" => {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("•").color(theme::accent()).size(13.5));
                    ui.add(egui::Label::new(RichText::new(zh(&b.text)).size(13.5).color(theme::text())).wrap());
                    if let Some(t) = &b.time {
                        if time_pill(ui, t) {
                            self.seek_target = t.sec as f32;
                        }
                    }
                });
            }
            "code" => {
                egui::Frame::new()
                    .fill(egui::Color32::from_rgb(0x1F, 0x22, 0x2B))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::same(10))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.add(
                            egui::Label::new(RichText::new(&b.text).monospace().size(12.5).color(theme::muted()))
                                .wrap(),
                        );
                        if let Some(t) = &b.time {
                            if time_pill(ui, t) {
                                self.seek_target = t.sec as f32;
                            }
                        }
                    });
            }
            _ => {
                ui.add(
                    egui::Label::new(RichText::new(zh(&b.text)).size(13.5).color(theme::text()))
                        .wrap(),
                );
            }
        }
        ui.add_space(4.0);
    }

    // ---------------- 左栏工作流动作 ----------------

    fn wf_resolve_action(&mut self) {
        let url = self.wf_url.trim().to_string();
        if url.is_empty() || self.wf_resolving {
            return;
        }
        self.wf_resolving = true;
        self.wf_resolve_error = None;
        let http = self.http.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let payload = serde_json::json!({ "url": url });
            let r = http
                .post_json("/api/resolve", &payload)
                .and_then(|b| serde_json::from_str::<ResolveResult>(&b).map_err(|e| e.to_string()));
            let _ = tx.send(WbEvent::Resolved(r));
        });
    }

    /// 左栏「一键提交」：先调 cost-estimate 估算，弹成本确认窗，确认后才真正提交。
    fn wf_submit(&mut self) {
        let (url, title, bvid, pages): (String, String, String, Vec<serde_json::Value>) =
            match &self.wf_resolve {
                Some(r) => {
                    let pages = r
                        .pages
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| self.wf_pages_checked.get(*i).copied().unwrap_or(true))
                        .map(|(_, p)| {
                            serde_json::json!({"index": p.index, "cid": p.cid, "part": p.part})
                        })
                        .collect();
                    (self.wf_url.trim().to_string(), r.title.clone(), r.bvid.clone(), pages)
                }
                None => return,
            };
        if pages.is_empty() || self.wf_submitting {
            return;
        }
        // 收集已勾选分P的时长
        let mut durations: Vec<f64> = Vec::new();
        if let Some(r) = &self.wf_resolve {
            for (i, p) in r.pages.iter().enumerate() {
                if self.wf_pages_checked.get(i).copied().unwrap_or(true) {
                    durations.push(p.duration as f64);
                }
            }
        }
        let snapshot = WbCostConfirm {
            url,
            title,
            bvid,
            pages,
            est: serde_json::Value::Null,
        };
        let cfg = Config::load();
        let http = self.http.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let mut obj = serde_json::Map::new();
            obj.insert("durations".into(), serde_json::Value::Array(
                durations.into_iter().map(|d| serde_json::json!(d)).collect()));
            obj.insert("vision".into(), if cfg.vision == Some(true) || cfg.vision.is_none() { serde_json::json!(true) } else { serde_json::json!(false) });
            fill_api_config(&mut obj, &cfg);
            let payload = serde_json::Value::Object(obj);
            let est = http
                .post_json("/api/jobs/cost-estimate", &payload)
                .and_then(|b| serde_json::from_str::<serde_json::Value>(&b).map_err(|e| e.to_string()))
                .map(|v| v.get("est").cloned().unwrap_or(v))
                .unwrap_or(serde_json::json!({"cny": 0.0}));
            let _ = tx.send(WbEvent::CostEstimated(snapshot, est));
        });
    }

    /// 用户已确认成本 → 真正提交批量任务。
    fn wf_submit_confirm(&mut self, cc: WbCostConfirm) {
        if self.wf_submitting {
            return;
        }
        self.wf_submitting = true;
        self.wf_batch_error = None;
        self.wf_batch_title = cc.title.clone();
        let url = cc.url;
        let title = cc.title;
        let bvid = cc.bvid;
        let pages = cc.pages;
        let cfg = Config::load();
        let http = self.http.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let mut obj = serde_json::Map::new();
            obj.insert("url".into(), url.into());
            obj.insert("title".into(), title.into());
            if !bvid.is_empty() {
                obj.insert("bvid".into(), bvid.into());
            }
            obj.insert("pages".into(), serde_json::Value::Array(pages));
            obj.insert("language".into(), "zh".into());
            obj.insert("do_ai_clean".into(), true.into());
            fill_api_config(&mut obj, &cfg);
            let payload = serde_json::Value::Object(obj);
            let r = http
                .post_json("/api/jobs/batch", &payload)
                .and_then(|b| serde_json::from_str::<BatchCreated>(&b).map_err(|e| e.to_string()));
            let _ = tx.send(WbEvent::BatchCreated(r));
        });
    }

    fn start_batch_poll(&self, batch_id: String) {
        let http = self.http.clone();
        let tx = self.tx.clone();
        thread::spawn(move || loop {
            thread::sleep(Duration::from_millis(2500));
            match http.get_json(&format!("/api/batches/{batch_id}")) {
                Ok(b) => {
                    if let Ok(st) = serde_json::from_str::<BatchStatus>(&b) {
                        let finished = st.jobs.iter().all(|j| j.status == "done" || j.status == "error");
                        let _ = tx.send(WbEvent::BatchPoll(st));
                        if finished {
                            break;
                        }
                    }
                }
                Err(_) => break,
            }
        });
    }
}

// ---------------- 自由函数 ----------------

/// 左栏分P勾选行（.prow）。返回某个勾选框的变化 (索引, 新值)。
fn wf_page_rows(ui: &mut egui::Ui, pages: &[Page], checked: &[bool]) -> Option<(usize, bool)> {
    let mut changed = None;
    for (i, p) in pages.iter().enumerate() {
        let dur = p.duration as u32;
        let mut c = checked.get(i).copied().unwrap_or(true);
        egui::Frame::new()
            .fill(if c { theme::accent_soft() } else { theme::card_color() })
            .stroke(Stroke::new(1.0, if c { theme::accent() } else { theme::border() }))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::symmetric(10, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let cb = ui.checkbox(&mut c, "");
                    let name = if p.part.is_empty() {
                        format!("第{}集", p.index)
                    } else {
                        p.part.clone()
                    };
                    let title: String = name.chars().take(20).collect();
                    ui.label(
                        RichText::new(format!("P{} {title}", p.index))
                            .size(13.0)
                            .strong()
                            .color(if c { theme::text() } else { theme::muted() }),
                    );
                    let d = if dur > 60 {
                        format!("{}分", dur / 60)
                    } else {
                        format!("{dur}s")
                    };
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(RichText::new(d).color(theme::muted()).size(11.5));
                    });
                    if cb.changed() {
                        changed = Some((i, c));
                    }
                });
            });
        ui.add_space(4.0);
    }
    changed
}

fn parse_notes(b: &str) -> Result<Vec<NoteCard>, String> {    let v: serde_json::Value = serde_json::from_str(b).map_err(|e| e.to_string())?;
    let arr = v
        .get("notes")
        .and_then(|n| n.as_array())
        .ok_or_else(|| "响应缺少 notes".to_string())?;
    serde_json::from_value(serde_json::Value::Array(arr.clone())).map_err(|e| e.to_string())
}

fn parse_detail(b: &str) -> Result<NoteDetail, String> {
    let v: serde_json::Value = serde_json::from_str(b).map_err(|e| e.to_string())?;
    let entry: NoteCard =
        serde_json::from_value(v.get("entry").cloned().unwrap_or(serde_json::Value::Null))
            .map_err(|e| e.to_string())?;
    // 机器层 / 文档流为非关键字段：解析失败则优雅回退（不阻断详情面板展示）。
    let doc: Vec<DocBlock> = v
        .get("doc")
        .cloned()
        .and_then(|x| serde_json::from_value::<Vec<DocBlock>>(x).ok())
        .unwrap_or_default();
    let structured: crate::http::Structured = v
        .get("structured")
        .cloned()
        .and_then(|x| serde_json::from_value::<crate::http::Structured>(x).ok())
        .unwrap_or_default();
    let frontmatter = v
        .get("frontmatter")
        .cloned()
        .and_then(|x| x.as_object().cloned())
        .unwrap_or_default();
    let frames = v
        .get("frames")
        .cloned()
        .and_then(|x| serde_json::from_value::<Vec<String>>(x).ok())
        .unwrap_or_default();
    Ok(NoteDetail {
        entry,
        frontmatter,
        structured,
        doc,
        frames,
    })
}

fn parse_overview(b: &str) -> Result<SeriesOverview, String> {
    let v: serde_json::Value = serde_json::from_str(b).map_err(|e| e.to_string())?;
    let series_title = v
        .get("series_title")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let total = v.get("total").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
    let done = v.get("done").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
    let pages: Vec<crate::app::SeriesPage> =
        serde_json::from_value(v.get("pages").cloned().unwrap_or(serde_json::Value::Array(vec![])))
            .map_err(|e| e.to_string())?;
    Ok(SeriesOverview {
        series_title,
        total,
        done,
        pages,
    })
}

/// 把 AI 配置字段写入请求体（只带非空 / Some 字段；与 app.rs 逻辑一致）。
fn fill_api_config(obj: &mut serde_json::Map<String, serde_json::Value>, cfg: &Config) {
    if !cfg.api_key.is_empty() {
        obj.insert("api_key".into(), cfg.api_key.clone().into());
    }
    if !cfg.base_url.is_empty() {
        obj.insert("base_url".into(), cfg.base_url.clone().into());
    }
    if !cfg.api_model.is_empty() {
        obj.insert("api_model".into(), cfg.api_model.clone().into());
    }
    if !cfg.style_prompt.is_empty() {
        obj.insert("style_prompt".into(), cfg.style_prompt.clone().into());
    }
    if let Some(t) = cfg.temperature {
        obj.insert("temperature".into(), t.into());
    }
    if let Some(m) = cfg.max_tokens {
        obj.insert("max_tokens".into(), m.into());
    }
    if let Some(v) = cfg.vision {
        obj.insert("vision".into(), v.into());
    }
    if let Some(p) = &cfg.vision_provider {
        if !p.is_empty() {
            obj.insert("vision_provider".into(), p.clone().into());
        }
    }
}

fn filter_notes(notes: &[NoteCard], search: &str, filter: &str) -> Vec<NoteCard> {
    let q = search.trim().to_lowercase();
    notes
        .iter()
        .filter(|n| {
            let hit_search = q.is_empty()
                || n.title.to_lowercase().contains(&q)
                || n.source.to_lowercase().contains(&q)
                || n.platform.to_lowercase().contains(&q)
                || n.tags.iter().any(|t| t.to_lowercase().contains(&q));
            let hit_kind = match filter {
                "series" => n.kind == "series",
                "single" => n.kind == "single",
                _ => true,
            };
            hit_search && hit_kind
        })
        .cloned()
        .collect()
}

fn counts_by_kind(notes: &[NoteCard]) -> (usize, usize, usize) {
    let mut series = 0;
    let mut single = 0;
    for n in notes {
        if n.kind == "series" {
            series += 1;
        } else {
            single += 1;
        }
    }
    (notes.len(), series, single)
}

/// 类别 → (渐亮, 渐深) 封面渐变两端色（浅色淡渐变，对照原型卡面）。
fn category_gradient(cat: &str) -> (Color32, Color32) {
    match cat {
        "gold" => (Color32::from_rgb(0xFF, 0xFB, 0xEB), Color32::from_rgb(0xFE, 0xF3, 0xC7)),
        "blue" => (Color32::from_rgb(0xEF, 0xF6, 0xFF), Color32::from_rgb(0xDB, 0xEA, 0xFE)),
        "purple" => (Color32::from_rgb(0xF5, 0xF3, 0xFF), Color32::from_rgb(0xED, 0xE9, 0xFE)),
        "orange" => (Color32::from_rgb(0xFD, 0xF2, 0xF8), Color32::from_rgb(0xFC, 0xE7, 0xF3)),
        "indigo" => (Color32::from_rgb(0xF0, 0xF1, 0xFE), Color32::from_rgb(0xE0, 0xE7, 0xFF)),
        _ => (Color32::from_rgb(0xF3, 0xF4, 0xF6), Color32::from_rgb(0xE5, 0xE7, 0xEB)),
    }
}

fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()))
}

/// 在矩形内填充一个「上亮下深」的可圆角渐变（用多条横带近似，保证圆角完整）。
fn fill_gradient_rect(painter: &egui::Painter, rect: egui::Rect, c1: Color32, c2: Color32, radius: u8) {
    let steps = 12;
    let r = CornerRadius::same(radius);
    for i in 0..steps {
        let t = i as f32 / (steps as f32 - 1.0);
        let color = lerp_color(c1, c2, t);
        let y0 = rect.top() + rect.height() * (i as f32 / steps as f32);
        let y1 = rect.top() + rect.height() * ((i + 1) as f32 / steps as f32);
        let band = egui::Rect::from_min_max(
            egui::pos2(rect.left(), y0),
            egui::pos2(rect.right(), y1),
        );
        let corm = if i == 0 || i == steps - 1 { r } else { CornerRadius::ZERO };
        painter.rect_filled(band, corm, color);
    }
}

/// 卡片封面居中类别线稿图标：系列=播放三角、单视频=立方、书=书本。
fn paint_cover_icon(painter: &egui::Painter, rect: egui::Rect, kind: &str, color: Color32, size: f32) {
    let c = rect.center();
    let s = size / 2.0;
    let st = Stroke::new(1.8, color);
    if kind == "book" {
        // 闭合书本：外框 + 书脊线
        let rect2 = egui::Rect::from_min_max(
            egui::pos2(c.x - s * 0.7, c.y - s * 0.62),
            egui::pos2(c.x + s * 0.7, c.y + s * 0.62),
        );
        painter.rect_stroke(rect2, CornerRadius::same(3), st, egui::StrokeKind::Inside);
        painter.line_segment(
            [egui::pos2(c.x - s * 0.22, c.y - s * 0.62), egui::pos2(c.x - s * 0.22, c.y + s * 0.62)],
            st,
        );
    } else if kind == "single" {
        // 立方体：六边形轮廓 + 三条内部棱线
        let kx = s * 0.8;
        let ky = s * 0.48;
        let hex = [
            egui::pos2(c.x - kx, c.y - ky),
            egui::pos2(c.x + kx, c.y - ky),
            egui::pos2(c.x + kx * 1.15, c.y),
            egui::pos2(c.x + kx, c.y + ky),
            egui::pos2(c.x - kx, c.y + ky),
            egui::pos2(c.x - kx * 1.15, c.y),
            egui::pos2(c.x - kx, c.y - ky),
        ];
        painter.add(egui::Shape::line(hex.to_vec(), st));
        painter.line_segment(
            [egui::pos2(c.x, c.y - ky * 0.9), egui::pos2(c.x, c.y + ky * 0.9)],
            st,
        );
        painter.line_segment([egui::pos2(c.x, c.y), egui::pos2(c.x - kx * 0.95, c.y - ky * 0.55)], st);
        painter.line_segment([egui::pos2(c.x, c.y), egui::pos2(c.x + kx * 0.95, c.y - ky * 0.55)], st);
    } else {
        // 播放三角
        let pts = vec![
            egui::pos2(c.x - s * 0.55, c.y - s * 0.58),
            egui::pos2(c.x - s * 0.55, c.y + s * 0.58),
            egui::pos2(c.x + s * 0.62, c.y),
        ];
        painter.add(egui::Shape::convex_polygon(pts, Color32::TRANSPARENT, st));
    }
}

/// 圆角徽标（卡片封面上）。
fn paint_badge(painter: &egui::Painter, pos: egui::Pos2, text: &str, bg: Color32, fg: Color32) {
    let font = egui::FontId::proportional(10.5);
    let galley = painter.layout_no_wrap(text.to_string(), font.clone(), fg);
    let pad = egui::vec2(7.0, 2.5);
    let size = galley.size() + pad * 2.0;
    let r = egui::Rect::from_min_size(pos, size);
    painter.rect_filled(r, CornerRadius::same(255), bg);
    painter.galley(egui::pos2(r.left() + pad.x, r.center().y - galley.size().y / 2.0), galley, fg);
}

/// 类别 → 封面左上角徽标文字。
fn kind_badge_label(kind: &str, category: &str) -> &'static str {
    if kind == "book" || category == "orange" && kind != "series" {
        "书"
    } else if kind == "series" {
        "系列"
    } else {
        "视频"
    }
}

/// 封面右上角状态徽标文字。
fn card_status_text(n: &NoteCard) -> String {
    if n.status == "pending" {
        return "待处理".to_string();
    }
    if n.kind == "series" {
        let total = n.series.as_ref().and_then(|s| s.total.clone()).unwrap_or_default();
        if total.is_empty() {
            "已总结".to_string()
        } else {
            format!("已总结 {total} 讲")
        }
    } else if n.kind == "book" {
        "已蒸馏".to_string()
    } else {
        "已入库".to_string()
    }
}

fn card_status_color(n: &NoteCard) -> Color32 {
    if n.status == "pending" {
        Color32::from_rgb(0xB4, 0x53, 0x09)
    } else {
        Color32::from_rgb(0x15, 0x80, 0x3D)
    }
}

fn status_badge_bg(n: &NoteCard) -> Color32 {
    if n.status == "pending" {
        Color32::from_rgb(0xFE, 0xF3, 0xC7)
    } else {
        Color32::from_rgb(0xDC, 0xFC, 0xE7)
    }
}

/// 标题限制为两行：按宽度估算每行字数，超出截断加省略号。
fn clamp_two_lines(text: &str, width: f32, size: f32) -> String {
    let clean: String = text.chars().filter(|c| *c != '\u{200B}').collect();
    if clean.is_empty() {
        return clean;
    }
    let chars_per_line = ((width / size) as usize).max(3);
    let max_chars = chars_per_line * 2;
    let n = clean.chars().count();
    if n <= max_chars {
        clean
    } else {
        let mut out: String = clean.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

/// 卡片下方小标签：accent 浅底、6px 圆角。
fn card_tag(ui: &mut egui::Ui, text: &str) {
    egui::Frame::new()
        .fill(theme::accent_soft())
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(8, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(text).color(theme::accent()).size(11.0));
        });
}

/// 把图片纹理覆盖缩放进 (w,h)：超尺寸裁切、不足居中。
#[allow(dead_code)]
fn draw_img_cover(ui: &mut egui::Ui, tex: &egui::TextureHandle, rect: egui::Rect) {
    let sz = tex.size_vec2();
    if sz.x <= 0.0 || sz.y <= 0.0 {
        return;
    }
    let scale = (rect.width() / sz.x).max(rect.height() / sz.y);
    let disp = sz * scale;
    let img_rect = egui::Rect::from_center_size(rect.center(), disp);
    let uv = if disp.x >= rect.width() {
        let frac = rect.width() / disp.x;
        let lu = egui::pos2((1.0 - frac) / 2.0, 0.0);
        let ru = egui::pos2((1.0 + frac) / 2.0, 1.0);
        egui::Rect::from_min_max(lu, ru)
    } else {
        let frac = rect.height() / disp.y;
        let lu = egui::pos2(0.0, (1.0 - frac) / 2.0);
        let ru = egui::pos2(1.0, (1.0 + frac) / 2.0);
        egui::Rect::from_min_max(lu, ru)
    };
    ui.painter()
        .with_clip_rect(rect)
        .image(tex.id(), img_rect, uv, Color32::WHITE);
}

/// 把图片纹理按比例缩放进 (w,h)，居中。
fn draw_img_fit(ui: &mut egui::Ui, tex: &egui::TextureHandle, w: f32, h: f32) {
    let sz = tex.size_vec2();
    let scale = (w / sz.x).min(h / sz.y).min(1.0);
    let disp = sz * scale;
    ui.add(egui::Image::from_texture(tex).fit_to_exact_size(disp));
}

/// 筛选 chip（可点）：未选=白底描边+灰字；选中=紫底白字。
/// 顶部工具栏浅色描边小按钮（宽窗口显示 icon+文字；窄窗口仅图标并收进悬停提示）。
fn tool_action(ui: &mut egui::Ui, icon: &str, label: &str, enabled: bool, color: Color32, wide: bool) -> bool {
    let text = if wide {
        RichText::new(format!("{icon} {label}")).size(12.5).color(color)
    } else {
        RichText::new(icon).size(13.0).color(color)
    };
    let w = if wide { 74.0 } else { 26.0 };
    let click = ui.add_enabled(
        enabled,
        egui::Button::new(text)
            .frame(false)
            .min_size(egui::vec2(w, 30.0)),
    );
    click.on_hover_text(label).clicked()
}

/// 详情面板 tab（未选=文字灰；选中=紫底白字胶囊）。
fn detail_tab(ui: &mut egui::Ui, text: &str, selected: bool) -> egui::Response {
    let (fill, txt) = if selected {
        (theme::accent(), Color32::WHITE)
    } else {
        (Color32::TRANSPARENT, theme::muted())
    };
    egui::Frame::new()
        .fill(fill)
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(14, 6))
        .show(ui, |ui| {
            ui.label(RichText::new(text).color(txt).size(12.5).strong());
        })
        .response
        .interact(egui::Sense::click())
}

/// 顶部工具栏浅色描边小按钮。

fn filter_chip(ui: &mut egui::Ui, text: &str, selected: bool) -> egui::Response {
    let (fill, stroke, txt_color) = if selected {
        (theme::accent(), Stroke::new(1.0, theme::accent()), Color32::WHITE)
    } else {
        (theme::card_color(), Stroke::new(1.0, theme::border()), theme::muted())
    };
    egui::Frame::new()
        .fill(fill)
        .stroke(stroke)
        .corner_radius(CornerRadius::same(255))
        .inner_margin(Margin::symmetric(12, 5))
        .show(ui, |ui| {
            ui.label(RichText::new(text).color(txt_color).size(12.5).strong());
        })
        .response
        .interact(egui::Sense::click())
}

/// 通用 chip 按钮（分P条胶囊）：未选=浅紫底紫字；选中=紫底白字。
fn chip_button(ui: &mut egui::Ui, text: &str, selected: bool) -> egui::Response {
    let (fill, txt_color) = if selected {
        (theme::accent(), Color32::WHITE)
    } else {
        (theme::accent_soft(), theme::accent())
    };
    egui::Frame::new()
        .fill(fill)
        .corner_radius(CornerRadius::same(255))
        .inner_margin(Margin::symmetric(10, 4))
        .show(ui, |ui| {
            ui.label(RichText::new(text).color(txt_color).size(12.0).strong());
        })
        .response
        .interact(egui::Sense::click())
}

/// 文档流时间戳胶囊：[来源 mm:ss]。
fn time_pill(ui: &mut egui::Ui, t: &crate::app::DocTime) -> bool {
    let label = format!("[来源 {}]", t.mmss);
    egui::Frame::new()
        .fill(theme::accent_soft())
        .corner_radius(CornerRadius::same(255))
        .inner_margin(Margin::symmetric(6, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(label).color(theme::blue()).size(11.5).strong());
        })
        .response
        .interact(egui::Sense::click())
        .clicked()
}

/// 秒 → mm:ss。
fn mmss(sec: u32) -> String {
    format!("{:02}:{:02}", sec / 60, sec % 60)
}

/// CJK 断行提示：在中英/数字边界插入零宽空格，避免英文词被拦腰拆行。
fn zh(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len() + text.len() / 8 + 8);
    let is_cjk = |c: char| {
        matches!(c as u32, 0x2E80..=0x9FFF | 0xF900..=0xFAFF | 0xFF00..=0xFFEF)
    };
    for (i, &c) in chars.iter().enumerate() {
        if i > 0 {
            let prev = chars[i - 1];
            if (is_cjk(prev) && c.is_ascii_alphanumeric()) || (prev.is_ascii_alphanumeric() && is_cjk(c)) {
                out.push('\u{200B}');
            }
        }
        out.push(c);
    }
    out
}

// ---------------- M3 自由函数 ----------------

/// 叶子颜色（分类着色：历史/金融金黄、AI 蓝、营销紫、书橙）。
fn leaf_gold() -> Color32 { Color32::from_rgb(0xF5, 0x9E, 0x0B) }
fn leaf_blue() -> Color32 { Color32::from_rgb(0x3B, 0x82, 0xF6) }
fn leaf_purple() -> Color32 { Color32::from_rgb(0x8B, 0x5C, 0xF6) }
fn leaf_orange() -> Color32 { Color32::from_rgb(0xF9, 0x73, 0x16) }
fn leaf_default() -> Color32 { Color32::from_rgb(0x10, 0xB9, 0x81) }

fn leaf_color_for(cat: &str) -> Color32 {
    match cat {
        "gold" => leaf_gold(),
        "blue" => leaf_blue(),
        "purple" => leaf_purple(),
        "orange" => leaf_orange(),
        _ => leaf_default(),
    }
}

/// 来源胶囊：[来源 mm:ss]，点击返回 true。
fn src_pill(ui: &mut egui::Ui, label: &str) -> bool {
    egui::Frame::new()
        .fill(theme::accent_soft())
        .corner_radius(CornerRadius::same(255))
        .inner_margin(Margin::symmetric(6, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(label).color(theme::blue()).size(11.5).strong());
        })
        .response
        .interact(egui::Sense::click())
        .clicked()
}

/// 窄列思维导图知识点胶囊。
fn mid_chip(ui: &mut egui::Ui, text: &str, selected: bool) -> egui::Response {
    let (fill, txt) = if selected {
        (theme::accent(), Color32::WHITE)
    } else {
        (theme::accent_soft(), theme::accent())
    };
    egui::Frame::new()
        .fill(fill)
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(8, 4))
        .show(ui, |ui| {
            ui.label(RichText::new(zh(text)).color(txt).size(11.5));
        })
        .response
        .interact(egui::Sense::click())
}

/// 把文档流按 heading 分组（heading 之前内容归入「前言」）。
fn group_doc(doc: &[DocBlock]) -> Vec<ReaderSection> {
    let mut out: Vec<ReaderSection> = Vec::new();
    for b in doc {
        if b.block_type == "heading" {
            out.push(ReaderSection { heading: b.text.clone(), blocks: Vec::new() });
        } else if let Some(last) = out.last_mut() {
            last.blocks.push(b.clone());
        } else {
            out.push(ReaderSection { heading: "前言".into(), blocks: vec![b.clone()] });
        }
    }
    out
}

/// mm:ss / h:mm:ss → 秒。
fn mmss_to_sec(s: &str) -> u32 {
    let parts: Vec<&str> = s.split(':').collect();
    let n = parts.len();
    if n >= 2 {
        let sec: u32 = parts[n - 1].parse().ok().unwrap_or(0);
        let min: u32 = parts[n - 2].parse().ok().unwrap_or(0);
        if n >= 3 {
            let hr: u32 = parts[n - 3].parse().ok().unwrap_or(0);
            hr * 3600 + min * 60 + sec
        } else {
            min * 60 + sec
        }
    } else {
        s.parse().ok().unwrap_or(0)
    }
}

/// 从 "[来源 mm:ss]" 里抽出 mmss 数字串。
fn extract_mmss(inner: &str) -> Option<String> {
    let b = inner.as_bytes();
    let mut j = 0usize;
    while j < b.len() && !b[j].is_ascii_digit() {
        j += 1;
    }
    if j >= b.len() {
        return None;
    }
    let mut k = j;
    while k < b.len() && (b[k].is_ascii_digit() || b[k] == b':') {
        k += 1;
    }
    let s = &inner[j..k];
    if s.is_empty() { None } else { Some(s.to_string()) }
}

/// 把回答文本切成 文本/来源 片段。
fn parse_answer_segs(answer: &str) -> Vec<Seg> {
    let mut segs: Vec<Seg> = Vec::new();
    let bytes = answer.as_bytes();
    let n = bytes.len();
    let mut i = 0usize;
    let mut text_start = 0usize;
    while i < n {
        if bytes[i] == b'[' && answer[i..].starts_with("[来源") {
            if i > text_start {
                segs.push(Seg::Text(answer[text_start..i].to_string()));
            }
            // 找闭合 ']'
            let mut ci = i;
            while ci < n && bytes[ci] != b']' {
                ci += 1;
            }
            let end = if ci < n {
                let inner = &answer[i..ci];
                if let Some(mmss) = extract_mmss(inner) {
                    let sec = mmss_to_sec(&mmss);
                    segs.push(Seg::Src(format!("[来源 {}]", mmss), sec));
                } else {
                    segs.push(Seg::Text(answer[i..ci + 1].to_string()));
                }
                ci + 1
            } else {
                break; // 无闭合，剩余作文本
            };
            i = end;
            text_start = i;
        } else {
            i += 1;
        }
    }
    if text_start < n {
        segs.push(Seg::Text(answer[text_start..].to_string()));
    }
    segs
}

/// ask 响应解析：{answer, cost.cny}。
fn parse_ask(b: &str) -> Result<AiAnswer, String> {
    let v: serde_json::Value = serde_json::from_str(b).map_err(|e| e.to_string())?;
    let answer = v.get("answer").and_then(|x| x.as_str()).unwrap_or("").to_string();
    let cost = v
        .get("cost")
        .and_then(|c| c.get("cny"))
        .and_then(|x| x.as_f64())
        .map(|x| x as f32);
    Ok(AiAnswer { answer, cost })
}
