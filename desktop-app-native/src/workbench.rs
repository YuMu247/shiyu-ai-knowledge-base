//! 工作台（v0.6）：独立视图 —— 两栏布局（左栏工作流 | 中栏卡片墙/详情），无右列、无知识之树。
//!
//! - 左栏：品牌 + URL/解析/分P 工作流 + 设置/AI设置入口（底部）。
//! - 中栏：顶部工具栏（知识库标题/搜索/动作/筛选）+ 卡片墙（自适应 ≤4 列）。
//! - 详情面板：占满中栏，内含 tabs（总览/思维导图/全文）。
//! - AI 助手：选中笔记（详情打开）时从右侧滑入的独立浮层（宽 ~380、可 ✕ 关闭），
//!   与详情面板可同屏（浮层盖右缘、面板内容在左）。
//! - 设置 / AI 设置 → app.rs 弹窗；删除/导出/发布 → 通过 WbAction 交由 app.rs 执行。
//!
//! 说明 / 已知简化：
//! - 视频预览条为占位：封面缩略图 + 进度条 + 时间文本，点击文档流 [来源 mm:ss]
//!   胶囊会按 sec/总时长 百分比动画定位。不含真实播放器（本阶段不做）。
//! - 图片走后台线程 + 本模块自带纹理表（不占用 app.rs 的 textures 机制）。
//! - 分P批量提交 payload 与后端 /api/jobs/batch 结构一致（已核对）。

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::thread;
use std::time::Duration;

use egui::{Align2, Color32, CornerRadius, Margin, RichText, Stroke};

use crate::app::{DocBlock, NoteCard, NoteDetail, SeriesOverview};
use crate::http::{BatchCreated, BatchStatus, Http, Page, ResolveResult};
use crate::images;
use crate::state::Config;
use crate::video_player::Overlay;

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
    #[allow(dead_code)]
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

/// 任务完成 → 请求外层（app）保存进知识库。
#[derive(Clone)]
pub struct SaveReq {
    pub job_id: String,
    pub title: String,
    pub source: String,
    pub platform: String,
}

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
    /// 视频缓存状态：(note_id, cached)。
    VideoStatus(String, bool),
    /// 主题综述结果：(note_id, 标题)。
    OverviewCreated(Result<(String, String), String>),
    /// 成本估算结果：(提交快照, 估算值)。
    CostEstimated(WbCostConfirm, serde_json::Value),
}

// ---------------- AI 助手（浮层）类型 ----------------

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
#[allow(dead_code)]
enum Seg {
    Text(String),
    Src(String, u32),
}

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
    // 多选删除模式
    multi_select: bool,
    multi_sel: HashSet<String>,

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
    /// 当前多P系列的分P列表（从系列卡进入时记录；单条=空）。
    group_cards: Option<Vec<NoteCard>>,
    /// 已完成待保存的任务（由 app 消费后写入知识库）
    pending_saves: Vec<SaveReq>,
    saved_jobs: std::collections::HashSet<String>,
    /// 视频缓存状态（note_id → 是否已缓存可直接播放）
    video_cached: HashMap<String, bool>,
    // 本批任务是否已全部结束（用于「自动挂笔记」：完成后刷新文库并让解析栏动作定位新笔记）。
    wf_batch_done: bool,

    // 详情面板是否打开（内嵌阅读，带平滑滑入/淡入动画）
    detail_open: bool,
    detail_slide: f32,

    // 右列 AI 助手卡滑入滑出动画（0..1；1=AI 卡完全滑入）。
    ai_slide: f32,
    // AI 助手浮层是否展开（详情打开时默认 true；用户可 ✕ 关闭，此时详情独占中栏）。
    ai_panel_open: bool,
    // AI 对话
    ai_input: String,
    ai_log: Vec<AiMsg>,
    ai_asking: bool,
    ai_overview_open: bool,
    // 详情面板 tabs：0=总览 / 1=思维导图（全文并入总览）。
    detail_tab: usize,
    // 思维导图 tab 交互
    mid_mm_selected: Option<usize>,
    // 左栏底部「设置 / AI 设置」→ 置位，app.rs 检测后打开对应弹窗。
    open_settings: bool,
    open_ai_settings: bool,
    // 工具栏动作意图（app.rs 消费并执行：删除/导出/发布），重新生成在本模块内完成。
    action: Option<WbAction>,
    // 左栏「一键提交」前的成本确认弹窗（复用后端 cost-estimate 接口）。
    cost_confirm: Option<WbCostConfirm>,
    // 待二次确认删除的笔记 id（弹窗确认后向上层发 WbAction::Delete）。
    confirm_delete_id: Option<String>,
    /// 主题综述：弹窗/输入/生成状态。
    ov_popup: bool,
    ov_topic: String,
    ov_busy: bool,
    ov_msg: Option<String>,
    // 布局：中列（详情面板 overlay）与右列（AI 卡 overlay）的分配区域
    mid_rect: egui::Rect,
    right_rect: egui::Rect,
    detail_rect: egui::Rect,
    // 视频预览条区域（每帧上报给应用层，用于把 WebView2 播放器叠加到此处）。
    video_overlay: Option<Overlay>,
}

/// 工作台向上层（app.rs）发出的用户动作意图。
pub enum WbAction {
    /// 发布/导出：携带 note_id 与标题。
    Publish(String, String),
    Export(String, String),
    /// 删除：仅需 note_id。
    Delete(String),
    /// 多选删除：一次删除多个 note_id。
    DeleteMany(Vec<String>),
    /// 刷新知识库：对账磁盘目录（补入新视频/笔记）后重新拉取列表。
    RefreshLibrary,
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
            multi_select: false,
            multi_sel: HashSet::new(),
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
            group_cards: None,
            pending_saves: Vec::new(),
            saved_jobs: std::collections::HashSet::new(),
            video_cached: HashMap::new(),
            wf_batch_done: false,
            detail_open: false,
            detail_slide: 0.0,
            ai_slide: 0.0,
            ai_panel_open: true,
            ai_input: String::new(),
            ai_log: Vec::new(),
            ai_asking: false,
            ai_overview_open: true,
            detail_tab: 0,
            mid_mm_selected: None,
            mid_rect: egui::Rect::ZERO,
            right_rect: egui::Rect::ZERO,
            detail_rect: egui::Rect::ZERO,
            video_overlay: None,
            open_settings: false,
            open_ai_settings: false,
            action: None,
            cost_confirm: None,
            confirm_delete_id: None,
            ov_popup: false,
            ov_topic: String::new(),
            ov_busy: false,
            ov_msg: None,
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

    /// 卡片列表长度（调试用）。
    pub fn notes_len(&self) -> usize {
        self.notes.len()
    }

    /// 按 id 取卡片（调试/程序化打开用）。
    pub fn note_by_id(&self, id: &str) -> Option<NoteCard> {
        self.notes.iter().find(|n| n.id == id).cloned()
    }

    /// 卡片列表是否已就绪（调试自动打开用）。
    pub fn notes_ready(&self) -> bool {
        self.notes_loaded && !self.notes_loading
    }

    /// 取走所有待保存的完成任务（app 消费 → 写入知识库）。
    pub fn take_saves(&mut self) -> Vec<SaveReq> {
        std::mem::take(&mut self.pending_saves)
    }

    /// 知识库新增后标记卡片墙过期，下一帧自动刷新。
    pub fn mark_notes_stale(&mut self) {
        self.notes_loaded = false;
        self.notes_error = None;
    }

    /// 是否处于"需要自动重绘"状态（批量轮询进行中 / 有待保存任务 / 任务提交中等）。
    /// app 每帧据此 request_repaint_after，避免"后端已完成但 UI 要等鼠标"。
    pub fn wants_repaint(&self) -> bool {
        self.batch_polling() || !self.pending_saves.is_empty()
    }

    fn batch_polling(&self) -> bool {
        self.wf_batch_id.is_some() && !self.wf_batch_done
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

    /// 当前帧「视频预览条」区域（供应用层把 WebView2 播放器叠加到此处）。
    pub fn video_overlay(&self) -> Option<Overlay> {
        self.video_overlay.clone()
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
        // 每帧重置视频预览区上报（由 video_preview_inline 在渲染时按需填充）。
        self.video_overlay = None;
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

        // 调试：SHIYU_OPEN_NOTE=1 → 立即打开第一条笔记（截图验证用）。
        let open_id = std::env::var("SHIYU_OPEN_ID").ok();
        if (std::env::var("SHIYU_OPEN_NOTE").as_deref() == Ok("1") || open_id.is_some())
            && self.notes_loaded && !self.notes.is_empty()
            && self.active.is_none() && self.active_id.is_none()
        {
            let card = match &open_id {
                Some(id) => self
                    .notes
                    .iter()
                    .find(|n| n.id == *id)
                    .cloned()
                    .unwrap_or_else(|| self.notes[0].clone()),
                None => self.notes[0].clone(),
            };
            self.open_note(&card);
            // 调试：SHIYU_TAB=mm → 打开后切到「思维导图」tab（截图验证完整树渲染）。
            if std::env::var("SHIYU_TAB").as_deref() == Ok("mm") {
                self.detail_tab = 1;
            }
            // 调试：SHIYU_DEMO_ANSWER=1 → 注入一条 markdown 示例回答（验证加粗/来源胶囊渲染，不占 AI 额度）。
            if std::env::var("SHIYU_DEMO_ANSWER").as_deref() == Ok("1") {
                self.ai_log.push(AiMsg {
                    role: "a".into(),
                    text: "根据笔记内容，营销的核心要点如下：\n\n- **营销是企业经营的核心**，一切管理都服务于营销 [来源 00:22]\n- **营销与销售本质不同**：营销是整体活动，包括客户分析、定位、传播等；销售只是营销的最后一个环节 [来源 04:32]\n- **当代营销过程两步法**：① 先传播激发潜在客户好奇心，激起购买欲望  ② 最终购买 [来源 08:23]\n\n笔记里没有对“营销”给出一个单一的**定义式**表述，但以上内容概括了其核心内涵。".into(),
                    cost: Some(0.0016),
                });
            }
        }

        // 动画 / 加载中持续重绘（若非 busy，以下动画收敛后自会停止调度，空闲帧零重绘）。
        // 批量轮询进行中 / 有待保存任务时也保持低频重绘：否则后端已完成但 UI 要等鼠标。
        if self.notes_loading
            || self.active_loading
            || self.wf_resolving
            || self.wf_submitting
            || self.ai_asking
            || self.wants_repaint()
        {
            ui.ctx().request_repaint_after(Duration::from_millis(160));
        }
        // 详情卡平滑滑入/淡入（0..1）：开得快、收得慢，让详情/右列（AI卡+视频卡）关闭时有明显的收场动画。
        let d_target = if self.detail_open { 1.0 } else { 0.0 };
        let ddiff = d_target - self.detail_slide;
        let d_damp = if d_target > self.detail_slide { 0.45 } else { 0.16 };
        if ddiff.abs() > 0.004 {
            self.detail_slide += ddiff * d_damp;
            ui.ctx().request_repaint_after(Duration::from_millis(16));
        } else if self.detail_slide != d_target {
            self.detail_slide = d_target;
            // 关闭动画完成（滑到 0）后再清空详情数据，保证反向滑出可见。
            if !self.detail_open && self.active.is_some() {
                self.active = None;
                self.series = None;
                self.active_id = None;
                self.active_page = 0;
                self.detail_tab = 0;
                self.seek_target = 0.0;
                self.seek_display = 0.0;
            }
        }
        // AI 助手浮层滑入滑出（0..1）：详情打开且浮层展开时显示；同样开快收慢。
        let ai_target = if self.detail_open && self.ai_panel_open { 1.0 } else { 0.0 };
        let adiff = ai_target - self.ai_slide;
        let ai_damp = if ai_target > self.ai_slide { 0.5 } else { 0.2 };
        if adiff.abs() > 0.004 {
            self.ai_slide += adiff * ai_damp;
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

        // 详情卡：从顶部明显滑入，覆盖中栏卡片墙上方；关闭时反向滑出（slide>0 期间仍绘制）。
        if self.active.is_some() && (self.detail_open || self.detail_slide > 0.02) {
            self.detail_overlay(ui.ctx(), self.detail_rect);
        }

        // 删除二次确认弹窗（浅色大圆角）
        if self.confirm_delete_id.is_some() {
            self.delete_confirm_dialog(ui.ctx());
        }
        // 左栏「一键提交」成本确认弹窗
        if self.cost_confirm.is_some() {
            self.cost_confirm_dialog(ui.ctx());
        }
        // 主题综述弹窗
        if self.ov_popup {
            self.overview_dialog(ui.ctx());
        }
    }

    // ---------------- 弹窗：删除二次确认 / 成本确认 / 主题综述 ----------------

    /// 主题综述弹窗：输入主题 → 后台生成 → 完成后入知识库并刷新卡片墙。
    fn overview_dialog(&mut self, ctx: &egui::Context) {
        let mut close = false;
        let mut go = false;
        egui::Window::new("主题综述")
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .collapsible(false)
            .resizable(false)
            .fixed_size(egui::vec2(430.0, 208.0))
            .show(ctx, |ui| {
                ui.label(
                    RichText::new("主题综述")
                        .font(theme::bold_font(16.0))
                        .color(theme::text()),
                );
                ui.add_space(4.0);
                ui.label(
                    RichText::new("输入一个主题，把知识库里相关的笔记合并成一篇综述。")
                        .size(12.5)
                        .color(theme::muted()),
                );
                ui.add_space(8.0);
                let busy = self.ov_busy;
                ui.add_enabled(
                    !busy,
                    egui::TextEdit::singleline(&mut self.ov_topic)
                        .hint_text("例如：营销 / 金融压力 / AI 智能体")
                        .font(egui::FontId::proportional(15.0))
                        .desired_width(f32::INFINITY),
                );
                ui.add_space(8.0);
                if let Some(msg) = self.ov_msg.clone() {
                    ui.label(RichText::new(msg).size(12.0).color(theme::accent()));
                    ui.add_space(4.0);
                }
                ui.horizontal(|ui| {
                    if busy {
                        ui.spinner();
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add_enabled(
                                !busy && !self.ov_topic.trim().is_empty(),
                                egui::Button::new(
                                    RichText::new("生成综述")
                                        .size(13.0)
                                        .strong()
                                        .color(Color32::WHITE),
                                )
                                .fill(theme::accent())
                                .corner_radius(10.0),
                            )
                            .clicked()
                        {
                            go = true;
                        }
                        if ui.button("取消").clicked() {
                            close = true;
                        }
                    });
                });
            });
        if close {
            self.ov_popup = false;
            self.ov_msg = None;
        }
        if go {
            self.start_overview();
        }
    }

    /// 后台生成主题综述（POST /api/overview），完成回调 OverviewCreated。
    fn start_overview(&mut self) {
        let topic = self.ov_topic.trim().to_string();
        if topic.is_empty() || self.ov_busy {
            return;
        }
        let http = self.http.clone();
        let tx = self.tx.clone();
        let cfg = Config::load();
        let mut obj = serde_json::Map::new();
        obj.insert("topic".into(), topic.into());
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
        self.ov_busy = true;
        self.ov_msg = None;
        thread::spawn(move || {
            let r = http
                .post_json("/api/overview", &payload)
                .and_then(|b| {
                    let v: serde_json::Value =
                        serde_json::from_str(&b).map_err(|e| e.to_string())?;
                    if v["ok"].as_bool() == Some(true) {
                        let id = v["note_id"].as_str().unwrap_or("").to_string();
                        let title = v["title"].as_str().unwrap_or("综述").to_string();
                        Ok((id, title))
                    } else {
                        Err(v["detail"]
                            .as_str()
                            .map(|s| s.to_string())
                            .unwrap_or_else(|| "生成失败".to_string()))
                    }
                });
            let _ = tx.send(WbEvent::OverviewCreated(r));
        });
    }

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
                            self.notes = dedup_notes(n);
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
                            // 详情加载后自动查询视频缓存状态（轻量，不触发下载）
                            let id = self.active.as_ref().map(|x| x.entry.id.clone()).unwrap_or_default();
                            self.query_video_status(id);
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
                            self.wf_batch_done = false;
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
                    // 完成的任务 → 请求保存进知识库（防重复）
                    for j in &st.jobs {
                        if j.status == "done" && !self.saved_jobs.contains(&j.job_id) {
                            self.saved_jobs.insert(j.job_id.clone());
                            let src = self.wf_url.trim().to_string();
                            let platform = if src.contains("bilibili") { "bilibili" } else { "other" };
                            self.pending_saves.push(SaveReq {
                                job_id: j.job_id.clone(),
                                title: j.title.clone(),
                                source: src,
                                platform: platform.to_string(),
                            });
                        }
                    }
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
                WbEvent::AskResult(note_id, r) => {                    // 过期响应忽略（用户已切到其它笔记）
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
                WbEvent::OverviewCreated(r) => {
                    self.ov_busy = false;
                    match r {
                        Ok((_id, title)) => {
                            self.ov_popup = false;
                            self.ov_msg = Some(format!("已生成《{title}》——已放进知识库"));
                            self.mark_notes_stale();
                        }
                        Err(e) => self.ov_msg = Some(format!("生成失败：{e}")),
                    }
                }
                WbEvent::VideoStatus(id, cached) => {
                    self.video_cached.insert(id, cached);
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

    /// 打开笔记详情（供卡片点击与调试钩子共用）。
    pub fn open_note(&mut self, card: &NoteCard) {
        self.detail_slide = 0.0; // 每次打开从 0 起播滑入/淡入动画
        self.detail_open = true;
        self.ai_panel_open = true; // 每次打开详情默认展开 AI 助手浮层
        self.load_note(card.id.clone());
        if card.kind == "series" {
            if let Some(s) = &card.series {
                self.load_overview(s.id.clone());
            }
        }
    }

    fn close_detail(&mut self) {
        self.detail_open = false;
        self.group_cards = None;
        // 详情数据保留到滑出动画结束（动画循环在 slide 归 0 后再清空），实现反向退出。
    }

    /// 分P切换（系列）：标题旁 ‹ P2/5 › + 分P号快捷切换。无分P或单P时不显示。
    fn page_switcher(&mut self, ui: &mut egui::Ui, det: &NoteDetail) {
        let Some(ov) = self.series.clone() else {
            return;
        };
        let mut seen = std::collections::HashSet::new();
        let pages: Vec<_> = ov
            .pages
            .iter()
            .filter(|p| seen.insert(p.page.clone().unwrap_or_else(|| p.note_id.clone())))
            .cloned()
            .collect();
        if pages.len() <= 1 {
            return;
        }
        let idx = pages.iter().position(|p| p.note_id == det.entry.id).unwrap_or(0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 5.0;
            ui.label(RichText::new(format!("P{}/{} 分P", pages[idx].page.as_deref().unwrap_or("-"), pages.len())).color(theme::muted()).size(11.0));
            if ui.button("‹").on_hover_text("上一分P").clicked() {
                if let Some(p) = pages.get(idx.wrapping_sub(1)).cloned() {
                    if !p.note_id.is_empty() && p.note_id != det.entry.id {
                        self.load_note(p.note_id);
                    }
                }
            }
            if ui.button("›").on_hover_text("下一分P").clicked() {
                if let Some(p) = pages.get(idx + 1).cloned() {
                    if !p.note_id.is_empty() && p.note_id != det.entry.id {
                        self.load_note(p.note_id);
                    }
                }
            }
        });
    }

    /// 顶部动作行：重新生成 / 导出 MD / 发布飞书 / 删除。`wrap`=true 时自开右对齐布局；
    /// 详情头部已经处于右对齐布局中，传 false 直接内联渲染。
    fn action_row(&mut self, ui: &mut egui::Ui, enabled: bool, wide: bool, wrap: bool) {
        let flags = if wrap {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                action_buttons(ui, enabled, wide)
            })
            .inner
        } else {
            action_buttons(ui, enabled, wide)
        };
        self.apply_action_flags(flags);
    }

    /// 根据动作行返回的点击结果执行（删除/导出/发布/重新生成）。
    fn apply_action_flags(&mut self, f: ActFlags) {
        let selected_id = self.active.as_ref().map(|d| d.entry.id.clone());
        let sel_title = self
            .active
            .as_ref()
            .map(|d| d.entry.title.clone())
            .unwrap_or_default();
        if f.export {
            if let Some(id) = &selected_id {
                self.action = Some(WbAction::Export(id.clone(), sel_title.clone()));
            }
        }
        if f.publish {
            if let Some(id) = &selected_id {
                self.action = Some(WbAction::Publish(id.clone(), sel_title.clone()));
            }
        }
        if f.regen && self.active.is_some() {
            self.regen_active();
        }
        if f.delete {
            if let Some(id) = &selected_id {
                self.confirm_delete_id = Some(id.clone());
            }
        }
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
        self.ai_panel_open = true; // 切到新笔记默认重新展开 AI 助手浮层
        self.detail_tab = 0;
        self.mid_mm_selected = None;
    }

    // ---------------- 详情卡（浮层，从顶部明显滑入） ----------------

    fn detail_overlay(&mut self, ctx: &egui::Context, rect: egui::Rect) {
        let slide = self.detail_slide.clamp(0.0, 1.0);
        // 从顶部滑下：初始整体在上方（负偏移），滑到 0 落位，像网页版那张顶部面板。
        let y_off = -(1.0 - slide) * (rect.height() + 60.0);
        let pos = egui::pos2(rect.left(), rect.top() + y_off);
        egui::Area::new(egui::Id::new("wb_detail"))
            .fixed_pos(pos)
            .constrain(false)
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                ui.set_min_size(rect.size());
                ui.set_max_size(rect.size());
                egui::Frame::new()
                    .fill(theme::card_color())
                    .stroke(Stroke::new(1.0, theme::border()))
                    .corner_radius(CornerRadius::same(20))
                    .inner_margin(Margin::same(16))
                    .shadow(egui::Shadow { offset: [0, 10], blur: 30, spread: 0, color: Color32::from_rgba_unmultiplied(20, 24, 36, 40) })
                    .show(ui, |ui| {
                        let cw = (rect.width() - 32.0).max(320.0);
                        ui.set_width(cw);
                        self.detail_content(ui, cw);
                    });
            });
    }

    // ---------------- 右下角：当前视频 + 知识点时间轴 ----------------

    fn video_panel(&mut self, ui: &mut egui::Ui, det: &NoteDetail, w: f32, h: f32) {
        // 顶部：当前视频
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 14.0;
            self.video_preview_inline(ui, det);
        });
        ui.add_space(8.0);
        ui.separator();
        ui.add_space(4.0);

        let items = self.current_timeline(det);
        let cur = self.seek_display as u32;

        // 当前时间简介（随跳转更新）
        if let Some((_, tm, title, desc)) = items.iter().min_by_key(|(s, ..)| s.abs_diff(cur)) {
            if !desc.is_empty() {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("●").color(theme::accent()).size(11.0));
                    ui.label(RichText::new(format!("{} · {}", tm, title)).color(theme::accent()).size(11.5).strong());
                });
                ui.add(egui::Label::new(RichText::new(zh(desc)).size(11.5).color(theme::text())).wrap());
                ui.add_space(6.0);
            }
        }

        // 时间轴列表：受控固定高度区域，内容超出滚动，绝不把卡片底边顶穿。
        let tl_h = (h - 205.0).clamp(60.0, 340.0);
        ui.allocate_ui_with_layout(egui::vec2((w - 4.0).max(200.0), tl_h), egui::Layout::top_down(egui::Align::Min), |ui| {
            egui::ScrollArea::vertical()
                .id_salt("wb_video_tl")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                ui.set_width((w - 4.0).max(200.0));
                for (sec, tm, title, desc) in &items {
                    let on = sec.abs_diff(cur) < 4;
                    let bg = if on { theme::accent_soft_active() } else { theme::bg() };
                    egui::Frame::new()
                        .fill(bg)
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::symmetric(9, 6))
                        .show(ui, |ui| {
                            ui.set_width((w - 4.0).max(200.0));
                            ui.horizontal(|ui| {
                                let pill = egui::Frame::new()
                                    .fill(theme::accent_soft())
                                    .corner_radius(CornerRadius::same(255))
                                    .inner_margin(Margin::symmetric(7, 2))
                                    .show(ui, |ui| {
                                        ui.label(RichText::new(tm).color(theme::blue()).size(11.0).strong());
                                    })
                                    .response
                                    .interact(egui::Sense::click());
                                if pill.clicked() {
                                    self.seek_target = *sec as f32;
                                    // 真正跳转：打开源视频并定位到该秒。
                                    self.open_video_at(&det, *sec);
                                }
                                ui.label(RichText::new(zh(title)).size(12.0).strong().color(theme::text()));
                            });
                            if !desc.is_empty() {
                                ui.add_space(3.0);
                                ui.label(RichText::new(zh(desc)).size(11.5).color(theme::muted()));
                            }
                        });
                    ui.add_space(4.0);
                }
                });
        });
    }

    /// 当前知识点的章节/时间轴：优先 structured.timeline，回退 chapters → (秒, mm:ss, 标题, 简介)。
    fn current_timeline(&self, det: &NoteDetail) -> Vec<(u32, String, String, String)> {
        let mut out = Vec::new();
        for t in &det.structured.timeline {
            if t.time.is_empty() && t.title.is_empty() {
                continue;
            }
            let sec = mmss_to_sec(&t.time);
            let desc = if !t.desc.is_empty() { t.desc.clone() } else { t.event.clone() };
            out.push((sec, t.time.clone(), t.title.clone(), desc));
        }
        if out.is_empty() {
            for c in &det.structured.chapters {
                let sec = c.start.max(0.0) as u32;
                let text = if c.polished.is_empty() { c.text.clone() } else { c.polished.clone() };
                out.push((sec, mmss(sec), c.title.clone(), text));
            }
        }
        out
    }

    /// 解析当前笔记可播放的源视频地址（无则 None）。
    /// 顺序：entry.source → frontmatter(source/url/video_url/bvid/link) → 文档流中的首个 http 链接。
    fn video_source(&self, det: &NoteDetail) -> Option<String> {
        let src = det.entry.source.trim();
        if src.starts_with("http") {
            return Some(src.to_string());
        }
        for k in ["source", "url", "video_url", "bvid", "link"] {
            if let Some(v) = det
                .frontmatter
                .get(k)
                .and_then(|v| v.as_str())
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
            {
                if v.starts_with("http") {
                    return Some(v.to_string());
                }
            }
        }
        for b in &det.doc {
            if let Some((_, url)) = source_parts(&b.text) {
                return Some(url);
            }
        }
        None
    }

    /// 打开源视频并定位到 sec（B站：追加 t=<sec>；系列附带 p=<page>）。同时更新进度反馈。
    /// 定位视频到 sec（应用内播放器）：置 seek_target，由应用层同步到 WebView2 播放器 currentTime。
    /// 有可播放源时不再唤起系统浏览器（播放器为默认路径）。
    fn open_video_at(&mut self, det: &NoteDetail, sec: u32) {
        self.seek_target = sec as f32;
        let _has_src = self.video_source(det).is_some();
        // 无播放器（WebView2 创建失败 / 无源）时，进度动画仍给出定位反馈；来源胶囊不会静默丢失。
    }

    /// 紧凑版视频预览（缩略图 + 播放按钮 + 进度 + 已定位时间），不套卡片。
    /// 缩略图区即 WebView2 播放器叠加的「预览条」区域。
    fn video_preview_inline(&mut self, ui: &mut egui::Ui, det: &NoteDetail) {
        let entry = &det.entry;
        // 16:9 预览条缩略图：有可播放源时上报给应用层（视频播放器叠加此处）。
        let has_src = self.video_source(det).is_some();
        // 缩略图收窄（40%、封顶 160），给右侧标题/进度/状态留足宽度，避免视频与文字重叠/拥挤。
        let th_w = (ui.available_width() * 0.40).clamp(120.0, 160.0);
        let th_h = th_w * 9.0 / 16.0;
        let (th, th_resp) = ui.allocate_exact_size(egui::vec2(th_w, th_h), egui::Sense::click());
        if has_src {
            self.video_overlay = Some(Overlay {
                note_id: entry.id.clone(),
                rect: th,
                seek: self.seek_target,
            });
        }
        if th_resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if th_resp.clicked() {
            self.open_video_at(det, self.seek_display as u32);
        }
        if let Some(cover) = &entry.cover {
            let url = self.cover_url(cover);
            self.request_image(&entry.id, &url);
        }
        if let Some(tex) = self.textures.get(&entry.id) {
            let sz = tex.size_vec2();
            let scale = (th.width() / sz.x).max(th.height() / sz.y);
            let disp = sz * scale;
            let img_rect = egui::Rect::from_center_size(th.center(), disp);
            let uv = if disp.x >= th.width() {
                let frac = th.width() / disp.x;
                egui::Rect::from_min_max(egui::pos2((1.0 - frac) / 2.0, 0.0), egui::pos2((1.0 + frac) / 2.0, 1.0))
            } else {
                let frac = th.height() / disp.y;
                egui::Rect::from_min_max(egui::pos2(0.0, (1.0 - frac) / 2.0), egui::pos2(1.0, (1.0 + frac) / 2.0))
            };
            ui.painter().with_clip_rect(th).image(tex.id(), img_rect, uv, Color32::WHITE);
        } else {
            ui.painter().rect_filled(th, CornerRadius::same(8), Color32::from_rgb(0xEE, 0xF1, 0xF6));
            paint_cover_icon(ui.painter(), th, &entry.kind, theme::accent(), 20.0);
        }
        let pc = th.center();
        ui.painter().circle_filled(pc, 13.0, Color32::from_rgba_unmultiplied(0x4F, 0x46, 0xE5, 220));
        ui.painter().add(egui::Shape::convex_polygon(
            vec![egui::pos2(pc.x - 3.0, pc.y - 5.0), egui::pos2(pc.x - 3.0, pc.y + 5.0), egui::pos2(pc.x + 5.0, pc.y)],
            Color32::WHITE,
            Stroke::NONE,
        ));

        ui.vertical(|ui| {
            ui.set_width(ui.available_width());
            // 预览标题用短标题（一行），避免整条长笔记标题挤两行显得乱。
            let title = {
                let t = entry.title.replace("【", "").replace("】", "");
                let short: String = t.chars().take(24).collect();
                if t.chars().count() > 24 { format!("{short}…") } else { short }
            };
            ui.add(egui::Label::new(RichText::new(zh(&title)).size(12.0).strong().color(theme::text())).wrap());
            let total = entry.duration();
            let frac = if total > 0.0 { (self.seek_display / total).clamp(0.0, 1.0) } else { 0.0 };
            ui.add_space(4.0);
            let (bar, bar_resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 4.0), egui::Sense::click());
            if bar_resp.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if bar_resp.clicked() {
                if let Some(pos) = bar_resp.interact_pointer_pos() {
                    let f = ((pos.x - bar.left()) / bar.width().max(1.0)).clamp(0.0, 1.0);
                    self.open_video_at(det, (f * total as f32) as u32);
                }
            }
            ui.painter().rect_filled(bar, CornerRadius::same(2), Color32::from_rgb(0xE7, 0xE9, 0xEF));
            if frac > 0.0 {
                let fill = egui::Rect::from_min_max(bar.left_top(), egui::pos2(bar.left() + bar.width() * frac, bar.bottom()));
                ui.painter().rect_filled(fill, CornerRadius::same(2), theme::accent());
            }
            ui.add_space(3.0);
            // 缓存状态徽标：已缓存=可直接播放（紫）；未缓存=点击后下载（灰）
            let cached = self.video_cached.get(&entry.id).copied();
            if let Some(c) = cached {
                let (lbl, fg, bg) = if c {
                    ("已缓存 · 可播放", theme::accent(), theme::accent_soft())
                } else {
                    ("未缓存 · 点击下载", theme::muted(), Color32::from_rgb(0xEF, 0xF1, 0xF6))
                };
                let g = ui.painter().layout_no_wrap(lbl.to_string(), egui::FontId::proportional(10.5), fg);
                let pad = egui::vec2(7.0, 2.5);
                let sz = g.size() + pad * 2.0;
                let r = egui::Rect::from_min_size(ui.cursor().left_top(), sz);
                ui.painter().rect_filled(r, CornerRadius::same(255), bg);
                ui.painter().galley(
                    egui::pos2(r.left() + pad.x, r.center().y - g.size().y / 2.0),
                    g,
                    fg,
                );
                // 未缓存徽标可点击：触发应用内播放器加载（播放器 JS 随即触发后端下载）。
                if !c {
                    let resp = ui.interact(r, ui.id().with("wb_video_dl_badge"), egui::Sense::click());
                    if resp.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    if resp.clicked() {
                        self.open_video_at(det, self.seek_display as u32);
                    }
                }
                ui.add_space(sz.y + 4.0);
            }
            // 单行自动包裹：避免窄列里「已定位 08:17」与右侧「08:17 / 13:28」重叠。
            ui.add(
                egui::Label::new(
                    RichText::new(format!(
                        "已定位 {} / {}",
                        mmss(self.seek_display as u32),
                        mmss(total as u32)
                    ))
                    .color(if self.seek_target > 0.0 { theme::accent() } else { theme::muted() })
                    .size(11.5)
                    .strong(),
                )
                .wrap(),
            );
        });
    }

    // ---------------- 右列（布局渲染，铺满）：AI 2/3 + 视频 1/3 ----------------

    fn right_column(&mut self, ui: &mut egui::Ui, h: f32) {
        // 卡宽取右列实际分配宽度，并在 380 封顶：avoid 内容把卡底横向顶宽而贴到屏幕右缘。
        let w = ui.max_rect().width().clamp(240.0, 380.0);
        let gap = 16.0f32;
        let ai_h = ((h - gap) * 2.0 / 3.0).max(220.0);
        // AI 卡（2/3）：固定尺寸区域 + 裁剪，铺满且不顶破
        ui.allocate_ui_with_layout(egui::vec2(w, ai_h), egui::Layout::top_down(egui::Align::Min), |ui| {
            egui::Frame::new()
                .fill(theme::card_color())
                .stroke(Stroke::new(1.0, theme::border()))
                .corner_radius(CornerRadius::same(20))
                .inner_margin(Margin::same(14))
                .shadow(egui::Shadow { offset: [0, 6], blur: 24, spread: 0, color: Color32::from_rgba_unmultiplied(20, 24, 36, 24) })
                .show(ui, |ui| {
                    ui.set_width((w - 28.0).max(200.0));
                    ui.set_height((ai_h - 28.0).max(160.0));
                    self.ai_content(ui, ai_h);
                });
        });
        ui.add_space(gap);
        // 视频卡（1/3）
        let video_h = (h - gap - ai_h - 18.0).max(160.0);
        if let Some(d) = self.active.clone() {
            ui.allocate_ui_with_layout(egui::vec2(w, video_h), egui::Layout::top_down(egui::Align::Min), |ui| {
                // 用 Frame 定位（与左侧 AI 卡同款），背景落在右列光标处；完整圆角 + 内容卡内滚动。
                egui::Frame::new()
                    .fill(theme::card_color())
                    .stroke(Stroke::new(1.0, theme::border()))
                    .corner_radius(CornerRadius::same(20))
                    .inner_margin(Margin::same(14))
                    .shadow(egui::Shadow { offset: [0, 6], blur: 24, spread: 0, color: Color32::from_rgba_unmultiplied(20, 24, 36, 24) })
                    .show(ui, |ui| {
                        let iw = (w - 28.0).max(200.0);
                        let ih = (video_h - 28.0).max(120.0);
                        ui.set_width(iw);
                        ui.set_height(ih);
                        egui::ScrollArea::vertical()
                            .id_salt("wb_video_card")
                            .auto_shrink([false, false])
                            .max_height(ih)
                            .show(ui, |ui| {
                                self.video_panel(ui, &d, iw, ih);
                            });
                    });
            });
        }
    }

    fn ai_content(&mut self, ui: &mut egui::Ui, card_h: f32) {
        let w = ui.available_width();
        let det = self.active.clone();
        let kind = match &det {
            Some(d) => d.entry.kind.clone(),
            None => "single".to_string(),
        };
        // 头部（无关闭按钮；AI 只随内容开合）
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(egui::vec2(26.0, 26.0), egui::Sense::hover());
            ui.painter().rect_filled(r, CornerRadius::same(8), theme::accent());
            ui.painter().text(r.center(), Align2::CENTER_CENTER, "AI", egui::FontId::proportional(12.0), Color32::WHITE);
            ui.label(RichText::new(format!("AI 助手 · {}", if kind == "series" { "系列" } else { "知识" })).size(15.0).strong());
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

        // 对话/概况滚动区：按固定卡高计算视口高度，避免「卡变高→滚动区变高→卡更高」的循环。
        let sa_h = (card_h - 150.0).clamp(160.0, 900.0);
        egui::ScrollArea::vertical()
            .id_salt("wb_ai_chat")
            .max_height(sa_h)
            .stick_to_bottom(true)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.set_width(w - 16.0);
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
                    self.ai_bubble(ui, m, w - 16.0);
                }
                if self.ai_asking {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(RichText::new("思考中…").color(theme::muted()).size(11.5));
                    });
                }
                if let Some(d) = &det {
                    ui.add_space(6.0);
                    self.ai_overview(ui, d, w - 16.0);
                }
            });
        ui.add_space(4.0);

        // 底部输入栏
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

    /// 右列常驻 AI 助手：固定头部 + 可滚动对话/概况 + 底部输入，占满右列高度。
    fn ai_bubble(&mut self, ui: &mut egui::Ui, m: &AiMsg, w: f32) {
        if m.role == "q" {
            // 右侧气泡：限定行高，避免 right_to_left 把气泡拉伸占满滚动区高度。
            let font = egui::FontId::proportional(13.0);
            let text = zh(&m.text);
            let bubble_w = (w * 0.88).min(420.0);
            let galley = ui.painter().layout(text.clone(), font.clone(), Color32::WHITE, bubble_w);
            let row_h = (galley.size().y + 18.0).max(32.0);
            ui.allocate_ui_with_layout(
                egui::vec2(ui.available_width(), row_h),
                egui::Layout::right_to_left(egui::Align::Center),
                |ui| {
                egui::Frame::new()
                    .fill(theme::accent())
                    .corner_radius(CornerRadius::same(12))
                    .inner_margin(Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.add(egui::Label::new(RichText::new(text).color(Color32::WHITE).size(13.0)).wrap());
                    });
                },
            );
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

    /// 把回答按 markdown 渲染：标题/要点/段落 + 内联加粗 + 可点击 [来源 mm:ss]。
    fn render_answer_wrap(&mut self, ui: &mut egui::Ui, text: &str) {
        for raw in text.split('\n') {
            let line = raw.trim();
            if line.is_empty() {
                ui.add_space(2.0);
                continue;
            }
            // 块类型：1-3=标题 / 4=要点（- * 或数字.）/ 5=段落。
            let (kind, body): (u8, &str) = if let Some(r) = line.strip_prefix("#### ") { (3, r) }
                else if let Some(r) = line.strip_prefix("### ") { (2, r) }
                else if let Some(r) = line.strip_prefix("## ") { (2, r) }
                else if let Some(r) = line.strip_prefix("# ") { (1, r) }
                else if line.starts_with("- ") || line.starts_with("* ") { (4, &line[2..]) }
                else if line.chars().next().map_or(false, |c| c.is_ascii_digit()) && line.contains(". ") {
                    let k = line.find(". ").unwrap();
                    (4, &line[k + 2..])
                } else { (5, line) };
            let pieces = parse_inline(body);
            match kind {
                1 | 2 | 3 => {
                    let sz = if kind == 1 { 15.5 } else { 14.0 };
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        let (bar, _) = ui.allocate_exact_size(egui::vec2(3.0, 15.0), egui::Sense::hover());
                        ui.painter().rect_filled(bar, CornerRadius::same(2), theme::accent());
                        ui.add_space(7.0);
                        self.render_inline(ui, &pieces, sz, theme::text());
                    });
                    ui.add_space(2.0);
                }
                4 => {
                    ui.horizontal_wrapped(|ui| {
                        ui.add_space(2.0);
                        let (dot, _) = ui.allocate_exact_size(egui::vec2(14.0, 16.0), egui::Sense::hover());
                        ui.painter().circle_filled(dot.center() + egui::vec2(0.0, 2.0), 3.0, theme::accent());
                        self.render_inline(ui, &pieces, 13.0, theme::text());
                    });
                }
                _ => {
                    ui.horizontal_wrapped(|ui| {
                        self.render_inline(ui, &pieces, 13.0, theme::text());
                    });
                }
            }
            ui.add_space(3.0);
        }
    }

    /// 渲染一段内联片段：加粗/代码用 LayoutJob 拼成一段，[来源] 作为独立可点击胶囊跟随。
    fn render_inline(&mut self, ui: &mut egui::Ui, pieces: &[Inl], size: f32, color: Color32) {
        let mut job = egui::text::LayoutJob::default();
        let font = egui::FontId::proportional(size);
        let mono = egui::FontId::monospace(size);
        let mut has_text = false;
        for p in pieces {
            match p {
                Inl::T(t) => { has_text = true; job.append(&zh(t), 0.0, egui::TextFormat { font_id: font.clone(), color, ..Default::default() }); }
                Inl::B(t) => { has_text = true; job.append(&zh(t), 0.0, egui::TextFormat { font_id: theme::bold_font(size), color, ..Default::default() }); }
                Inl::C(t) => { has_text = true; job.append(&zh(t), 0.0, egui::TextFormat { font_id: mono.clone(), color: Color32::from_rgb(0x8A, 0x63, 0xD2), ..Default::default() }); }
                Inl::S(..) => {}
            }
        }
        if has_text {
            ui.add(egui::Label::new(job).wrap());
        }
        for p in pieces {
            if let Inl::S(lbl, sec) = p {
                if src_pill(ui, lbl) {
                    self.seek_target = *sec as f32;
                }
            }
        }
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

    /// 查询视频是否已缓存（GET /api/notes/{id}/video-status；不触发下载）。
    fn query_video_status(&mut self, id: String) {
        if id.is_empty() {
            return;
        }
        let http = self.http.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let cached = http
                .get_json(&format!("/api/notes/{id}/video-status"))
                .and_then(|b| {
                    let v: serde_json::Value = serde_json::from_str(&b).map_err(|e| e.to_string())?;
                    Ok(v["cached"].as_bool().unwrap_or(false))
                })
                .unwrap_or(false);
            let _ = tx.send(WbEvent::VideoStatus(id, cached));
        });
    }

    // ---------------- 详情面板 Tabs：总览 / 思维导图 / 全文 ----------------

    /// Tab 0：总览 —— E 分层知识卡：①一句话总结 ②核心结论｜章节要点（悬挂圆点+时间戳胶囊）
    /// ③详细总结（summary_md 结构化）④关键词 ⑤全文兜底。
    fn tab_overview(&mut self, ui: &mut egui::Ui, det: &NoteDetail) {
        let w = ui.available_width().max(200.0);
        let st = &det.structured;

        // ---------- ① 一句话总结 ----------
        let one = if !st.position.trim().is_empty() {
            st.position.trim().to_string()
        } else {
            st.summary.trim().to_string()
        };
        if !one.is_empty() {
            egui::Frame::new()
                .fill(theme::accent_soft())
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::symmetric(14, 11))
                .show(ui, |ui| {
                    ui.set_width(w - 28.0);
                    ui.label(
                        RichText::new("一句话总结")
                            .size(12.0)
                            .strong()
                            .color(theme::accent()),
                    );
                    ui.add_space(4.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(zc(&one)).size(16.0).color(theme::text()),
                        )
                        .wrap(),
                    );
                });
            ui.add_space(6.0);
        }

        // ---------- ② 核心结论｜章节要点（宽双栏 / 窄纵向） ----------
        let has_hl = !st.highlights.is_empty();
        let has_tl = !st.timeline.is_empty();
        if has_hl || has_tl {
            let wide = w >= 560.0;
            let mut render_hl = |ui: &mut egui::Ui, col_w: f32| {
                ui.set_width(col_w);
                ui.label(
                    RichText::new("核心结论")
                        .font(theme::bold_font(15.0))
                        .color(theme::text()),
                );
                ui.add_space(5.0);
                for h in st.highlights.iter().take(6) {
                    draw_bullet_item(ui, &zc(h), None, None);
                }
            };
            let mut render_tl = |ui: &mut egui::Ui, col_w: f32| {
                ui.set_width(col_w);
                ui.label(
                    RichText::new("章节要点")
                        .font(theme::bold_font(15.0))
                        .color(theme::text()),
                );
                ui.add_space(5.0);
                for t in st.timeline.iter().take(6) {
                    let sec = mmss_to_sec(&t.time);
                    draw_bullet_item(
                        ui,
                        &zc(&t.title),
                        Some((&t.time, sec as f32)),
                        Some(&mut self.seek_target),
                    );
                }
            };
            if wide && has_hl && has_tl {
                let col_w = ((w - 24.0) / 2.0).max(170.0);
                ui.horizontal_top(|ui| {
                    ui.add_space(0.0);
                    ui.allocate_ui_with_layout(
                        egui::vec2(col_w, 60.0),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| render_hl(ui, col_w),
                    );
                    ui.add_space(12.0);
                    ui.allocate_ui_with_layout(
                        egui::vec2(col_w, 60.0),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| render_tl(ui, col_w),
                    );
                });
            } else {
                if has_hl {
                    ui.allocate_ui_with_layout(
                        egui::vec2(w, 60.0),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| render_hl(ui, w),
                    );
                    ui.add_space(6.0);
                }
                if has_tl {
                    ui.allocate_ui_with_layout(
                        egui::vec2(w, 60.0),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| render_tl(ui, w),
                    );
                }
            }
            ui.add_space(4.0);
        }

        // ---------- ⑦ 详细总结（summary_md 结构化） ----------
        let md = st.summary_md.trim();
        if !md.is_empty() {
            ui.add_space(6.0);
            ui.label(
                RichText::new("详细总结")
                    .font(theme::bold_font(15.0))
                    .color(theme::text()),
            );
            ui.add_space(5.0);
            for (kind, text) in parse_summary_md(md) {
                let text = ci(&text);
                match kind {
                    Sm::H => {
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new(zh(&text))
                                .font(theme::bold_font(16.5))
                                .color(theme::text()),
                        );
                    }
                    Sm::Bullet => {
                        draw_bullet_item(ui, &zh(&text), None, None);
                    }
                    Sm::Quote => {
                        egui::Frame::new()
                            .fill(theme::accent_soft())
                            .corner_radius(CornerRadius::same(8))
                            .inner_margin(Margin::symmetric(12, 9))
                            .show(ui, |ui| {
                                ui.set_width(w - 26.0);
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(zh(&text))
                                            .italics()
                                            .size(15.0)
                                            .color(theme::text()),
                                    )
                                    .wrap(),
                                );
                            });
                    }
                    Sm::Para => {
                        ui.add(
                            egui::Label::new(
                                RichText::new(zh(&text)).size(15.0).color(theme::text()),
                            )
                            .wrap(),
                        );
                    }
                }
            }
        }

        // ---------- ⑦ 精华速览（主题分节 + 要点/引述/时间点） ----------
        if !st.essence.is_empty() {
            ui.add_space(6.0);
            ui.label(
                RichText::new("精华速览")
                    .font(theme::bold_font(15.0))
                    .color(theme::text()),
            );
            ui.add_space(5.0);
            for sec in st.essence.iter() {
                if sec.title.is_empty() {
                    continue;
                }
                ui.add_space(4.0);
                ui.label(
                    RichText::new(zh(&sec.title))
                        .size(12.5)
                        .strong()
                        .color(theme::accent()),
                );
                for p in sec.points.iter() {
                    let sec_t = mmss_to_sec(&p.time);
                    let txt = if !p.quote.is_empty() {
                        format!("{}——{}", zh(&p.title), zh(&p.quote))
                    } else {
                        zh(&p.title)
                    };
                    draw_bullet_item(
                        ui,
                        &txt,
                        if p.time.is_empty() { None } else { Some((&p.time, sec_t as f32)) },
                        Some(&mut self.seek_target),
                    );
                }
            }
        }

        // ---------- ⑦ 深度问答 ----------
        if !st.qa.is_empty() {
            ui.add_space(8.0);
            ui.label(
                RichText::new("深度问答")
                    .font(theme::bold_font(15.0))
                    .color(theme::text()),
            );
            ui.add_space(5.0);
            for qa in st.qa.iter().take(8) {
                if qa.q.is_empty() {
                    continue;
                }
                egui::Frame::new()
                    .fill(theme::bg())
                    .corner_radius(CornerRadius::same(9))
                    .inner_margin(Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.set_width(w - 26.0);
                        ui.label(
                            RichText::new(format!("Q  {}", zh(&qa.q)))
                                .size(14.5)
                                .strong()
                                .color(theme::text()),
                        );
                        ui.add_space(3.0);
                        ui.add(
                            egui::Label::new(
                                RichText::new(zh(&qa.a)).size(14.0).color(theme::text()),
                            )
                            .wrap(),
                        );
                    });
                ui.add_space(4.0);
            }
        }

        // ---------- ⑦ 术语解释 ----------
        if !st.glossary.is_empty() {
            ui.add_space(8.0);
            ui.label(
                RichText::new("术语解释")
                    .font(theme::bold_font(15.0))
                    .color(theme::text()),
            );
            ui.add_space(8.0);
            // 解析 + 三级兜底补术语名（数据源可能漏术语名）
            let mut items: Vec<(String, String)> = Vec::new();
            for g in st.glossary.iter().take(10) {
                let mut term = zh(&g.term).trim().to_string();
                let mut expl = zh(&g.def).trim().to_string();
                if expl.is_empty() {
                    continue;
                }
                // 一级：行内冒号 / 破折号拆分
                if term.is_empty() {
                    for sep in ["：", ":", "——", " - "] {
                        if let Some(i) = expl.find(sep) {
                            let head = expl[..i].trim();
                            if !head.is_empty()
                                && head.chars().count() <= 14
                                && !head.chars().any(|c| "。，；！？".contains(c))
                            {
                                term = head.to_string();
                                expl = expl[i + sep.len()..].trim().to_string();
                                break;
                            }
                        }
                    }
                }
                // 二级：关键词包含
                if term.is_empty() {
                    for k in &st.keywords {
                        let kk = zc(k);
                        if !kk.is_empty() && expl.contains(&kk) {
                            term = kk;
                            break;
                        }
                    }
                }
                // 三级：前 6 字当术语（加…），剩余为解释；句子≤8 字则术语留空
                if term.is_empty() {
                    if expl.chars().count() <= 8 {
                        term.clear();
                    } else {
                        let t: String = expl.chars().take(6).collect();
                        term = format!("{t}…");
                        expl = expl.chars().skip(6).collect::<String>().trim_start().to_string();
                    }
                }
                items.push((term, expl));
            }
            // 渲染：量测最长术语宽 → 术语右对齐黑加粗，解释从固定 x 起灰常规，12px 间隙
            let expl_font = egui::FontId::proportional(15.0);
            let term_font = theme::bold_font(15.0);
            let mut max_term_w = 0.0f32;
            for (t, _) in &items {
                if !t.is_empty() {
                    let tw = ui
                        .painter()
                        .layout_no_wrap(format!("{}：", t), term_font.clone(), Color32::BLACK)
                        .size()
                        .x;
                    max_term_w = max_term_w.max(tw);
                }
            }
            let gap = 12.0f32;
            for (term, expl) in &items {
                ui.horizontal_top(|ui| {
                    // 预留术语列宽；术语右对齐、与解释首行 top 对齐
                    let (rect, _) = ui.allocate_exact_size(egui::vec2(max_term_w, 22.0), egui::Sense::hover());
                    if !term.is_empty() {
                        let text = format!("{}：", term);
                        let galley = ui.painter().layout_no_wrap(text, term_font.clone(), Color32::BLACK);
                        ui.painter().galley(
                            egui::pos2(rect.right() - galley.size().x, rect.top()),
                            galley,
                            Color32::BLACK,
                        );
                    }
                    ui.add_space(gap);
                    // 解释：从固定 x 起、wrap（续行与首行同 x）
                    ui.add(
                        egui::Label::new(
                            RichText::new(expl).font(expl_font.clone()).color(Color32::from_gray(40)),
                        )
                        .wrap(),
                    );
                });
                ui.add_space(8.0);
            }
        }

        // ---------- ⑦ 关键词（受众人群已上移标题旁小标签） ----------
        if !st.keywords.is_empty() {
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                for k in st.keywords.iter().take(10) {
                    if k.trim().is_empty() {
                        continue;
                    }
                    ui.label(
                        RichText::new(zc(k))
                            .size(12.5)
                            .color(theme::accent()),
                    );
                }
            });
        }

        
// ---------- ⑧ 全文（清洗后正文；要点悬挂 bullet + 章节时间定位） ----------
        if !det.doc.is_empty() {
            ui.add_space(10.0);
            ui.label(
                RichText::new("全文")
                    .font(theme::bold_font(13.5))
                    .color(theme::text()),
            );
            ui.add_space(2.0);
            for b in &det.doc {
                self.doc_block(ui, b, det.entry.duration());
            }
        }
    }

    /// Tab 1：思维导图 —— 自绘层级树状导图（根/主题/子节点圆角块 + 肘形连线 + 时间戳 + 点击说明）。
    fn tab_mindmap(&mut self, ui: &mut egui::Ui, det: &NoteDetail) {
        let mm = &det.structured.mindmap;
        if mm.root.is_empty() && mm.children.is_empty() {
            ui.vertical_centered(|ui| {
                ui.add_space(16.0);
                ui.label(RichText::new("暂无聊点").color(theme::muted()).size(12.5));
            });
            return;
        }
        draw_mindmap_diagram(ui, mm, &mut self.mid_mm_selected);
    }

    // ---------------- 左右分栏（v0.6 单屏：左 360 | 中弹性，无右列） ----------------

    fn split(&mut self, ui: &mut egui::Ui) {
        let avail_h = ui.available_height();
        let body_w = ui.available_width();
        let gap = 14.0;

        // 两栏：左（工作流）| 中（知识阅读）。AI 助手不是常驻栏，点开内容时从右滑入浮层。
        let mut left_w = (body_w * 0.22).clamp(280.0, 344.0);
        let left_min = 260.0f32;
        let mid_min = 480.0f32;
        let mut mid_w = body_w - left_w - gap;
        // 先缩左栏保证中栏可读。
        while mid_w < mid_min && left_w > left_min {
            left_w -= 16.0;
            mid_w = body_w - left_w - gap;
        }
        mid_w = mid_w.max(0.0);
        // 详情打开/关闭动画期间均保持右列与详情卡；滑出归零后再真正收起。
        let detail_active = self.active.is_some() && (self.detail_open || self.detail_slide > 0.02);
        // 右列宽 = 380(卡) + 与中栏间隔 gap + 右缘 48px，保证卡片明显不贴边。
        let right_col_w = if detail_active { 380.0 + gap + 48.0 } else { 0.0 };
        let mid_alloc_w = (mid_w - right_col_w).max(0.0);

        use egui::{Layout, UiBuilder};
        let sense = egui::Sense::hover();

        ui.horizontal_top(|ui| {
            // 左栏：工作流（圆角卡片，与中/右同款：白底 + 细描边 + 圆角 + 阴影 + 边距）
            let (left_rect, _) = ui.allocate_exact_size(egui::vec2(left_w, avail_h), sense);
            let inset = 16.0f32;
            let card = left_rect.shrink(inset);
            let mut lu = ui.new_child(UiBuilder::new().max_rect(card).layout(Layout::top_down(egui::Align::Min)));
            egui::Frame::new()
                .fill(theme::card_color())
                .stroke(Stroke::new(1.0, theme::border()))
                .corner_radius(CornerRadius::same(20))
                .inner_margin(Margin::same(14))
                .shadow(egui::Shadow { offset: [0, 6], blur: 24, spread: 0, color: Color32::from_rgba_unmultiplied(20, 24, 36, 24) })
                .show(&mut lu, |ui| {
                    let cw = (card.width() - 28.0).max(200.0);
                    ui.set_width(cw);
                    self.workflow_brand(ui, cw);
                    egui::ScrollArea::vertical()
                        .id_salt("wb_left")
                        .max_height((card.height() - 196.0).max(120.0))
                        .auto_shrink([false, false])
                        .show(ui, |ui| self.workflow(ui));
                    self.workflow_footer(ui, cw);
                });
            drop(lu);
            ui.add_space(gap);

            // 中栏：详情打开时只占「整栏-右列」，详情卡从顶部滑入覆盖它；否则顶部工具栏 + 卡片墙。
            let (mid_rect, _) = ui.allocate_exact_size(egui::vec2(mid_alloc_w, avail_h), sense);
            self.mid_rect = mid_rect;
            let mut mu = ui.new_child(UiBuilder::new().max_rect(mid_rect).layout(Layout::top_down(egui::Align::Min)));
            // 详情打开时隐藏工具栏（让详情卡从顶部盖住整栏，恢复原观感）；idle 才显示工具栏。
            if !detail_active {
                self.mid_header(&mut mu, mid_alloc_w);
            }
            let content_top = mu.min_rect().bottom().max(mid_rect.top());
            let content_rect = egui::Rect::from_min_max(
                egui::pos2(mid_rect.left(), content_top),
                mid_rect.right_bottom(),
            );
            self.mid_rect = content_rect;
            // 详情打开时不铺卡片墙，避免其在右侧卡片空隙/Sliding 时透出残影；背景保持纯色。
            if !detail_active {
                let mut cu = ui.new_child(UiBuilder::new().max_rect(content_rect).layout(Layout::top_down(egui::Align::Min)));
                egui::ScrollArea::vertical()
                    .id_salt("wb_grid")
                    .max_height(content_rect.height())
                    .auto_shrink([false, false])
                    .show(&mut cu, |ui| self.cardwall(ui));
                drop(cu);
            }
            drop(mu);

            // 详情卡浮层落点（从顶部滑入）：覆盖整个中栏（右列已在布局中让出）。
            self.detail_rect = egui::Rect::from_min_max(
                egui::pos2(mid_rect.left() + 16.0, mid_rect.top() + 16.0),
                egui::pos2(mid_rect.right() - 16.0, mid_rect.bottom() - 16.0),
            );

            // 右列：AI 2/3 + 视频 1/3，铺满（布局渲染，可靠撑满）。
            if detail_active {
                let slide = self.detail_slide.clamp(0.0, 1.0);
                // 右列从右滑入：打开时 off 由右列宽→0，关闭时反向 0→右列宽滑出。
                let off = (1.0 - slide) * right_col_w;
                let rr = egui::Rect::from_min_max(
                    egui::pos2(mid_rect.right() + gap + off, mid_rect.top() + 16.0),
                    egui::pos2(mid_rect.right() + gap + off + 380.0, mid_rect.bottom() - 16.0),
                );
                self.right_rect = rr;
                let mut rc = ui.new_child(UiBuilder::new().max_rect(rr).layout(Layout::top_down(egui::Align::Min)));
                self.right_column(&mut rc, rr.height());
                drop(rc);
            } else {
                self.right_rect = egui::Rect::ZERO;
            }
        });
    }

    fn workflow_brand(&mut self, ui: &mut egui::Ui, _w: f32) {
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(32.0, 32.0), egui::Sense::hover());
            ui.painter().rect_filled(rect, CornerRadius::same(8), theme::accent());
            ui.painter().text(
                rect.center(),
                Align2::CENTER_CENTER,
                "拾",
                egui::FontId::proportional(15.5),
                Color32::WHITE,
            );
            ui.add_space(2.0);
            ui.label(RichText::new("拾语").size(19.5).strong().color(theme::text()));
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
        ui.add_space(22.0); // 底部安全距离（min 窗口不裁切，设置/AI 设置始终完整可见）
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
            // 该字段的文本选中高亮用淡蓝底 + 正文色字：既能看清选了哪些字，
            // 又避免之前那种刺眼的深紫块；同时防止 egui 用 selection.stroke.color
            // 重染选中文字导致文字变透明看不见。
            let sel = ui.visuals().selection.clone();
            ui.visuals_mut().selection.bg_fill = theme::accent_soft_active();
            ui.visuals_mut().selection.stroke = egui::Stroke::new(0.0, theme::text());
            ui.add(
                egui::TextEdit::singleline(&mut self.wf_url)
                    .hint_text("粘贴 B站 / 视频链接…")
                    .desired_width(w),
            );
            ui.visuals_mut().selection = sel;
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

        // 空态引导：无解析任务时显示浅灰小字（居中）。
        if self.wf_resolve.is_none() && !self.wf_resolving && self.wf_batch_jobs.is_empty() {
            ui.vertical_centered(|ui| {
                ui.add_space(14.0);
                ui.label(RichText::new("暂无解析任务，粘贴链接开始").color(theme::faint()).size(12.0));
            });
        }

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
            ui.add_space(6.0);
            self.wf_note_actions(ui, &r);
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
                // 自动挂笔记：本批完成后刷新文库，让解析栏「重新生成/导出/发布」能定位到新生成的笔记。
                if !self.wf_batch_done {
                    self.wf_batch_done = true;
                    self.reload_notes();
                }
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
                    // 长标题自动换行向下扩展（不再固定两行截断），随标题撑高标题卡。
                    ui.add(
                        egui::Label::new(
                            RichText::new(zh(&r.title)).size(13.0).strong().color(theme::text()),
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

    /// 解析完后在解析栏出现：重新生成 / 导出 MD / 发布飞书。按解析到的视频匹配已入库笔记执行。
    fn wf_note_actions(&mut self, ui: &mut egui::Ui, r: &ResolveResult) {
        let note = self
            .notes
            .iter()
            .find(|n| {
                (!r.bvid.is_empty() && n.source.contains(&r.bvid)) || n.title == r.title
            })
            .cloned();
        let mut do_regen = false;
        let mut do_export = false;
        let mut do_publish = false;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            do_regen = ui.button("↻ 重新生成").clicked();
            do_export = ui.button("⬇ 导出 MD").clicked();
            do_publish = ui.button("📤 发布飞书").clicked();
        });
        // 重置：清空当前解析结果与输入，便于解析完直接继续下一个视频。
        ui.add_space(6.0);
        if ui
            .add_sized(
                egui::vec2(ui.available_width(), 32.0),
                egui::Button::new(
                    RichText::new("↺ 重置 · 继续下一个")
                        .color(theme::muted())
                        .size(12.5)
                        .strong(),
                )
                .fill(theme::card_color())
                .stroke(Stroke::new(1.0, theme::border())),
            )
            .clicked()
        {
            self.wf_reset();
        }
        match &note {
            Some(n) => {
                if do_export {
                    self.action = Some(WbAction::Export(n.id.clone(), n.title.clone()));
                }
                if do_publish {
                    self.action = Some(WbAction::Publish(n.id.clone(), n.title.clone()));
                }
                if do_regen {
                    self.load_note(n.id.clone());
                    self.regen_active();
                }
            }
            None => {
                // 未匹配到已入库笔记：置空显示提示（由解析区文案引导先提交总结）
                if do_regen || do_export || do_publish {
                    // 无 toast 通道，这里仅在下方提示；实际动作不执行。
                }
            }
        }
    }

    fn task_item(&mut self, ui: &mut egui::Ui, j: &TaskItem) {
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            let pct = (j.progress * 100.0).round() as u32;
            let title = if !self.wf_batch_title.is_empty() {
                let full = format!("{} · P{}", self.wf_batch_title, j.index);
                let t: String = full.chars().take(36).collect();
                if full.chars().count() > 36 { format!("{t}…") } else { t }
            } else {
                format!("P{} {}", j.index, j.part)
            };
            let (st, color) = match j.status.as_str() {
                "done" => ("完成".to_string(), theme::success()),
                "error" => ("失败".to_string(), theme::danger()),
                "running" => (format!("{pct}%"), theme::accent()),
                _ => ("排队中".to_string(), theme::muted()),
            };
            // 标题：自动换行向下扩展（超长批次标题不撑宽卡片）。
            ui.add(
                egui::Label::new(RichText::new(title).size(13.0).strong().color(theme::text()))
                    .wrap(),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(RichText::new(st).color(color).size(11.0).strong());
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
                // 出错/路径信息必须栏内换行向下扩展，绝不横向撑宽卡片（超长 Command 会溢出）。
                ui.vertical(|ui| {
                    ui.set_width(ui.available_width());
                    ui.add(
                        egui::Label::new(RichText::new(meta).color(theme::muted()).size(10.5))
                            .wrap(),
                    );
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
        let h = 106.0;
        let (c1, c2) = kind_gradient(&n.kind);
        let (rect, _) = ui.allocate_exact_size(egui::vec2(w, h), egui::Sense::hover());
        let painter = ui.painter_at(rect);

        // 封面底：优先显示视频封面图，加载失败/无图再退回淡渐变 + 线稿图标。
        let tex = if n.cover.is_some() && !n.cover.as_deref().unwrap_or("").is_empty() {
            let url = self.cover_url(n.cover.as_deref().unwrap_or(""));
            self.request_image(&n.id, &url);
            self.textures.get(&n.id).cloned()
        } else {
            None
        };
        if let Some(tex) = tex {
            draw_img_cover(ui, &tex, rect);
            // 轻微暗化，保证上方徽标可读。
            ui.painter().rect_filled(rect, CornerRadius::same(8), Color32::from_rgba_unmultiplied(15, 23, 42, 26));
        } else {
            fill_gradient_rect(ui.painter(), rect, c1, c2, 8);
            paint_cover_icon(ui.painter(), rect, &n.kind, theme::accent(), 44.0);
        }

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

        // 右下角时长徽标（有值时显示，填充封面空白区）
        let total = n.duration();
        if total > 0.0 {
            let dur = mmss(total as u32);
            let f2 = egui::FontId::proportional(10.5);
            let g2 = painter.layout_no_wrap(dur.clone(), f2.clone(), Color32::WHITE);
            let pad2 = egui::vec2(7.0, 2.5);
            let sz2 = g2.size() + pad2 * 2.0;
            let r2 = egui::Rect::from_min_size(
                egui::pos2(rect.right() - 10.0 - sz2.x, rect.bottom() - 10.0 - sz2.y),
                sz2,
            );
            painter.rect_filled(r2, CornerRadius::same(255), Color32::from_rgba_unmultiplied(15, 23, 42, 150));
            painter.galley(egui::pos2(r2.left() + pad2.x, r2.center().y - g2.size().y / 2.0), g2, Color32::WHITE);
        }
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

        // 多P同名笔记 → 合并为「系列卡」（同 BV 一组：一组一卡，点击进分P表格）
        let items = group_cards(&filtered);

        let gap = 20.0;
        let full = ui.available_width().max(120.0);
        // 依据最小可读卡宽定列数并封顶（避免超宽屏排太多、太挤、甚至溢出）。
        const MAX_COLS: usize = 5;
        let min_w = 220.0;
        let max_w = 360.0;
        let cols = (((full + gap) / (min_w + gap)).floor() as usize).clamp(1, MAX_COLS);
        // 卡宽按列数填满，但封顶 max_w（超宽时留一点右距，也优于溢出/挤小）。
        let mut card_w = (full - gap * (cols as f32 - 1.0)) / cols as f32;
        card_w = card_w.min(max_w);

        let mut start = 0usize;
        while start < items.len() {
            ui.horizontal_top(|ui| {
                // 关闭默认 item_spacing，改用下方手动 gap，避免每列多出间距导致整行超出中栏。
                ui.spacing_mut().item_spacing.x = 0.0;
                for c in 0..cols {
                    if let Some(item) = items.get(start + c) {
                        ui.vertical(|ui| {
                            ui.set_width(card_w);
                            ui.set_min_width(card_w);
                            match item {
                                CardItem::Single(n) => {
                                    self.note_card(ui, n, card_w);
                                }
                                CardItem::Series { title, count, done, cards } => {
                                    self.series_card(ui, title, *count, *done, cards.clone(), card_w);
                                }
                            }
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

    /// 系列卡（多P合并入口）：封面渐变+「系列」徽标+「已总结 N 讲」状态 + 标题(系列名) + meta「共 N 讲 · 日期」。
    fn series_card(
        &mut self,
        ui: &mut egui::Ui,
        title: &str,
        count: usize,
        done: usize,
        cards: Vec<NoteCard>,
        card_w: f32,
    ) {
        let inner_w = (card_w - 28.0).max(150.0);
        let inner = theme::card().show(ui, |ui| {
            ui.set_width(inner_w);
            // 封面：优先首卡封面图（同 BV 复用纹理）；无图 → 渐变+系列图标 + 双徽标
            let h = 118.0;
            let (c1, c2) = kind_gradient("series");
            let (rect, _) = ui.allocate_exact_size(egui::vec2(inner_w, h), egui::Sense::hover());
            let mut img_ok = false;
            if let Some(first) = cards.first() {
                if let Some(cover) = &first.cover {
                    let url = self.cover_url(cover);
                    self.request_image(&first.id, &url);
                    if let Some(tex) = self.textures.get(&first.id) {
                        fill_gradient_rect(ui.painter(), rect, c1, c2, 8);
                        let sz = tex.size_vec2();
                        let scale = (rect.width() / sz.x).max(rect.height() / sz.y);
                        let disp = sz * scale;
                        let img_rect = egui::Rect::from_center_size(rect.center(), disp);
                        // 必须裁剪到封面矩形，否则缩放后的大图会向下溢出、盖住标题。
                        ui.painter()
                            .with_clip_rect(rect)
                            .image(
                                tex.id(),
                                img_rect,
                                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                                egui::Color32::WHITE,
                            );
                        img_ok = true;
                    }
                }
            }
            if !img_ok {
                fill_gradient_rect(ui.painter(), rect, c1, c2, 8);
                paint_cover_icon(ui.painter(), rect, "series", theme::accent(), 30.0);
            }
            paint_badge(
                &ui.painter_at(rect),
                egui::pos2(rect.left() + 10.0, rect.top() + 9.0),
                "系列",
                Color32::from_rgba_unmultiplied(255, 255, 255, 205),
                theme::accent(),
            );
            let st = format!("已总结 {done} 讲");
            let f = egui::FontId::proportional(10.5);
            let g = ui.painter().layout_no_wrap(st.clone(), f, Color32::from_rgb(0x15, 0x80, 0x3D));
            let pad = egui::vec2(7.0, 2.5);
            let sz = g.size() + pad * 2.0;
            let r = egui::Rect::from_min_size(
                egui::pos2(rect.right() - 10.0 - sz.x, rect.top() + 9.0),
                sz,
            );
            ui.painter().rect_filled(r, CornerRadius::same(255), Color32::from_rgb(0xDC, 0xFC, 0xE7));
            ui.painter().galley(
                egui::pos2(r.left() + pad.x, r.center().y - g.size().y / 2.0),
                g,
                Color32::from_rgb(0x15, 0x80, 0x3D),
            );

            ui.add_space(8.0);
            let title_h = 40.0f32;
            let (trect, _) = ui.allocate_exact_size(egui::vec2(inner_w, title_h), egui::Sense::hover());
            let mut tu = ui.new_child(egui::UiBuilder::new().max_rect(trect).layout(egui::Layout::top_down(egui::Align::Min)));
            tu.add(
                egui::Label::new(
                    RichText::new(clamp_lines(&zh(title), 13, 2)).size(14.5).strong().color(theme::text()),
                )
                .wrap(),
            );
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("共 {count} 讲")).size(11.5).color(theme::muted()));
                ui.label(RichText::new("·").size(11.5).color(theme::muted()));
                ui.label(RichText::new("点击查看分P").size(11.5).color(theme::muted()));
            });
            ui.add_space(6.0);
            ui.label(RichText::new(format!("P1 – P{count}")).size(11.0).color(theme::accent()));
        });
        if inner.response.interact(egui::Sense::click()).clicked() {
            // 打开系列：进入第一P详情 + 记录分P列表
            if let Some(first) = cards.first() {
                self.group_cards = Some(cards.clone());
                self.open_note(first);
            }
        }
    }

    /// 中栏顶部工具栏（固定 header，不随卡片滚动）：
    /// 第 1 行：知识库（27px 居中）｜第 2 行：搜索框(居中) + 右侧动作区(重新生成/导出/发布/删除)｜第 3 行：筛选胶囊 + 「共 N 条记录」。
    fn mid_header(&mut self, ui: &mut egui::Ui, w: f32) {
        let body_w = w.max(120.0);

        // 第 1 行：标题（居中）
        ui.vertical_centered(|ui| {
            ui.label(RichText::new("知识库").size(27.0).strong().color(theme::text()));
        });
        ui.add_space(4.0);

        // 第 2 行：搜索框（居中，上限 640）+ 右侧「主题综述」按钮
        let box_w = body_w.min(640.0);
        ui.horizontal(|ui| {
            ui.vertical_centered(|ui| {
                ui.add_sized(
                    egui::vec2(box_w.min(ui.available_width()), 38.0),
                    egui::TextEdit::singleline(&mut self.search)
                        .hint_text("搜索标题 / 来源 / 平台…")
                        .font(egui::FontId::proportional(16.0))
                        .vertical_align(egui::Align::Center)
                        .text_color(theme::text()),
                );
            });
            if ui
                .add(
                    egui::Button::new(
                        RichText::new("主题综述")
                            .size(13.0)
                            .strong()
                            .color(Color32::WHITE),
                    )
                    .fill(theme::accent())
                    .corner_radius(12.0)
                    .min_size(egui::vec2(0.0, 34.0)),
                )
                .on_hover_text("输入主题，把多篇笔记合并成一篇综述")
                .clicked()
            {
                self.ov_popup = true;
                self.ov_msg = None;
            }
            // 刷新：紧跟「主题综述」，位于搜索行右侧（新视频/笔记入库后无需重启即可看到）
            if ui
                .button(RichText::new("⟳ 刷新").size(12.5).strong())
                .on_hover_text("扫描文库目录：补入新视频/笔记（也可退出重进）")
                .clicked()
            {
                self.action = Some(WbAction::RefreshLibrary);
            }
        });
        ui.add_space(14.0); // 搜索框 → 筛选标签（卡片整体上移）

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
            // 「书 0」置灰（0.45 透明度 + 禁用点击）
            let book_zero = book == 0;
            if filter_chip_disabled(ui, &format!("书 {book}"), self.filter == "book", book_zero).clicked() {
                cur = "book".into();
            }
            self.filter = cur;
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_space(16.0); // 右侧留白，避免「多选/共 N 条」贴到窗口边缘被裁
                if self.notes_loading {
                    ui.spinner();
                }
                if self.multi_select {
                    if ui.button("✕ 退出多选").clicked() {
                        self.multi_select = false;
                        self.multi_sel.clear();
                    }
                    let n = self.multi_sel.len();
                    let del = ui.add_enabled(
                        n > 0,
                        egui::Button::new(RichText::new(format!("删除选中 ({n})"))
                            .color(Color32::WHITE)
                            .size(12.5)
                            .strong())
                        .fill(theme::danger()),
                    );
                    if del.clicked() {
                        let ids: Vec<String> = self.multi_sel.iter().cloned().collect();
                        self.action = Some(WbAction::DeleteMany(ids));
                        self.multi_select = false;
                        self.multi_sel.clear();
                    }
                } else {
                    let ms = ui.button("多选");
                    if ms.on_hover_text("勾选多张卡片后批量删除").clicked() {
                        self.multi_select = true;
                    }
                }
                ui.label(
                    RichText::new(format!("共 {total} 条记录"))
                        .color(theme::muted())
                        .size(12.5),
                );
            });
        });
        ui.add_space(6.0);
        ui.separator();
        ui.add_space(2.0);
    }

    fn note_card(&mut self, ui: &mut egui::Ui, n: &NoteCard, card_w: f32) {
        let inner_w = (card_w - 28.0).max(150.0);
        let inner = theme::card().show(ui, |ui| {
            ui.set_width(inner_w);
            // 封面（渐变+图标+badge）
            self.card_cover(ui, n, inner_w);
            ui.add_space(8.0);
            // 标题（统一每行最多 13 字、最多 2 行，超出末尾省略号，保障卡片等高、行宽一致）
            let title = clamp_lines(&zh(&n.title), 13, 2);
            // 固定 2 行高度，保证卡片等高（1 行也占 2 行的位置）。
            let title_h = 40.0f32;
            let (trect, _) = ui.allocate_exact_size(egui::vec2(inner_w, title_h), egui::Sense::hover());
            let mut tu = ui.new_child(egui::UiBuilder::new().max_rect(trect).layout(egui::Layout::top_down(egui::Align::Min)));
            tu.add(
                egui::Label::new(
                    RichText::new(title).size(14.5).strong().color(theme::text()),
                )
                .wrap(),
            );
            ui.add_space(2.0);
            // meta：日期 · 系列
            let date = if n.date.is_empty() {
                n.created_at.to_string()
            } else {
                n.date.clone()
            };
            // 平台名统一走映射（bilibili→B站 / other、空→视频），避免卡片显示原始 "other"。
            let series_label = n
                .series
                .as_ref()
                .map(|s| s.title.clone())
                .unwrap_or_else(|| platform_name(&n.platform).to_string());
            ui.horizontal(|ui| {
                ui.label(RichText::new(ellipsize_chars(&zh(&date), 11)).size(11.5).color(theme::muted()));
                ui.label(RichText::new("·").size(11.5).color(theme::muted()));
                ui.label(RichText::new(ellipsize_chars(&zh(&series_label), 10)).size(11.5).color(theme::muted()));
            });
            // tags：固定 2 行高（约 44px）；不足 2 行保持占位（卡片底边对齐），超量折叠为「+N」。
            self.note_tags(ui, n, inner_w);
        });
        let card_rect = inner.response.rect;
        if self.multi_select {
            let on = self.multi_sel.contains(&n.id);
            // 卡片左上角勾选框（覆盖在封面左上，略低于左上角以便与徽标区分）
            let cb = egui::Rect::from_center_size(
                egui::pos2(card_rect.left() + 18.0, card_rect.top() + 42.0),
                egui::vec2(18.0, 18.0),
            );
            ui.painter().rect_filled(cb, CornerRadius::same(5), Color32::from_rgba_unmultiplied(255, 255, 255, 230));
            ui.painter().rect_stroke(cb, CornerRadius::same(5), Stroke::new(1.5, theme::accent()), egui::StrokeKind::Inside);
            if on {
                ui.painter().text(cb.center(), egui::Align2::CENTER_CENTER, "✓", egui::FontId::proportional(13.0), theme::accent());
            }
            if inner.response.interact(egui::Sense::click()).clicked() {
                if on {
                    self.multi_sel.remove(&n.id);
                } else {
                    self.multi_sel.insert(n.id.clone());
                }
            }
        } else if inner.response.interact(egui::Sense::click()).clicked() {
            self.open_note(n);
        }
        // hover 态：紫描边高亮（上移动画简化为描边变化）
        if inner.response.hovered() {
            ui.painter().rect_stroke(
                card_rect,
                CornerRadius::same(20),
                Stroke::new(1.5, theme::accent_soft_active()),
                egui::StrokeKind::Inside,
            );
        }
    }

    /// 卡片 tags：固定 2 行高（约 44px），不足 2 行保持占位（底边对齐），超量折叠为「+N」胶囊。
    fn note_tags(&mut self, ui: &mut egui::Ui, n: &NoteCard, inner_w: f32) {
        ui.add_space(7.0);
        let row_h = 21.0f32;
        let max_rows = 2usize;
        let total_h = row_h * max_rows as f32;
        if n.tags.is_empty() {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(inner_w, total_h), egui::Sense::hover());
            let _ = rect;
            return;
        }
        // 每枚标签统一最多 6 字，超出省略号，保证标签行长短整齐。
        let tags: Vec<String> = n.tags.iter().map(|t| ellipsize_chars(t, 6)).collect();
        // 按字体度量把标签装进 max_rows 行；装不下的折叠为「+N」，放入最后一个空槽。
        let tag_w = |ui: &egui::Ui, t: &str| -> f32 {
            let galley = ui.painter().layout_no_wrap(t.to_string(), egui::FontId::proportional(11.0), Color32::WHITE);
            galley.size().x + 16.0
        };
        let mut rows: Vec<Vec<&String>> = vec![Vec::new()];
        let mut used = 0.0f32;
        let mut overflow = 0usize;
        for t in &tags {
            let w = tag_w(ui, t);
            if used + w > inner_w {
                if rows.len() >= max_rows {
                    overflow = tags.len() - rows.iter().map(|r| r.len()).sum::<usize>();
                    // 腾出 +N：若最后一行为空则用；否则从最后一行移除最后一个标签给 +N
                    if rows.last().map_or(false, |r| !r.is_empty()) {
                        rows.last_mut().unwrap().pop();
                        overflow += 1;
                    }
                    break;
                }
                rows.push(Vec::new());
                used = 0.0;
            }
            rows.last_mut().unwrap().push(t);
            used += w + 6.0;
        }
        // 渲染：固定 total_h 容器，逐行用 horizontal 精确排布（避免 wrapped 竖向溢出）。
        let (rect, _) = ui.allocate_exact_size(egui::vec2(inner_w, total_h), egui::Sense::hover());
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(egui::Layout::top_down(egui::Align::Min)));
        // 关闭默认间距，用与估算一致的 6px，避免标签把行撑出卡片。
        child.spacing_mut().item_spacing.x = 6.0;
        for row in &rows {
            child.horizontal(|ui| {
                for t in row {
                    let w = tag_w(ui, t);
                    card_tag(ui, t, w);
                }
            });
        }
        if overflow > 0 {
            child.horizontal(|ui| {
                card_tag(ui, &format!("+{overflow}"), inner_w);
            });
        }
    }

    // ---------------- 详情面板 ----------------

    fn detail_content(&mut self, ui: &mut egui::Ui, w: f32) {
        // 顶部：标题 + 关闭按钮（重新生成/导出/发布/删除已移到中栏顶部工具栏）
        ui.horizontal_top(|ui| {
            ui.set_width(w);
            let title = self
                .active
                .as_ref()
                .map(|d| d.entry.title.clone())
                .unwrap_or_else(|| "加载中…".to_string());
            let wide = w >= 900.0;
            let actions_w = if wide { 300.0 } else { 124.0 };
            let title_w = (w - actions_w - 48.0).max(120.0);
            ui.vertical(|ui| {
                ui.set_width(title_w);
                ui.add(
                    egui::Label::new(RichText::new(zh(&title)).size(17.0).strong().color(theme::text()))
                        .wrap(),
                );
                // 分P切换（系列）：放置在标题旁。
                if let Some(d) = self.active.clone() {
                    if d.entry.kind == "series" {
                        ui.add_space(4.0);
                        self.page_switcher(ui, &d);
                    }
                }
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::TOP), |ui| {
                if ui.button("✕").on_hover_text("关闭").clicked() {
                    self.close_detail();
                }
                ui.add_space(6.0);
                self.action_row(ui, true, wide, false);
            });
        });
        if let Some(d) = &self.active {
            // 元信息：平台（bilibili→B站 / other→视频 / 空→视频）· 日期 · 系列名（有则加）· 分类字（有则加）
            let platform = platform_name(&d.entry.platform);
            let date = if d.entry.date.is_empty() { "" } else { &d.entry.date };
            let series = d
                .entry
                .series
                .as_ref()
                .map(|s| s.title.clone())
                .filter(|s| !s.is_empty());
            let parts = vec![platform.to_string(), date.to_string()];
            let mut parts = parts;
            if let Some(s) = series {
                parts.push(s);
            }
            if !d.entry.category.is_empty() {
                parts.push(category_word(&d.entry.category).to_string());
            }
            let joined = parts
                .iter()
                .map(|p| if p.is_empty() { "视频".to_string() } else { p.clone() })
                .collect::<Vec<_>>()
                .join(" · ");
            ui.add(
                egui::Label::new(
                    RichText::new(joined)
                        .color(theme::muted())
                        .size(11.5),
                )
                .wrap(),
            );
            // 受众人群：标题旁小标签（来自 structured.audience）
            let aud = d.structured.audience.clone();
            if !aud.is_empty() {
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    for a in aud.iter().take(6) {
                        if a.trim().is_empty() {
                            continue;
                        }
                        let t = zh(a);
                        let g = ui.painter().layout_no_wrap(t.clone(), egui::FontId::proportional(10.5), theme::accent());
                        let pad = egui::vec2(7.0, 2.5);
                        let sz = g.size() + pad * 2.0;
                        let r = egui::Rect::from_min_size(ui.cursor().left_top(), sz);
                        ui.painter().rect_filled(r, CornerRadius::same(255), theme::accent_soft());
                        ui.painter().galley(
                            egui::pos2(r.left() + pad.x, r.center().y - g.size().y / 2.0),
                            g,
                            theme::accent(),
                        );
                        ui.add_space(sz.x + 8.0);
                    }
                });
            }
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

        // 分P条：优先本地组（多P合并后的分P表格）；否则回退系列 overview。
        let group = self.group_cards.clone();
        if let Some(gc) = group {
            if gc.len() > 1 {
                egui::ScrollArea::vertical()
                    .id_salt("wb_pagepills")
                    .max_height(96.0)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.set_width(w - 34.0);
                        for (i, c) in gc.iter().enumerate() {
                            let current = c.id == d.entry.id;
                            let pn = p_of(&c.source);
                            let label = if pn > 0 {
                                format!("P{pn} {}", clamp_p(&c.title, 14))
                            } else {
                                format!("P{} {}", i + 1, clamp_p(&c.title, 14))
                            };
                            if chip_button(ui, &label, current).clicked() {
                                if !current {
                                    self.load_note(c.id.clone());
                                }
                            }
                        }
                    });
                ui.add_space(6.0);
            }
        } else if d.entry.kind == "series" {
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

        // Tabs：总览 / 思维导图（全文并入总览，只留两 tab）
        let tabs = ["总览", "思维导图"];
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
                    _ => self.tab_overview(ui, &d),
                }
            });
    }

    // 视频预览条（成品化）
    #[allow(dead_code)]
    fn vpbar(&mut self, ui: &mut egui::Ui, entry: &NoteCard) {
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                // 缩略图：图片加载成功用图，否则浅灰占位；覆紫色播放按钮（圆底三角，居中）。
                let (thumb_rect, _) = ui.allocate_exact_size(egui::vec2(110.0, 62.0), egui::Sense::hover());
                if let Some(cover) = &entry.cover {
                    let url = self.cover_url(cover);
                    self.request_image(&entry.id, &url);
                }
                if let Some(tex) = self.textures.get(&entry.id) {
                    // 覆图：按 cover 裁剪绘制到拇指区
                    let sz = tex.size_vec2();
                    let scale = (thumb_rect.width() / sz.x).max(thumb_rect.height() / sz.y);
                    let disp = sz * scale;
                    let img_rect = egui::Rect::from_center_size(thumb_rect.center(), disp);
                    let uv = if disp.x >= thumb_rect.width() {
                        let frac = thumb_rect.width() / disp.x;
                        egui::Rect::from_min_max(egui::pos2((1.0 - frac) / 2.0, 0.0), egui::pos2((1.0 + frac) / 2.0, 1.0))
                    } else {
                        let frac = thumb_rect.height() / disp.y;
                        egui::Rect::from_min_max(egui::pos2(0.0, (1.0 - frac) / 2.0), egui::pos2(1.0, (1.0 + frac) / 2.0))
                    };
                    ui.painter().with_clip_rect(thumb_rect).image(tex.id(), img_rect, uv, Color32::WHITE);
                } else {
                    ui.painter().rect_filled(thumb_rect, CornerRadius::same(8), Color32::from_rgb(0xEE, 0xF1, 0xF6));
                    paint_cover_icon(ui.painter(), thumb_rect, &entry.kind, theme::accent(), 22.0);
                }
                // 播放按钮：圆底紫 + 三角，居中于缩略图之上
                let pr = 15.0f32;
                let pc = thumb_rect.center();
                ui.painter().circle_filled(pc, pr, Color32::from_rgba_unmultiplied(0x4F, 0x46, 0xE5, 230));
                ui.painter().add(egui::Shape::convex_polygon(
                    vec![
                        egui::pos2(pc.x - 4.0, pc.y - 6.0),
                        egui::pos2(pc.x - 4.0, pc.y + 6.0),
                        egui::pos2(pc.x + 6.0, pc.y),
                    ],
                    Color32::WHITE,
                    Stroke::NONE,
                ));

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
                    ui.add_space(5.0);
                    let bar_h = 5.0f32;
                    let (bar_rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), bar_h), egui::Sense::hover());
                    // 浅灰底 + 紫填充 + 圆点播放头
                    ui.painter().rect_filled(bar_rect, CornerRadius::same(3), Color32::from_rgb(0xE7, 0xE9, 0xEF));
                    if frac > 0.0 {
                        let fill = egui::Rect::from_min_max(bar_rect.left_top(), egui::pos2(bar_rect.left() + bar_rect.width() * frac, bar_rect.bottom()));
                        ui.painter().rect_filled(fill, CornerRadius::same(3), theme::accent());
                        let knob = egui::pos2(bar_rect.left() + bar_rect.width() * frac, bar_rect.center().y);
                        ui.painter().circle_filled(knob, 5.0, theme::accent());
                        ui.painter().circle_filled(knob, 2.5, Color32::WHITE);
                    }
                    ui.add_space(3.0);
                    ui.horizontal(|ui| {
                        // 已定位状态标签（未定位：目标 0 且展示 00:00；有定位则显示 mm:ss）
                        ui.label(
                            RichText::new(format!("已定位 {}", mmss(self.seek_display as u32)))
                                .color(if self.seek_target > 0.0 { theme::accent() } else { theme::muted() })
                                .size(12.5)
                                .strong(),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(RichText::new("MEDIA PREVIEW").color(theme::faint()).size(9.5));
                            ui.label(
                                RichText::new(format!("{} / {}", mmss(self.seek_display as u32), mmss(total as u32)))
                                    .color(theme::muted())
                                    .size(12.5),
                            );
                        });
                    });
                });
            });
        });
    }

    fn doc_block(&mut self, ui: &mut egui::Ui, b: &DocBlock, _total: f32) {
        // 来源 URL 隐藏：`📎 来源：https://...` 或 `source: https://...` → 「来源：B站/视频」+ 可点击短文本。
        if let Some((label_text, url)) = source_parts(&b.text) {
            ui.horizontal(|ui| {
                ui.label(RichText::new(&label_text).size(12.5).color(theme::muted()));
                if ui.add(egui::Label::new(RichText::new(short_url(&url)).size(12.5).color(theme::blue())).sense(egui::Sense::click()))
                    .on_hover_text(&url)
                    .clicked()
                {
                    open_url(&url);
                }
            });
            ui.add_space(4.0);
            return;
        }
        match b.block_type.as_str() {
            "heading" => {
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    let (bar, _) = ui.allocate_exact_size(egui::vec2(3.0, 19.0), egui::Sense::hover());
                    ui.painter().rect_filled(bar, CornerRadius::same(2), theme::accent());
                    ui.add_space(8.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(zh(&b.text))
                                .font(theme::bold_font(18.5))
                                .color(theme::text()),
                        )
                        .wrap(),
                    );
                    if let Some(t) = &b.time {
                        if time_pill(ui, t) {
                            self.seek_target = t.sec as f32;
                        }
                    }
                });
            }
            "para" => {
                ui.horizontal_wrapped(|ui| {
                    ui.add(egui::Label::new(RichText::new(zh(&b.text)).size(15.5).color(theme::text())).wrap());
                    if let Some(t) = &b.time {
                        if time_pill(ui, t) {
                            self.seek_target = t.sec as f32;
                        }
                    }
                });
            }
            "bullet" => {
                // 统一悬挂 bullet（与 E 卡三处同一函数/常量）：长文本换行续行与文字列对齐
                let tp = b.time.as_ref().map(|t| (t.mmss.as_str(), t.sec as f32));
                draw_bullet_item(ui, &zc(&b.text), tp, Some(&mut self.seek_target));
            }
            "code" => {
                egui::Frame::new()
                    .fill(egui::Color32::from_rgb(0x1E, 0x21, 0x2A))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::same(12))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(RichText::new("代码").color(egui::Color32::from_rgb(0x8B, 0x93, 0xA8)).size(10.5).strong());
                        ui.add_space(4.0);
                        ui.add(
                            egui::Label::new(RichText::new(&b.text).monospace().size(12.5).color(egui::Color32::from_rgb(0xD2, 0xD6, 0xDF)))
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
                    egui::Label::new(RichText::new(zh(&b.text)).size(15.5).color(theme::text()))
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

    /// 重置解析：清空当前 URL / 解析结果 / 已勾选分P / 任务列表，便于解析完直接继续下一个视频。
    fn wf_reset(&mut self) {
        self.wf_url.clear();
        self.wf_resolve = None;
        self.wf_resolve_error = None;
        self.wf_resolving = false;
        self.wf_pages_checked.clear();
        self.wf_submitting = false;
        // 连任务列表一起清空，避免残留的进度条/任务卡片。
        self.wf_batch_jobs.clear();
        self.wf_batch_error = None;
        self.wf_batch_id = None;
        self.wf_batch_title.clear();
        self.wf_batch_done = false;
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
                    // 标题自动换行向下扩展，避免长标题把解析栏横向挤出、碰到知识卡。
                    let head = if p.part.is_empty() {
                        format!("第{}集", p.index)
                    } else {
                        p.part.clone()
                    };
                    ui.vertical(|ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!("P{}", p.index))
                                    .size(12.5)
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
                        });
                        ui.add_space(2.0);
                        ui.add(
                            egui::Label::new(
                                RichText::new(head)
                                    .size(13.0)
                                    .strong()
                                    .color(if c { theme::text() } else { theme::muted() }),
                            )
                            .wrap(),
                        );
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

/// 卡片墙去重兜底：按「系列id+分P」或「标题+平台+时长」合并重复卡片（历史重跑产生）。
/// 保留第一张（后端 `_entries` 已按 created_at 倒序，第一张即最新）。
fn dedup_notes(notes: Vec<NoteCard>) -> Vec<NoteCard> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out: Vec<NoteCard> = Vec::new();
    for n in notes {
        let key = if n.kind == "series" {
            match &n.series {
                Some(s) => format!("s:{}:{}", s.id, s.page.clone().unwrap_or_default()),
                None => format!("t:{}:{}:{}:{}", n.title, n.platform, n.kind, n.duration()),
            }
        } else {
            format!("n:{}:{}:{}:{}", n.title, n.platform, n.kind, n.duration())
        };
        if seen.insert(key) {
            out.push(n);
        }
    }
    out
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

/// 类别 → (渐亮, 渐深) 封面渐变两端色：按 kind 强映射（系列淡紫/视频淡蓝/书淡粉/未知淡灰）。
// ---------------- 卡片墙：多P系列合并 ----------------

#[derive(Clone)]
enum CardItem {
    Single(NoteCard),
    Series {
        title: String,
        count: usize,
        done: usize,
        cards: Vec<NoteCard>,
    },
}

/// 从 source 提取 BV 号（同 BV = 同系列，多P合并为一组）。
fn bv_of(src: &str) -> Option<String> {
    let bytes = src.as_bytes();
    for i in 0..bytes.len().saturating_sub(11) {
        if &bytes[i..i + 2] == b"BV" {
            let tail = &src[i + 2..i + 12];
            if tail.chars().all(|c| c.is_ascii_alphanumeric()) {
                return Some(src[i..i + 12].to_string());
            }
        }
    }
    None
}

/// 从 source 提取 p=N（分P页码）；无则 0。
fn p_of(src: &str) -> u32 {
    let low = src.to_lowercase();
    for key in ["p=", "&p=", "?p="] {
        if let Some(i) = low.find(key) {
            let rest = &low[i + key.len()..];
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if !digits.is_empty() {
                return digits.parse().unwrap_or(0);
            }
        }
    }
    0
}

/// 系列标题：去掉「· P1 x.x」段。
fn series_title_of(first: &str) -> String {
    if let Some(i) = first.find("· P") {
        return first[..i].trim().to_string();
    }
    first.to_string()
}

/// 同 BV 合并 → CardItem 列表。保持 notes 顺序（后端按 created_at 倒序＝最新在前），
/// 系列卡放在其第一条（最新一条）所在位置，因此新解析卡始终排到左上角，旧卡顺序递归后移。
fn group_cards(notes: &[NoteCard]) -> Vec<CardItem> {
    let mut items: Vec<CardItem> = Vec::new();
    // bv -> 该组代表卡在 items 中的位置
    let mut pos: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    // bv -> 组内成员（含第一条）
    let mut members: std::collections::HashMap<String, Vec<NoteCard>> = std::collections::HashMap::new();
    for n in notes {
        match bv_of(&n.source) {
            Some(bv) => {
                if !pos.contains_key(&bv) {
                    pos.insert(bv.clone(), items.len());
                    items.push(CardItem::Single(n.clone()));
                }
                members.entry(bv).or_default().push(n.clone());
            }
            None => {
                items.push(CardItem::Single(n.clone()));
            }
        }
    }
    // 成员>1 的组升级为系列卡，置于其第一条所在位置（组内按 p 排序）。
    for (bv, mut cards) in members {
        if cards.len() > 1 {
            let idx = pos[&bv];
            cards.sort_by_key(|c| p_of(&c.source));
            let title = series_title_of(&cards[0].title);
            let done = cards.iter().filter(|c| c.status == "ok").count();
            items[idx] = CardItem::Series {
                title,
                count: cards.len(),
                done,
                cards,
            };
        }
    }
    items
}

/// 标题截断（分P条用）：去重空格 + 取前 N 字。
fn clamp_p(s: &str, n: usize) -> String {
    let t: String = s.chars().filter(|c| *c != '\n').collect();
    t.chars().take(n).collect()
}

fn kind_gradient(kind: &str) -> (Color32, Color32) {
    match kind {
        "series" => (Color32::from_rgb(0xF5, 0xF3, 0xFF), Color32::from_rgb(0xED, 0xE9, 0xFE)),
        "single" => (Color32::from_rgb(0xEF, 0xF6, 0xFF), Color32::from_rgb(0xDB, 0xEA, 0xFE)),
        "book" => (Color32::from_rgb(0xFD, 0xF2, 0xF8), Color32::from_rgb(0xFC, 0xE7, 0xF3)),
        "summary" => (Color32::from_rgb(0xEC, 0xFB, 0xFF), Color32::from_rgb(0xDD, 0xF3, 0xFE)),
        _ => (Color32::from_rgb(0xF8, 0xFA, 0xFC), Color32::from_rgb(0xEE, 0xF2, 0xF7)),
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
    if kind == "summary" {
        "综述"
    } else if kind == "book" || category == "orange" && kind != "series" {
        "书"
    } else if kind == "series" {
        "系列"
    } else {
        "视频"
    }
}

/// 平台名映射：bilibili→B站，other/空→视频。
fn platform_name(platform: &str) -> &'static str {
    match platform {
        "bilibili" => "B站",
        "other" => "视频",
        _ => "视频",
    }
}

/// 从文档流块文本里识别「来源 URL」：返回 (标签文案, url)。
/// 匹配 `📎 来源：https://...` 或 `source: https://...`；url 为空或非 http 时不匹配。
fn source_parts(text: &str) -> Option<(String, String)> {
    let t = text.trim();
    // 去掉 emoji / 前缀符号
    let cleaned = t.trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '📎' | '🔗' | '▶' | '·' | '-'));
    let url = extract_http_url(cleaned)?;
    // 标签文案：来源：B站/视频
    let label = if url.contains("bilibili.com") { "来源：B站".to_string() } else { "来源：视频".to_string() };
    Some((label, url))
}

/// 从字符串里提取第一个 http(s) 地址。
fn extract_http_url(s: &str) -> Option<String> {
    let mut start = None;
    for (i, _) in s.match_indices("http") {
        start = Some(i);
        break;
    }
    let i = start?;
    let rest = &s[i..];
    let mut end = rest.len();
    for (j, ch) in rest.chars().enumerate() {
        if ch.is_whitespace() || ch == ')' || ch == ']' || ch == '>' || ch == ',' {
            end = j;
            break;
        }
    }
    let url = &rest[..end];
    if url.starts_with("http") { Some(url.to_string()) } else { None }
}

/// 缩短 URL 为可读片段（域名 + 省略路径）。
fn short_url(url: &str) -> String {
    let clean = url.split('?').next().unwrap_or(url);
    // 去掉常见纯 URL 前缀
    let no_scheme = clean.strip_prefix("http://").or_else(|| clean.strip_prefix("https://")).unwrap_or(clean);
    let host_end = no_scheme.find('/').unwrap_or(no_scheme.len());
    let host = &no_scheme[..host_end];
    let path = &no_scheme[host_end..];
    let host_clean = host.strip_prefix("www.").unwrap_or(host);
    if path.len() > 18 {
        format!("{host_clean}…")
    } else {
        format!("{host_clean}{path}")
    }
}

/// 打开链接（explorer / 默认浏览器）。失败则静默（仅显示文本标签）。
fn open_url(url: &str) {
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("cmd").args(["/C", "start", "", url]).spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = url;
    }
}

/// 分类 → 分类字（详情元信息用）。
fn category_word(cat: &str) -> &'static str {
    match cat {
        "gold" => "金融",
        "blue" => "AI",
        "purple" => "营销",
        "orange" => "书",
        "indigo" => "科技",
        _ => "",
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

/// 标题统一按固定每行字符数截断为最多 max_lines 行，末行以 … 结尾，保证卡片内每行字数一致。
fn clamp_lines(text: &str, line_chars: usize, max_lines: usize) -> String {
    let clean: String = text.chars().filter(|c| *c != '\u{200B}').collect();
    let n = clean.chars().count();
    let total = line_chars.saturating_mul(max_lines);
    if n <= total {
        return clean;
    }
    // 需要截断：取 total-1 个字符（给末尾 … 留位），按 line_chars 分行。
    let body: String = clean.chars().take(total.saturating_sub(1)).collect();
    let mut lines: Vec<String> = Vec::new();
    let mut cur = String::new();
    for ch in body.chars() {
        cur.push(ch);
        if cur.chars().count() >= line_chars {
            lines.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines.last_mut().unwrap().push('…');
    lines.join("\n")
}

/// 单行截断：最多保留 n 个字符，超出末尾加 …（用于卡片元信息/标签等）。
fn ellipsize_chars(text: &str, n: usize) -> String {
    let clean: String = text.chars().filter(|c| *c != '\u{200B}').collect();
    if clean.chars().count() <= n {
        clean
    } else {
        let t: String = clean.chars().take(n.saturating_sub(1)).collect();
        format!("{t}…")
    }
}

/// 卡片下方小标签：accent 浅底、6px 圆角。
fn card_tag(ui: &mut egui::Ui, text: &str, slot_w: f32) {
    let font = egui::FontId::proportional(11.0);
    // 标签过长时截断到槽位以内。
    let max_w = (slot_w - 16.0).max(16.0);
    let mut label = text.to_string();
    let fits = |s: &str| ui.painter().layout_no_wrap(s.to_string(), font.clone(), Color32::WHITE).size().x + 16.0 <= max_w + 16.0;
    if !fits(text) {
        let mut acc = String::new();
        for ch in text.chars() {
            if !fits(&format!("{acc}{ch}…")) {
                break;
            }
            acc.push(ch);
        }
        label = if acc.is_empty() {
            text.chars().next().map(|c| c.to_string()).unwrap_or_default()
        } else {
            format!("{acc}…")
        };
    }
    let actual = ui.painter().layout_no_wrap(label.clone(), font.clone(), Color32::WHITE).size().x + 16.0;
    let chip_w = actual.clamp(28.0, slot_w.max(28.0));
    // 用固定宽度盒子渲染，整枚徽章宽度 = chip_w，绝不超出分配槽位，行内也不会撑破。
    let (rect, _) = ui.allocate_exact_size(egui::vec2(chip_w, 21.0), egui::Sense::hover());
    let mut cu = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(egui::Layout::top_down(egui::Align::Min)));
    egui::Frame::new()
        .fill(theme::accent_soft())
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(8, 2))
        .show(&mut cu, |ui| {
            ui.set_width(chip_w - 16.0);
            ui.add(egui::Label::new(RichText::new(label).color(theme::accent()).size(11.0)).wrap());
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
#[allow(dead_code)]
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

/// 动作行四个按钮的点击结果。
struct ActFlags {
    regen: bool,
    export: bool,
    publish: bool,
    delete: bool,
}

/// 渲染 重新生成/导出MD/发布飞书/删除 四按钮（不自开布局，由调用方决定对齐）。
fn action_buttons(ui: &mut egui::Ui, enabled: bool, wide: bool) -> ActFlags {
    ui.spacing_mut().item_spacing.x = 12.0;
    let delete = tool_action(ui, "🗑", "删除", enabled, theme::danger(), wide);
    let publish = tool_action(ui, "📤", "发布飞书", enabled, theme::muted(), wide);
    let export = tool_action(ui, "⬇", "导出 MD", enabled, theme::muted(), wide);
    let regen = tool_action(ui, "↻", "重新生成", enabled, theme::muted(), wide);
    ActFlags { regen, export, publish, delete }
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

/// 「数量为 0」的筛选胶囊：降 0.45 透明度 + 禁用点击（点击不响应）。
fn filter_chip_disabled(ui: &mut egui::Ui, text: &str, selected: bool, disabled: bool) -> egui::Response {
    let (fill, stroke, txt_color) = if selected {
        (theme::accent(), Stroke::new(1.0, theme::accent()), Color32::WHITE)
    } else {
        (theme::card_color(), Stroke::new(1.0, theme::border()), theme::muted())
    };
    // 禁用（数量为 0）时外观与普通未选中一致（白底 + 灰字），仅不可点击，不再做成灰色/半透明。
    let txt = RichText::new(text).color(txt_color).size(12.5).strong();
    egui::Frame::new()
        .fill(fill)
        .stroke(stroke)
        .corner_radius(CornerRadius::same(255))
        .inner_margin(Margin::symmetric(12, 5))
        .show(ui, |ui| { ui.label(txt); })
        .response
        .interact(if disabled && !selected { egui::Sense::hover() } else { egui::Sense::click() })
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
// ---------------- 总览 E 卡工具：悬挂圆点列表 / summary_md 解析 / 行内清洗 ----------------

/// 列表项统一规格（三处共用：核心结论 / 详细总结要点 / 全文要点）。
mod bullet_spec {
    pub const BULLET_RADIUS: f32 = 3.5;
    pub const BULLET_LEFT_MARGIN: f32 = 2.0;
    pub const BULLET_RIGHT_GAP: f32 = 12.0;
    pub const ITEM_BOTTOM_SPACING: f32 = 6.0;
    pub const FONT_SIZE: f32 = 15.0;
    /// 文字起始 x 相对列表项左边缘的缩进（悬挂缩进：续行与首行文字对齐，不顶回圆点）。
    pub fn text_indent() -> f32 {
        BULLET_LEFT_MARGIN + BULLET_RADIUS * 2.0 + BULLET_RIGHT_GAP
    }
}

/// 绘制带圆点的列表项：LayoutJob 手动测量 + painter.galley 精确绘制。
/// 圆点垂直居中第一行；长文本换行续行从 text_indent 开始（悬挂对齐）。
/// time_parts=(mmss, sec)：时间戳彩色小字画行尾，整项可点击 → seek。
fn draw_bullet_item(
    ui: &mut egui::Ui,
    text: &str,
    time_parts: Option<(&str, f32)>,
    mut seek: Option<&mut f32>,
) {
    use bullet_spec::*;
    let font_id = egui::FontId::proportional(FONT_SIZE);
    let row_height = ui.ctx().fonts_mut(|f| f.row_height(&font_id));
    let available_width = ui.available_width();
    let text_max_width = (available_width - text_indent()).max(80.0);

    let mut job = egui::text::LayoutJob::default();
    job.wrap.max_width = text_max_width;
    let base = egui::TextFormat {
        font_id: font_id.clone(),
        color: theme::text(),
        ..Default::default()
    };
    job.append(text, 0.0, base.clone());
    if let Some((mmss, _sec)) = time_parts {
        job.append("  ", 0.0, base.clone());
        job.append(
            mmss,
            0.0,
            egui::TextFormat {
                font_id: font_id.clone(),
                color: theme::accent(),
                ..Default::default()
            },
        );
    }
    let galley = ui.ctx().fonts_mut(|f| f.layout_job(job));
    let text_height = galley.rect.height();
    let item_height = text_height.max(row_height) + ITEM_BOTTOM_SPACING;
    let (item_rect, resp) =
        ui.allocate_exact_size(egui::vec2(available_width, item_height), egui::Sense::click());

    let bullet_center = egui::pos2(
        item_rect.left() + BULLET_LEFT_MARGIN + BULLET_RADIUS,
        item_rect.top() + row_height / 2.0,
    );
    ui.painter().circle_filled(bullet_center, BULLET_RADIUS, theme::accent());

    let text_pos = egui::pos2(item_rect.left() + text_indent(), item_rect.top());
    ui.painter().galley(text_pos, galley, egui::Color32::PLACEHOLDER);

    if let (Some((_m, sec)), Some(s)) = (time_parts, seek.as_deref_mut()) {
        if resp.clicked() {
            *s = sec;
        }
    }
}

/// 行内 markdown 残留清洗（**/#/％/(mm:ss) 粘连等）。
fn ci(s: &str) -> String {
    let mut t = s.to_string();
    for pat in ["**", "__"] {
        t = t.replace(pat, "");
    }
    for pat in ["#### ", "### ", "## ", "###", "##", "#"] {
        t = t.replace(pat, "");
    }
    for pat in ["*", "_", "~", "`", "|"] {
        t = t.replace(pat, "");
    }
    let trimmed = t.trim_start();
    for pat in ["- ", "* ", "> ", "· "] {
        if trimmed.starts_with(pat) {
            t = trimmed[pat.len()..].to_string();
            break;
        }
    }
    t = t.replace("％", "%");
    t = norm_ts(&t);
    let mut out = String::with_capacity(t.len());
    let mut prev_space = true;
    for c in t.chars() {
        if c == '\n' {
            out.push(' ');
            prev_space = true;
            continue;
        }
        if c == ' ' {
            if prev_space {
                continue;
            }
            prev_space = true;
            out.push(c);
            continue;
        }
        prev_space = false;
        out.push(c);
    }
    out.trim().to_string()
}

/// 清洗 + 中文截断。
fn zc(s: &str) -> String {
    zh(&ci(s))
}

enum Sm {
    H,
    Bullet,
    Quote,
    Para,
}

/// 把 summary_md（## 小节 / - 要点 / > 引用 / 其他段）解析成渲染块。
fn parse_summary_md(md: &str) -> Vec<(Sm, String)> {
    let mut out = Vec::new();
    for raw in md.lines() {
        let s = raw.trim();
        if s.is_empty() {
            continue;
        }
        if let Some(t) = s.strip_prefix("## ") {
            out.push((Sm::H, t.to_string()));
        } else if let Some(t) = s.strip_prefix("- ") {
            out.push((Sm::Bullet, t.to_string()));
        } else if let Some(t) = s.strip_prefix("> ") {
            out.push((Sm::Quote, t.to_string()));
        } else if s.starts_with("---") {
            continue;
        } else {
            out.push((Sm::Para, s.to_string()));
        }
    }
    out
}

fn mmss(sec: u32) -> String {
    format!("{:02}:{:02}", sec / 60, sec % 60)
}

/// CJK 断行提示：在中英/数字边界插入零宽空格，避免英文词被拦腰拆行。
/// 时间戳括号（01:20/（01:20））两侧加空格防粘连换行；无正则依赖。
fn norm_ts(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if (chars[i] == '(' || chars[i] == '（') && i + 1 < chars.len() && chars[i + 1].is_ascii_digit()
        {
            let mut j = i + 1;
            let mut buf = String::new();
            while j < chars.len() && (chars[j].is_ascii_digit() || chars[j] == ':' || chars[j] == '：')
            {
                buf.push(chars[j]);
                j += 1;
            }
            if j < chars.len() && (chars[j] == ')' || chars[j] == '）')
                && buf.contains(':') && !out.ends_with(' ')
            {
                out.push_str(&format!(" ({buf}) "));
                i = j + 1;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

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

/// 来源胶囊：[来源 mm:ss]，点击返回 true。
fn src_pill(ui: &mut egui::Ui, label: &str) -> bool {
    // 用「测宽 + 固定尺寸」渲染，避免在 horizontal_wrapped 里被压成 0 宽而竖排。
    let font = egui::FontId::proportional(11.5);
    let text = zh(label);
    let galley = ui.painter().layout(text.clone(), font.clone(), Color32::WHITE, f32::INFINITY);
    let w = (galley.size().x + 14.0).max(46.0);
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, 22.0), egui::Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    ui.painter().rect_filled(rect, CornerRadius::same(255), theme::accent_soft());
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, text, font, theme::blue());
    resp.clicked()
}

/// 窄列思维导图知识点胶囊。
#[allow(dead_code)]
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

/// AI 回答内联片段：普通文本 / 加粗 / 行内代码 / 来源胶囊。
enum Inl {
    T(String),
    B(String),
    C(String),
    S(String, u32),
}

/// 解析回答中的内联标记：`**加粗**`、``行内代码``、`[来源 mm:ss]`。
fn parse_inline(s: &str) -> Vec<Inl> {
    let mut out = Vec::new();
    let b = s.as_bytes();
    let n = b.len();
    let mut buf = String::new();
    let mut i = 0usize;
    while i < n {
        if b[i] == b'[' && s[i..].starts_with("[来源") {
            if !buf.is_empty() {
                out.push(Inl::T(std::mem::take(&mut buf)));
            }
            let mut j = i;
            while j < n && b[j] != b']' {
                j += 1;
            }
            if j < n {
                let inner = &s[i..j];
                if let Some(mmss) = extract_mmss(inner) {
                    out.push(Inl::S(format!("[来源 {}]", mmss), mmss_to_sec(&mmss)));
                } else {
                    buf.push_str(&s[i..=j]);
                }
                i = j + 1;
                continue;
            } else {
                buf.push_str(&s[i..]);
                break;
            }
        }
        if b[i] == b'*' && i + 1 < n && b[i + 1] == b'*' {
            if let Some(rel) = s[i + 2..].find("**") {
                if !buf.is_empty() {
                    out.push(Inl::T(std::mem::take(&mut buf)));
                }
                out.push(Inl::B(s[i + 2..i + 2 + rel].to_string()));
                i = i + 2 + rel + 2;
                continue;
            }
        }
        if b[i] == b'`' {
            if let Some(rel) = s[i + 1..].find('`') {
                if !buf.is_empty() {
                    out.push(Inl::T(std::mem::take(&mut buf)));
                }
                out.push(Inl::C(s[i + 1..i + 1 + rel].to_string()));
                i = i + 1 + rel + 1;
                continue;
            }
        }
        let ch = s[i..].chars().next().unwrap();
        buf.push(ch);
        i += ch.len_utf8();
    }
    if !buf.is_empty() {
        out.push(Inl::T(buf));
    }
    out
}

/// 思维导图节点盒（已排版好，含测量好的 galleys，附带原文以便详情说明框展示）。
struct MmBox {
    title: std::sync::Arc<egui::Galley>,
    detail: Option<std::sync::Arc<egui::Galley>>,
    title_s: String,
    detail_s: String,
    val: i64,
    time: String,
    frame: i64,
    children: Vec<MmBox>,
    w: f32,
    h: f32,
    x: f32,
    y: f32,
}

/// 测量一个思维导图节点（含子节点），返回已测量的盒子。`scale` 同步缩放字体与内边距。
fn mm_build(ui: &egui::Ui, node: &crate::http::MindNode, wrap: f32, scale: f32) -> MmBox {
    let title_font = egui::FontId::proportional(12.5 * scale);
    let detail_font = egui::FontId::proportional(11.0 * scale);
    let inner = (wrap - 20.0 * scale).max(30.0);
    let title_g = ui.painter().layout(zh(&node.title), title_font.clone(), Color32::WHITE, inner);
    let detail_g = if node.detail.is_empty() {
        None
    } else {
        Some(ui.painter().layout(zh(&node.detail), detail_font.clone(), Color32::WHITE, inner))
    };
    let tw = title_g.size().x;
    let dw = detail_g.as_ref().map(|g| g.size().x).unwrap_or(0.0);
    let w = (tw.max(dw) + 22.0 * scale).max(72.0 * scale).min(wrap);
    let h = title_g.size().y + 14.0 * scale
        + detail_g.as_ref().map(|g| g.size().y + 5.0 * scale).unwrap_or(0.0);
    MmBox {
        title: title_g,
        detail: detail_g,
        title_s: node.title.clone(),
        detail_s: node.detail.clone(),
        val: node.importance,
        time: node.time.clone(),
        frame: node.frame,
        children: node.children.iter().map(|c| mm_build(ui, c, wrap, scale)).collect(),
        w,
        h,
        x: 0.0,
        y: 0.0,
    }
}

/// 树状布局：把子节点纵向排成列，当前节点垂直居中于子节点列；返回 (中心y, 底部y)。
fn mm_place(n: &mut MmBox, x: f32, top: f32, gap: f32, xstep: f32) -> (f32, f32) {
    if n.children.is_empty() {
        n.x = x;
        n.y = top;
        return (top + n.h * 0.5, top + n.h);
    }
    let mut y = top;
    let mut centers = Vec::new();
    for c in &mut n.children {
        let (cc, cb) = mm_place(c, x + xstep, y, gap, xstep);
        centers.push(cc);
        y = cb + gap;
    }
    let block_mid = (centers.first().copied().unwrap_or(y) + centers.last().copied().unwrap_or(y)) * 0.5;
    let ny = (block_mid - n.h * 0.5).max(top);
    n.x = x;
    n.y = ny;
    let bottom = (y - gap).max(ny + n.h);
    (ny + n.h * 0.5, bottom)
}

fn mm_bounds(n: &MmBox, max_x: &mut f32, max_y: &mut f32) {
    *max_x = (*max_x).max(n.x + n.w);
    *max_y = (*max_y).max(n.y + n.h);
    for c in &n.children {
        mm_bounds(c, max_x, max_y);
    }
}

/// 扁平导图节点（含屏幕矩形、层级与原文），用于点击命中 + 详情说明框。
struct MmElem {
    rect: egui::Rect,
    depth: usize,
    title: std::sync::Arc<egui::Galley>,
    detail: Option<std::sync::Arc<egui::Galley>>,
    title_s: String,
    detail_s: String,
    time: String,
    val: i64,
    frame: i64,
    has_kids: bool,
    count: usize,
    parent: Option<usize>,
}

/// 把布局好的树展平成节点列表（pre-order），并记录父→子索引（画连线用）。
fn mm_flatten(n: &MmBox, origin: egui::Pos2, depth: usize, parent: Option<usize>, out: &mut Vec<MmElem>) {
    let rect = egui::Rect::from_min_size(origin + egui::vec2(n.x, n.y), egui::vec2(n.w, n.h));
    let idx = out.len();
    out.push(MmElem {
        rect,
        depth,
        title: n.title.clone(),
        detail: n.detail.clone(),
        title_s: n.title_s.clone(),
        detail_s: n.detail_s.clone(),
        time: n.time.clone(),
        val: n.val,
        frame: n.frame,
        has_kids: !n.children.is_empty(),
        count: n.children.len(),
        parent,
    });
    for c in &n.children {
        mm_flatten(c, origin, depth + 1, Some(idx), out);
    }
}

/// 画真正的思维导图（节点盒 + 肘形连线），根在左、子节点向右分支。
/// 依据可用宽度自适应缩放（宽屏大图、窄屏收缩），整体水平居中；节点可点击，
/// 点击后把扁平索引写入 `selected`，供下方详情说明框渲染。
fn draw_mindmap_diagram(ui: &mut egui::Ui, mm: &crate::http::MindMap, selected: &mut Option<usize>) {
    const WRAP: f32 = 180.0;
    const XSTEP: f32 = 200.0;
    const GAP: f32 = 14.0;
    const PAD: f32 = 12.0;

    let root_title = if mm.root.is_empty() { "视频总结".to_string() } else { mm.root.clone() };
    let root_node = || crate::http::MindNode {
        title: root_title.clone(),
        detail: String::new(),
        node_type: String::new(),
        importance: 0,
        time: String::new(),
        frame: -1,
        children: mm.children.clone(),
    };

    // 第一步：以 scale=1 测量自然宽度，据此求缩放到可用宽度（缩小为主，放大一点点作宽屏大图）。
    let mut probe = mm_build(ui, &root_node(), WRAP, 1.0);
    root_stylize(ui, &mut probe, &root_title, WRAP, 1.0);
    mm_place(&mut probe, 0.0, 0.0, GAP, XSTEP);
    let (mut pmx, mut pmy) = (0.0f32, 0.0f32);
    mm_bounds(&probe, &mut pmx, &mut pmy);
    let natural_w = pmx + PAD * 2.0;
    let avail_w = ui.available_width().max(120.0);
    let scale = ((avail_w - PAD * 2.0) / natural_w.max(1.0)).clamp(0.5, 1.25);

    // 第二步：按 scale 重建并布局。
    let wrap = WRAP * scale;
    let xstep = XSTEP * scale;
    let gap = GAP * scale;
    let mut root = mm_build(ui, &root_node(), wrap, scale);
    root_stylize(ui, &mut root, &root_title, wrap, scale);
    mm_place(&mut root, 0.0, 0.0, gap, xstep);
    let (mut max_x, mut max_y) = (0.0f32, 0.0f32);
    mm_bounds(&root, &mut max_x, &mut max_y);
    let cw = (max_x + PAD * 2.0).max(240.0);
    let ch = (max_y + PAD * 2.0).max(120.0);

    let mut elems: Vec<MmElem> = Vec::new();
    let mut clicked: Option<usize> = None;
    let cur_selected = *selected;

    // 画布：按可用宽度居中，直接把内容放进外层竖向滚动流（树 + 详情说明框一屏滚动）。
    let inner_w = ui.available_width().max(cw);
    let off_x = ((inner_w - cw) * 0.5).max(8.0);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(inner_w, ch), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    let origin = rect.min + egui::vec2(off_x, PAD);

    mm_flatten(&root, origin, 0, None, &mut elems);

    // 肘形连线（父右缘 → 中线 → 子左缘）：一级分支紫、其余浅灰。
    for e in &elems {
        if let Some(p) = e.parent {
            let pa = elems[p].rect;
            let p1 = egui::pos2(pa.right(), pa.center().y);
            let p2 = egui::pos2(e.rect.left(), e.rect.center().y);
            let midx = (p1.x + p2.x) * 0.5;
            let stroke = Stroke::new(
                if e.depth == 1 { 1.5 * scale } else { 1.1 * scale },
                if e.depth == 1 { theme::accent() } else { theme::border() },
            );
            painter.line_segment([p1, egui::pos2(midx, p1.y)], stroke);
            painter.line_segment([egui::pos2(midx, p1.y), egui::pos2(midx, p2.y)], stroke);
            painter.line_segment([egui::pos2(midx, p2.y), p2], stroke);
        }
    }

    // 节点卡片 + 评分徽章 + 时间戳 + 点击命中。
    for (i, e) in elems.iter().enumerate() {
        let r = e.rect;
        let is_root = e.depth == 0;
        let is_sel = cur_selected == Some(i);
        let resp = ui.interact(r, ui.id().with("wb_mm_node").with(i), egui::Sense::click());
        let hover = resp.hovered();
        let (fill, text_c, border_c, sw) = if is_root {
            (theme::accent(), Color32::WHITE, theme::accent(), 1.0)
        } else if e.has_kids {
            (if is_sel { theme::accent_soft_active() } else { theme::card_color() }, theme::accent(), theme::accent(), 1.1)
        } else {
            let b = if hover || is_sel { theme::accent() } else { theme::border() };
            (if is_sel { theme::accent_soft() } else { theme::card_color() }, theme::text(), b, if hover || is_sel { 1.7 } else { 1.0 })
        };
        painter.rect_filled(r, CornerRadius::same(9), fill);
        painter.rect_stroke(
            r,
            CornerRadius::same(9),
            Stroke::new(sw * scale, border_c),
            egui::StrokeKind::Inside,
        );
        // 标题 + 说明。
        let pad = 11.0 * scale;
        let title_top = r.top() + 6.0 * scale;
        painter.galley_with_override_text_color(
            egui::pos2(r.left() + pad, title_top),
            e.title.clone(),
            text_c,
        );
        let title_h = e.title.size().y;
        if let Some(d) = &e.detail {
            painter.galley_with_override_text_color(
                egui::pos2(r.left() + pad, title_top + title_h + 2.0 * scale),
                d.clone(),
                theme::muted(),
            );
        }
        // 评分徽章（主题节点子项数）：右上角圆底白字。
        if e.has_kids {
            let c = egui::pos2(r.right() - 15.0 * scale, r.top() + 15.0 * scale);
            painter.circle_filled(c, 9.0 * scale, theme::accent());
            painter.text(
                c,
                egui::Align2::CENTER_CENTER,
                e.count.to_string(),
                egui::FontId::proportional((11.0 * scale).max(9.0)),
                Color32::WHITE,
            );
        }
        // 重要度（叶子 ★n）：左下角小字。
        if !e.has_kids && e.val > 0 {
            let vf = egui::FontId::proportional((11.0 * scale).max(9.0));
            painter.with_clip_rect(r).text(
                egui::pos2(r.left() + pad, r.bottom() - 7.0 * scale),
                egui::Align2::LEFT_BOTTOM,
                format!("★{}", e.val),
                vf,
                theme::accent(),
            );
        }
        // 时间戳（mm:ss）：小字紫，右下角。
        if !e.time.is_empty() {
            let tf = egui::FontId::monospace((10.5 * scale).max(9.0));
            painter.with_clip_rect(r).text(
                egui::pos2(r.right() - 10.0 * scale, r.bottom() - 7.0 * scale),
                egui::Align2::RIGHT_BOTTOM,
                &e.time,
                tf,
                theme::accent(),
            );
        }
        // 关键帧标记（若有）：右下角时间戳左侧。
        if e.frame >= 0 {
            let tf = egui::FontId::proportional((12.0 * scale).max(9.0));
            painter.with_clip_rect(r).text(
                egui::pos2(r.right() - 10.0 * scale, r.bottom() - 24.0 * scale),
                egui::Align2::RIGHT_BOTTOM,
                "帧",
                tf,
                theme::muted(),
            );
        }
        if resp.clicked() {
            clicked = Some(i);
        }
    }

    // 点击后更新选中索引。
    if clicked.is_some() {
        *selected = clicked;
    }

    // 选中节点详情说明框（导图下方，随外层竖向滚动）。
    let sel_i = cur_selected.or(clicked);
    if let Some(i) = sel_i {
        if let Some(e) = elems.get(i) {
            ui.add_space(10.0);
            egui::Frame::new()
                .fill(theme::card_color())
                .stroke(Stroke::new(1.0, theme::accent()))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::symmetric(12, 10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width().max(240.0));
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(zh(&e.title_s)).strong().color(theme::accent()).size(13.0));
                        if !e.time.is_empty() {
                            ui.label(RichText::new(&e.time).monospace().color(theme::accent()).size(11.5));
                        }
                    });
                    ui.add_space(4.0);
                    if !e.detail_s.is_empty() {
                        ui.label(RichText::new(zh(&e.detail_s)).color(theme::text()).size(12.5));
                    } else {
                        ui.label(RichText::new("（该节点无补充说明）").color(theme::muted()).size(11.5));
                    }
                });
        }
    }
}

/// 根节点醒目化：标题大一号、加高、最小宽度。
fn root_stylize(ui: &egui::Ui, root: &mut MmBox, root_title: &str, wrap: f32, scale: f32) {
    let rt = ui.painter().layout(
        zh(root_title),
        egui::FontId::proportional(14.0 * scale),
        Color32::WHITE,
        (wrap - 20.0 * scale).max(30.0),
    );
    root.title = rt;
    root.h = 36.0 * scale;
    root.w = (root.title.size().x + 26.0 * scale).max(110.0 * scale).min(wrap);
}

/// 把回答文本切成 文本/来源 片段。
#[allow(dead_code)]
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
