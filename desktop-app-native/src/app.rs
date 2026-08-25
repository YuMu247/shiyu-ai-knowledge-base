//! 顶层 App（v0.6 单屏工作台）：启动即工作台，无页面切换。
//! - 窗口顶部自绘「浅色标题栏」（#F5F6F8 底 + 深灰标题字 + 浅色窗口按钮），内容区从标题栏下方干净开始。
//! - 中央面板委托给 workbench::State（卡片墙 + 详情 tabs + 右列知识树/AI 卡 + 左栏工作流）。
//! - 设置 / AI 设置 → 弹窗；删除/导出/发布 → 由 workbench 发出意图，本层执行。
//! UI 线程永不阻塞：后端健康检查走后台线程 + mpsc，每帧 drain。

use std::sync::mpsc::{channel, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use crate::backend::Backend;
use crate::http::Http;
use crate::state::{self, Config, HistoryStore};
use crate::theme;
use crate::workbench::WbAction;

// ---------------- 文库工作台（v0.6）数据模型 ----------------
// 来自后端 /api/notes 系端点，仅视图使用，不改后端。workbench 模块依赖这些 pub 类型。

/// 卡片墙索引条目。
#[allow(dead_code)]
#[derive(Clone, Default, serde::Deserialize)]
pub struct NoteCard {
    pub id: String,
    #[serde(default)] pub title: String,
    #[serde(default)] pub source: String,
    #[serde(default)] pub platform: String,
    #[serde(default)] pub created_at: u64,
    #[serde(default)] pub date: String,
    #[serde(default)] pub pinned: bool,
    #[serde(default)] pub kind: String,      // "series" | "single"
    #[serde(default)] pub series: Option<NoteSeries>,
    #[serde(default)] pub tags: Vec<String>,
    #[serde(default)] pub category: String,  // "gold"|"blue"|"purple"|"orange"|"indigo"
    #[serde(default)] pub status: String,    // "ok" | "pending"
    #[serde(default)] pub cover: Option<String>,
    /// duration_sec 后端可能是数字或字符串（frontmatter），用 Value 宽容解析。
    #[serde(default)] pub duration_sec: Option<serde_json::Value>,
    #[serde(default)] pub summary: String,
    #[serde(default)] pub counts: NoteCounts,
}

impl NoteCard {
    pub fn duration(&self) -> f32 {
        match &self.duration_sec {
            Some(v) => v.as_f64().unwrap_or_else(|| {
                v.as_str()
                    .and_then(|s| s.parse::<f64>().ok())
                    .unwrap_or(0.0)
            }) as f32,
            None => 0.0,
        }
    }
}

#[allow(dead_code)]
#[derive(Clone, Default, serde::Deserialize)]
pub struct NoteSeries {
    #[serde(default)] pub id: String,
    #[serde(default)] pub title: String,
    #[serde(default)] pub page: Option<String>,
    #[serde(default)] pub page_title: String,
    #[serde(default)] pub total: Option<String>,
}

/// count 子对象：mindmap/timeline/qa/glossary。
#[allow(dead_code)]
#[derive(Clone, Default, serde::Deserialize)]
pub struct NoteCounts {
    #[serde(default)] pub mindmap: u32,
    #[serde(default)] pub timeline: u32,
    #[serde(default)] pub qa: u32,
    #[serde(default)] pub glossary: u32,
}

/// 单条笔记详情（含文档流块）。
#[allow(dead_code)]
#[derive(Clone, Default, serde::Deserialize)]
pub struct NoteDetail {
    pub entry: NoteCard,
    #[serde(default)] pub frontmatter: serde_json::Map<String, serde_json::Value>,
    #[serde(default)] pub structured: crate::http::Structured,
    #[serde(default)] pub doc: Vec<DocBlock>,
    #[serde(default)] pub frames: Vec<String>,
}

/// 人读层 markdown 解析成的文档流块。
#[derive(Clone, Default, serde::Deserialize)]
pub struct DocBlock {
    #[serde(rename = "type", default)] pub block_type: String, // heading|para|bullet|code
    #[serde(default)] pub text: String,
    #[serde(default)] pub time: Option<DocTime>,
}

#[derive(Clone, Default, serde::Deserialize)]
pub struct DocTime {
    #[serde(default)] pub mmss: String,
    #[serde(default)] pub sec: u32,
}

/// 系列概览。
#[allow(dead_code)]
#[derive(Clone, Default, serde::Deserialize)]
pub struct SeriesOverview {
    #[serde(default)] pub series_title: String,
    #[serde(default)] pub total: u32,
    #[serde(default)] pub done: u32,
    #[serde(default)] pub pages: Vec<SeriesPage>,
}

#[allow(dead_code)]
#[derive(Clone, Default, serde::Deserialize)]
pub struct SeriesPage {
    #[serde(default)] pub page: Option<String>,
    #[serde(default)] pub page_title: String,
    #[serde(default)] pub note_id: String,
    #[serde(default)] pub status: String,
    #[serde(default)] pub date: String,
    #[serde(default)] pub duration_sec: Option<serde_json::Value>,
    #[serde(default)] pub summary: String,
}

#[derive(PartialEq)]
enum BackendStatus {
    Starting,
    Ready,
    Failed(String),
}

enum UiEvent {
    BackendReady,
    BackendFailed(String),
    Toast(String),
    /// 发布结果：(ok, 消息, 文档链接)。
    PublishResult(bool, String, Option<String>),
    /// 背景视频抽帧结果：(帧数, fps, frames_dir)。
    BgVideoImported(Result<(u32, f32, String), String>),
    /// 背景图解码结果（后台线程解码，UI 线程再上传纹理）：(宽, 高, RGBA)。
    BgImageDecoded(Result<(usize, usize, Vec<u8>), String>),
    /// 任务保存进知识库结果（成功 = 新条目）。
    NoteSaved(Result<crate::state::HistoryEntry, String>),
}

pub struct VideoLensApp {
    backend: Option<Backend>,
    http: Http,
    /// 单屏工作台视图（v0.6）。
    wb: crate::workbench::State,
    /// 应用内视频播放器（wry WebView2 叠加到 vpbar 预览条）。
    video_player: crate::video_player::VideoPlayer,
    backend_status: BackendStatus,
    tx: Sender<UiEvent>,
    rx: Receiver<UiEvent>,
    history: HistoryStore,
    config: Config,
    toast: Option<(String, Instant)>,
    // 外观运行时状态
    palette: Option<theme::Palette>,
    zoom: f32,
    // 设置弹窗暂存副本：编辑只改副本，点「保存」才写 config 并整体生效。
    staged_config: Option<Config>,
    // 弹窗开关
    settings_open: bool,
    ai_settings_open: bool,
    // 背景图纹理（用户导入的本地图片，null/none 时无背景图）
    bg_texture: Option<egui::TextureHandle>,
    bg_texture_key: Option<String>,
    // 后台解码完成待上传的（宽, 高, RGBA）
    bg_image_pending: Option<Result<(usize, usize, Vec<u8>), String>>,
    // 背景视频（后端抽帧循环帧序列，本地直读帧文件）
    bg_video_frames: Vec<egui::TextureHandle>,
    bg_video_fps: f32,
    bg_video_key: Option<String>,
    bg_video_pending: Option<Result<(u32, f32, String), String>>,
    // 发布结果对话框：(ok, 消息, 文档链接)
    publish_result: Option<(bool, String, Option<String>)>,
    // 调试截图（SHIYU_SHOT / SHIYU_AUTOVIEW 环境变量触发，正常使用无感）
    debug_start: Instant,
    debug_loaded: bool,
    debug_auto_opened: bool,
    shot_requested: usize,
    shot_saved: usize,
}

impl VideoLensApp {
    pub fn new() -> Self {
        let backend = Backend::spawn().ok();
        let port = backend.as_ref().map(|b| b.port).unwrap_or(8000);
        let http = Http::new(port);
        let (tx, rx) = channel::<UiEvent>();

        // 后端健康检查：后台线程轮询 /api/health，就绪/超时后发事件。
        {
            let h = http.clone();
            let tx = tx.clone();
            thread::spawn(move || poll_health(h, tx));
        }

        let config = Config::load();
        let mut history = HistoryStore::load();
        let migrated = state::migrate_legacy(&mut history);

        let s = Self {
            backend,
            http: http.clone(),
            wb: crate::workbench::State::new(http),
            video_player: crate::video_player::VideoPlayer::new(),
            backend_status: BackendStatus::Starting,
            tx,
            rx,
            history,
            config,
            toast: None,
            palette: None,
            zoom: 1.0,
            staged_config: None,
            settings_open: false,
            ai_settings_open: false,
            bg_texture: None,
            bg_texture_key: None,
            bg_image_pending: None,
            bg_video_frames: Vec::new(),
            bg_video_fps: 12.0,
            bg_video_key: None,
            bg_video_pending: None,
            publish_result: None,
            debug_start: Instant::now(),
            debug_loaded: false,
            debug_auto_opened: false,
            shot_requested: 0,
            shot_saved: 0,
        }
        .maybe_migrate_toast(migrated);
        s
    }

    fn maybe_migrate_toast(mut self, migrated: usize) -> Self {
        if migrated > 0 {
            self.toast = Some((format!("已迁移 {migrated} 条旧历史记录"), Instant::now() + Duration::from_secs(4)));
        }
        self
    }

    fn drain_events(&mut self) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                UiEvent::BackendReady => self.backend_status = BackendStatus::Ready,
                UiEvent::BackendFailed(e) => self.backend_status = BackendStatus::Failed(e),
                UiEvent::Toast(msg) => {
                    self.toast = Some((msg, Instant::now() + Duration::from_secs(4)));
                }
                UiEvent::PublishResult(ok, msg, url) => {
                    self.publish_result = Some((ok, msg, url));
                }
                UiEvent::BgVideoImported(r) => self.bg_video_pending = Some(r),
                UiEvent::BgImageDecoded(r) => self.bg_image_pending = Some(r),
                UiEvent::NoteSaved(r) => match r {
                    Ok(entry) => {
                        let title = entry.title.clone();
                        self.history.insert(entry);
                        self.wb.mark_notes_stale();
                        self.toast = Some((
                            format!("已保存《{title}》"),
                            Instant::now() + Duration::from_secs(4),
                        ));
                    }
                    Err(e) => {
                        self.toast = Some((
                            format!("保存失败：{e}"),
                            Instant::now() + Duration::from_secs(4),
                        ));
                    }
                },
            }
        }
    }

    /// 任务完成 → 拉取后端产物写入知识库（history），成功回调 NoteSaved。
    fn save_task_to_history(&mut self, s: crate::workbench::SaveReq) {
        let http = self.http.clone();
        let tx = self.tx.clone();
        let base = http.base().to_string();
        std::thread::spawn(move || {
            let r = (|| -> Result<crate::state::HistoryEntry, String> {
                let b = http
                    .get_json(&format!("/api/jobs/{}", s.job_id))
                    .map_err(|e| e.to_string())?;
                let js: crate::http::JobStatus =
                    serde_json::from_str(&b).map_err(|e| e.to_string())?;
                let md = js.markdown.clone().unwrap_or_default();
                let srt = js.srt.clone().unwrap_or_default();
                let frames = js.frames.clone();
                let st = js.structured.clone().unwrap_or_default();
                let root = crate::state::HistoryStore::load().root_dir().to_path_buf();
                crate::state::write_history_job(
                    &root, &s.job_id, &s.title, &md, &srt, &st, &frames, &base, &http, &s.source,
                    &s.platform,
                )
            })();
            let _ = tx.send(UiEvent::NoteSaved(r));
        });
    }

    // ---------------- 顶部浅色标题栏 ----------------

    fn title_bar(&mut self, ui: &mut egui::Ui) {
        // 整条标题栏作为拖拽区。
        let drag = ui.interact(
            ui.max_rect(),
            ui.id().with("title_drag"),
            egui::Sense::click_and_drag(),
        );
        if drag.drag_started() {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }

        // 毛玻璃标题栏：底色=卡片半透明，文字跟随主题（深浅色自适应）。
        let bg = theme::title_bar_fill();
        let text = theme::text();
        let muted = theme::muted();

        // 先铺标题栏底色，再绘制内容/按钮，避免底色覆盖窗口按钮。
        ui.painter().rect_filled(ui.max_rect(), egui::CornerRadius::ZERO, bg);

        ui.horizontal(|ui| {
            // 应用名（浅色标题栏）
            ui.add_space(6.0);
            ui.label(
                egui::RichText::new("拾语")
                    .size(26.0)
                    .font(theme::bold_font(26.0))
                    .strong()
                    .color(text),
            );

            // 后端状态：色点 + 短标签
            ui.add_space(6.0);
            let (color, label, tip): (egui::Color32, &str, String) = match &self.backend_status {
                BackendStatus::Starting => (egui::Color32::from_rgb(0xDC, 0x77, 0x06), "启动中…", "后端启动中".into()),
                BackendStatus::Ready => (egui::Color32::from_rgb(0x16, 0xA3, 0x4A), "就绪", "后端就绪".into()),
                BackendStatus::Failed(e) => (egui::Color32::from_rgb(0xDC, 0x26, 0x26), "失败", format!("后端失败：{e}")),
            };
            let (dot_rect, _) = ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
            ui.painter().circle_filled(dot_rect.center(), 3.0, color);
            ui.label(egui::RichText::new(label).color(muted).size(12.0))
                .on_hover_text(tip);

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if titlebar_button(ui, "×", "关闭", true, bg, text) {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
                let maximized = ui.ctx().input(|i| i.viewport().maximized.unwrap_or(false));
                if titlebar_button(
                    ui,
                    if maximized { "▢" } else { "□" },
                    if maximized { "还原" } else { "最大化" },
                    false,
                    bg,
                    text,
                ) {
                    ui.ctx()
                        .send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
                }
                if titlebar_button(ui, "−", "最小化", false, bg, text) {
                    ui.ctx()
                        .send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                }
            });
        });
    }

    /// 顶部内联 toast（提示保存/发布/删除结果，自动过期）。
    fn toast_inline(&mut self, ui: &mut egui::Ui) {
        let expired = self.toast.as_ref().map(|(_, u)| Instant::now() >= *u).unwrap_or(false);
        if expired {
            self.toast = None;
            return;
        }
        if let Some((msg, _)) = &self.toast {
            ui.colored_label(theme::success(), msg);
            ui.add_space(4.0);
            ui.ctx().request_repaint_after(Duration::from_millis(500));
        }
    }

    // ---------------- 设置 / AI 设置 弹窗 ----------------

    fn settings_popup(&mut self, ctx: &egui::Context) {
        // 关键修复：弹窗打开期间暂存副本只初始化一次，后续所有修改实时落在 staged 上，
        // 否则每帧从 config 重新克隆 → 任何点击都被下一帧覆盖回退（设置"锁死"）。
        if self.staged_config.is_none() {
            self.staged_config = Some(self.config.clone());
        }
        let staged = self.staged_config.as_mut().unwrap();
        let mut close = false;
        let mut save = false;
        let mut cleanup = false;

        egui::Window::new("settings")
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .collapsible(false)
            .resizable(false)
            .title_bar(false)
            .frame(
                egui::Frame::new()
                    .fill(theme::card_color())
                    .stroke(egui::Stroke::new(1.0, theme::border()))
                    .corner_radius(egui::CornerRadius::same(18))
                    .inner_margin(egui::Margin::same(20)),
            )
            .show(ctx, |ui| {
                ui.set_min_width(460.0);
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("设置").strong().size(15.0));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(egui::Button::new("✕").frame(false)).clicked() {
                            close = true;
                        }
                    });
                });
                ui.add_space(6.0);
                egui::ScrollArea::vertical()
                    .max_height(520.0)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        // 外观
                        theme::card().show(ui, |ui| {
                            theme::section_title(ui, "外观");
                            ui.add_space(6.0);

                            ui.checkbox(&mut staged.dark_mode, "深色模式");

                            ui.add_space(4.0);
                            ui.label(egui::RichText::new("主色").color(theme::muted()));
                            let current_accent = theme::palette_from_config(&staged).accent;
                            ui.horizontal_wrapped(|ui| {
                                for &(name, rgb) in theme::ACCENT_PRESETS {
                                    let c = egui::Color32::from_rgb(rgb[0], rgb[1], rgb[2]);
                                    if theme::color_swatch(ui, c, current_accent == c)
                                        .on_hover_text(name)
                                        .clicked()
                                    {
                                        staged.accent = Some(theme::to_hex(c));
                                    }
                                }
                                let mut rgb = [current_accent.r(), current_accent.g(), current_accent.b()];
                                if ui.color_edit_button_srgb(&mut rgb).changed() {
                                    staged.accent =
                                        Some(format!("#{:02X}{:02X}{:02X}", rgb[0], rgb[1], rgb[2]));
                                }
                            });

                            ui.add_space(6.0);
                            ui.label(egui::RichText::new("背景色").color(theme::muted()));
                            ui.horizontal(|ui| {
                                let cur_bg = theme::palette_from_config(&staged).bg;
                                let mut rgb = [cur_bg.r(), cur_bg.g(), cur_bg.b()];
                                if ui.color_edit_button_srgb(&mut rgb).changed() {
                                    staged.bg_color =
                                        Some(format!("#{:02X}{:02X}{:02X}", rgb[0], rgb[1], rgb[2]));
                                }
                                if staged.bg_color.is_some() && ui.button("恢复默认").clicked() {
                                    staged.bg_color = None;
                                }
                            });

                            ui.add_space(6.0);
                            ui.label(egui::RichText::new("背景图").color(theme::muted()));
                            ui.horizontal(|ui| {
                                let mut picked: Option<String> = None;
                                if ui.button("导入图片/视频").clicked() {
                                    if let Some(p) = rfd::FileDialog::new()
                                        .add_filter("图片/视频", &[
                                            "png", "jpg", "jpeg", "webp", "gif", "bmp", "mp4", "webm", "mov",
                                        ])
                                        .pick_file()
                                    {
                                        picked = Some(p.to_string_lossy().into_owned());
                                    }
                                }
                                if let Some(p) = picked.clone() {
                                    let ext = std::path::Path::new(&p)
                                        .extension()
                                        .and_then(|e| e.to_str())
                                        .unwrap_or("")
                                        .to_lowercase();
                                    if matches!(ext.as_str(), "mp4" | "webm" | "mov" | "mkv" | "avi") {
                                        staged.bg_video = Some(p);
                                    } else {
                                        staged.bg_image = Some(p);
                                    }
                                }
                                match &staged.bg_video {
                                    Some(p) => {
                                        let name = std::path::Path::new(p)
                                            .file_name()
                                            .map(|s| s.to_string_lossy().into_owned())
                                            .unwrap_or_else(|| p.clone());
                                        ui.add(
                                            egui::Label::new(
                                                egui::RichText::new("视频：".to_string() + &name)
                                                    .size(11.5)
                                                    .color(theme::accent()),
                                            )
                                            .truncate(),
                                        );
                                        if ui.button("清除视频").clicked() {
                                            staged.bg_video = None;
                                        }
                                    }
                                    None => {}
                                }
                                if staged.bg_video.is_none() {
                                    match &staged.bg_image {
                                        Some(p) => {
                                            let name = std::path::Path::new(p)
                                                .file_name()
                                                .map(|s| s.to_string_lossy().into_owned())
                                                .unwrap_or_else(|| p.clone());
                                            ui.add(
                                                egui::Label::new(
                                                    egui::RichText::new(name).size(11.5).color(theme::text()),
                                                )
                                                .truncate(),
                                            );
                                            if ui.button("清除").clicked() {
                                                staged.bg_image = None;
                                            }
                                        }
                                        None => {
                                            ui.label(egui::RichText::new("未设置").color(theme::muted()).size(11.5));
                                        }
                                    }
                                }
                                if let Some(p) = &picked {
                                    let ok_video = matches!(std::path::Path::new(p).extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase().as_str(), "mp4" | "webm" | "mov" | "mkv" | "avi");
                                    ui.label(
                                        egui::RichText::new(if ok_video {
                                            "导入后保存，稍候生效（视频循环背景）".to_string()
                                        } else {
                                            String::new()
                                        })
                                        .size(11.0)
                                        .color(theme::muted()),
                                    );
                                }
                            });

                            ui.add_space(6.0);
                            ui.add_space(8.0);
                            ui.label(egui::RichText::new("透明度（各卡片独立）").color(theme::muted()).size(11.5));
                            macro_rules! op {
                                ($f:ident, $t:literal) => {{
                                    let mut v = staged.$f.clamp(0.55, 1.0);
                                    if ui.add(egui::Slider::new(&mut v, 0.55..=1.0).step_by(0.05).text($t)).changed() {
                                        staged.$f = v;
                                    }
                                }};
                            }
                            op!(card_opacity, "信息卡");
                            op!(workflow_opacity, "解析/导航卡");
                            op!(detail_opacity, "详情信息卡");
                            op!(ai_opacity, "AI 助手卡");
                            op!(video_opacity, "视频卡");

                            let mut z = staged.font_scale.clamp(0.6, 2.0);
                            if ui
                                .add(egui::Slider::new(&mut z, 0.8..=1.5).step_by(0.05).text("字号缩放"))
                                .changed()
                            {
                                staged.font_scale = z;
                            }

                            ui.add_space(6.0);
                            let mut autodel = staged.auto_delete_days.is_some();
                            if ui.checkbox(&mut autodel, "自动删除 7 天前的历史记录").changed() {
                                staged.auto_delete_days = if autodel { Some(7) } else { None };
                            }
                        });
                    });

                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if theme::primary_button(ui, "保存设置") {
                        save = true;
                    }
                    if ui.button("清理缓存").clicked() {
                        cleanup = true;
                    }
                });
            });

        if close {
            self.settings_open = false;
            self.staged_config = None;
        }
        if save {
            let new_cfg = self.staged_config.take().unwrap_or_else(|| self.config.clone());
            self.config = new_cfg.clone();
            self.config.save();
            self.settings_open = false;
            let mut msg = "设置已保存".to_string();
            if let Some(days) = self.config.auto_delete_days {
                let n = self.history.prune_older_than(days);
                if n > 0 {
                    msg = format!("设置已保存，并清理 {n} 条过期历史");
                }
            }
            self.toast = Some((msg, Instant::now() + Duration::from_secs(4)));
        }
        if cleanup {
            self.cleanup_cache();
        }
    }

    fn ai_settings_popup(&mut self, ctx: &egui::Context) {
        // 同 settings_popup：暂存副本只初始化一次，修改实时落暂存，防"点击回退"锁死。
        if self.staged_config.is_none() {
            self.staged_config = Some(self.config.clone());
        }
        let staged = self.staged_config.as_mut().unwrap();
        let mut close = false;
        let mut save = false;

        egui::Window::new("ai_settings")
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .collapsible(false)
            .resizable(false)
            .title_bar(false)
            .frame(
                egui::Frame::new()
                    .fill(theme::card_color())
                    .stroke(egui::Stroke::new(1.0, theme::border()))
                    .corner_radius(egui::CornerRadius::same(18))
                    .inner_margin(egui::Margin::same(20)),
            )
            .show(ctx, |ui| {
                ui.set_min_width(460.0);
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("AI 设置").strong().size(15.0));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(egui::Button::new("✕").frame(false)).clicked() {
                            close = true;
                        }
                    });
                });
                ui.add_space(6.0);
                egui::ScrollArea::vertical()
                    .max_height(520.0)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        theme::card().show(ui, |ui| {
                            egui::Grid::new("ai_grid")
                                .num_columns(2)
                                .spacing([12.0, 10.0])
                                .show(ui, |ui| {
                                    ui.label("API Key");
                                    ui.add(
                                        egui::TextEdit::singleline(&mut staged.api_key)
                                            .password(true)
                                            .hint_text("sk-…")
                                            .desired_width(320.0),
                                    );
                                    ui.end_row();

                                    ui.label("Base URL");
                                    ui.add(
                                        egui::TextEdit::singleline(&mut staged.base_url)
                                            .hint_text("https://api.openai.com/v1")
                                            .desired_width(320.0),
                                    );
                                    ui.end_row();

                                    ui.label("模型");
                                    ui.add(
                                        egui::TextEdit::singleline(&mut staged.api_model)
                                            .hint_text("gpt-4o-mini")
                                            .desired_width(320.0),
                                    );
                                    ui.end_row();

                                    ui.label("画面分析");
                                    let mut vision_choice = match staged.vision {
                                        Some(true) => 1usize,
                                        Some(false) => 2usize,
                                        None => 0usize,
                                    };
                                    egui::ComboBox::from_id_salt("vision_mode")
                                        .selected_text(match vision_choice {
                                            1 => "开启",
                                            2 => "关闭",
                                            _ => "自动",
                                        })
                                        .width(220.0)
                                        .show_ui(ui, |ui| {
                                            ui.selectable_value(&mut vision_choice, 0usize, "自动");
                                            ui.selectable_value(&mut vision_choice, 1usize, "开启（结合关键帧画面）");
                                            ui.selectable_value(&mut vision_choice, 2usize, "关闭");
                                        });
                                    staged.vision = match vision_choice {
                                        1 => Some(true),
                                        2 => Some(false),
                                        _ => None,
                                    };
                                    ui.end_row();

                                    ui.label("画面引擎");
                                    let mut prov = staged
                                        .vision_provider
                                        .clone()
                                        .filter(|p| !p.is_empty())
                                        .unwrap_or_else(|| "api".to_string());
                                    ui.add_enabled_ui(vision_choice != 2, |ui| {
                                        egui::ComboBox::from_id_salt("vision_provider")
                                            .selected_text("API 多模态（DeepSeek 原生视觉）")
                                            .width(220.0)
                                            .show_ui(ui, |ui| {
                                                ui.selectable_value(
                                                    &mut prov,
                                                    "api".to_string(),
                                                    "API 多模态（DeepSeek 原生视觉）",
                                                );
                                            });
                                    });
                                    staged.vision_provider = Some(prov);
                                    ui.end_row();

                                    ui.label("风格提示词");
                                    ui.add(
                                        egui::TextEdit::multiline(&mut staged.style_prompt)
                                            .hint_text("例如：简洁、学术风、面向初学者")
                                            .desired_rows(2)
                                            .desired_width(320.0),
                                    );
                                    ui.end_row();
                                });
                        });
                    });

                ui.add_space(12.0);
                if theme::primary_button(ui, "保存设置") {
                    save = true;
                }
            });

        if close {
            self.ai_settings_open = false;
            self.staged_config = None;
        }
        if save {
            let new_cfg = self.staged_config.take().unwrap_or_else(|| self.config.clone());
            self.config = new_cfg.clone();
            self.config.save();
            self.ai_settings_open = false;
            self.toast = Some(("AI 设置已保存".to_string(), Instant::now() + Duration::from_secs(4)));
        }
    }

    // ---------------- 弹窗：成本确认（供左栏一键提交复用） ----------------

    fn cleanup_cache(&self) {
        let tx = self.tx.clone();
        let http = self.http.clone();
        thread::spawn(move || {
            let r = http
                .delete("/api/jobs/cleanup")
                .and_then(|b| serde_json::from_str::<serde_json::Value>(&b).map_err(|e| e.to_string()));
            let msg = match r {
                Ok(v) => match v.get("removed").and_then(|n| n.as_i64()) {
                    Some(n) => format!("已清理缓存：删除 {n} 个中间文件"),
                    None => "已清理缓存".to_string(),
                },
                Err(e) => format!("清理失败：{e}"),
            };
            let _ = tx.send(UiEvent::Toast(msg));
        });
    }

    // ---------------- 删除 / 导出 / 发布 ----------------

    fn delete_history(&mut self, id: &str) {
        self.history.remove(id);
        self.wb.reload_notes();
        self.toast = Some(("已删除笔记".to_string(), Instant::now() + Duration::from_secs(3)));
    }

    /// 从历史目录读文件再导出（历史任务不依赖后端内存态）。
    fn download_history_file(&self, id: &str, title: &str, kind: &str) {
        let path = self
            .history
            .entry_dir(id)
            .join(if kind == "md" { "result.md" } else { "result.srt" });
        let default_name = format!("{}.{}", safe_stem(title), kind);
        let is_md = kind == "md";
        let tx = self.tx.clone();
        thread::spawn(move || {
            let bytes = match std::fs::read(&path) {
                Ok(b) => b,
                Err(e) => {
                    let _ = tx.send(UiEvent::Toast(format!("读取失败：{e}")));
                    return;
                }
            };
            let (fname, exts): (&str, &[&str]) = if is_md {
                ("Markdown", &["md"])
            } else {
                ("SRT 字幕", &["srt"])
            };
            if let Some(p) = rfd::FileDialog::new()
                .set_file_name(&default_name)
                .add_filter(fname, exts)
                .save_file()
            {
                match std::fs::write(&p, &bytes) {
                    Ok(_) => {
                        let _ = tx.send(UiEvent::Toast(format!("已保存到 {}", p.display())));
                    }
                    Err(e) => {
                        let _ = tx.send(UiEvent::Toast(format!("保存失败：{e}")));
                    }
                }
            }
        });
    }

    /// 调用后端无状态飞书发布接口，把 Markdown 文本推给 webhook 或 lark-cli。
    fn publish_feishu(&mut self, markdown: &str, title: &str) {
        let mode = self.config.feishu_mode.clone();
        let webhook = self.config.feishu_webhook.clone();
        if mode == "webhook" && webhook.trim().is_empty() {
            self.publish_result = Some((
                false,
                "未配置飞书 Webhook。请到「设置」填写群机器人 Webhook 地址。".to_string(),
                None,
            ));
            return;
        }
        let tx = self.tx.clone();
        let http = self.http.clone();
        let md = markdown.to_string();
        let title = title.to_string();
        thread::spawn(move || {
            let payload = serde_json::json!({
                "mode": mode,
                "webhook": webhook,
                "title": title,
                "markdown": md,
            });
            let r = http.post_json("/api/feishu/publish", &payload);
            match r {
                Ok(b) => {
                    let v: serde_json::Value = serde_json::from_str(&b).unwrap_or_default();
                    let ok = v.get("ok").and_then(|x| x.as_bool()).unwrap_or(false);
                    let msg = v
                        .get("message")
                        .and_then(|x| x.as_str())
                        .unwrap_or("已发布")
                        .to_string();
                    let url = v.get("url").and_then(|x| x.as_str()).map(|s| s.to_string());
                    let _ = tx.send(UiEvent::PublishResult(ok, msg, url));
                }
                Err(e) => {
                    let _ = tx.send(UiEvent::PublishResult(false, format!("发布失败：{e}"), None));
                }
            }
        });
    }

    /// 从历史目录读取某条笔记的 markdown 原文。
    fn note_markdown(&self, id: &str) -> String {
        let path = self.history.entry_dir(id).join("result.md");
        std::fs::read_to_string(&path).unwrap_or_default()
    }

    fn publish_dialog(&mut self, ctx: &egui::Context) {
        let Some((ok, msg, url)) = self.publish_result.clone() else {
            return;
        };
        let mut close = false;
        let mut open_browser = false;
        egui::Window::new("publish_result")
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .collapsible(false)
            .resizable(false)
            .title_bar(false)
            .frame(
                egui::Frame::new()
                    .fill(theme::card_color())
                    .stroke(egui::Stroke::new(1.0, theme::border()))
                    .corner_radius(egui::CornerRadius::same(14))
                    .inner_margin(egui::Margin::same(20)),
            )
            .show(ctx, |ui| {
                ui.set_min_width(360.0);
                ui.horizontal(|ui| {
                    if ok {
                        ui.label(egui::RichText::new("✅").size(22.0));
                        ui.label(egui::RichText::new("发布成功").strong().size(15.0));
                    } else {
                        ui.label(egui::RichText::new("⚠️").size(22.0));
                        ui.label(egui::RichText::new("发布失败").strong().size(15.0));
                    }
                });
                ui.add_space(8.0);
                ui.label(msg);
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    if url.is_some() {
                        if ui.button("浏览器打开").clicked() {
                            open_browser = true;
                        }
                    }
                    if ui.button("关闭").clicked() {
                        close = true;
                    }
                });
            });
        if close {
            self.publish_result = None;
        }
        if open_browser {
            if let Some(u) = &self.publish_result {
                if let Some(url) = &u.2 {
                    let _ = std::process::Command::new("cmd")
                        .args(["/C", "start", "", url])
                        .spawn();
                }
            }
            self.publish_result = None;
        }
    }

    // ---------------- 工作台接入 ----------------

    fn workbench_view(&mut self, ui: &mut egui::Ui) {
        self.wb.show(ui);
        // 设置 / AI 设置 → 弹窗
        if self.wb.take_open_settings() {
            self.settings_open = true;
            self.staged_config = Some(self.config.clone());
        }
        if self.wb.take_open_ai_settings() {
            self.ai_settings_open = true;
            self.staged_config = Some(self.config.clone());
        }
        // 删除/导出/发布 → 上层执行
        if let Some(action) = self.wb.take_action() {
            match action {
                WbAction::Delete(id) => self.delete_history(&id),
                WbAction::DeleteMany(ids) => {
                    for id in &ids {
                        self.history.remove(id);
                    }
                    self.wb.reload_notes();
                    self.toast = Some((format!("已删除 {} 条笔记", ids.len()), Instant::now() + Duration::from_secs(3)));
                }
                WbAction::Export(id, title) => self.download_history_file(&id, &title, "md"),
                WbAction::Publish(id, title) => {
                    let md = self.note_markdown(&id);
                    self.publish_feishu(&md, &title);
                }
                WbAction::RefreshLibrary => {
                    // 对账磁盘目录（补入 bot/外部写入的新笔记）→ 重新拉取列表。
                    self.history.reconcile();
                    self.wb.reload_notes();
                    self.toast = Some(("已刷新知识库".to_string(),
                                       Instant::now() + Duration::from_secs(3)));
                }
            }
        }
    }

    // ---------------- 调试截图 ----------------

    fn debug_auto(&mut self, ctx: &egui::Context) {
        if std::env::var("SHIYU_OPEN_SETTINGS").is_ok() && !self.debug_loaded && self.debug_start.elapsed().as_secs_f32() > 1.6 {
            self.debug_loaded = true;
            self.settings_open = true;
        }
        if std::env::var("SHIYU_SHOT").is_err() {
            return;
        }
        // 单屏工作台：默认视图即工作台，无需切换。
        if !self.debug_loaded && self.debug_start.elapsed().as_secs_f32() > 2.0 {
            self.debug_loaded = true;
        }
        // 调试：SHIYU_OPEN_NOTE=id → 卡片列表就绪后自动打开指定笔记详情
        if let Ok(id) = std::env::var("SHIYU_OPEN_NOTE") {
            if self.wb.notes_ready() {
                if let Some(card) = self.wb.note_by_id(&id) {
                    if !self.debug_auto_opened {
                        self.debug_auto_opened = true;
                        eprintln!("[debug] auto-open note {id} (notes={})", self.wb.notes_len());
                        self.wb.open_note(&card);
                    }
                }
            }
        }
        let want = std::env::var("SHIYU_SHOT_COUNT")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(2);
        let target_t = 4.0 + 7.0 * self.shot_requested as f32;
        if self.shot_requested < want && self.debug_start.elapsed().as_secs_f32() > target_t {
            self.shot_requested += 1;
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
        }
        if self.shot_saved < want {
            ctx.request_repaint_after(std::time::Duration::from_millis(300));
        }
    }

    fn collect_screenshots(&mut self, ctx: &egui::Context) {
        let shots: Vec<std::sync::Arc<egui::ColorImage>> = ctx.input(|i| {
            i.raw
                .events
                .iter()
                .filter_map(|e| match e {
                    egui::Event::Screenshot { image, .. } => Some(image.clone()),
                    _ => None,
                })
                .collect()
        });
        if shots.is_empty() {
            return;
        }
        let base = std::env::var("SHIYU_SHOT").unwrap_or_else(|_| {
            std::env::temp_dir()
                .join("shiyu_shot")
                .to_string_lossy()
                .into_owned()
        });
        for img in shots {
            self.shot_saved += 1;
            let path = format!("{}_{:02}.png", base, self.shot_saved);
            let (w, h) = (img.size[0] as u32, img.size[1] as u32);
            if let Some(rgba) = image::RgbaImage::from_raw(w, h, img.as_raw().to_vec()) {
                let _ = rgba.save(&path);
            }
        }
    }

    /// 配置里的背景图路径变化时，重新解码为纹理（供中央面板铺底）。
    fn reload_bg_texture(&mut self, _ctx: &egui::Context) {
        let path = self.config.bg_image.clone();
        if path == self.bg_texture_key {
            return;
        }
        self.bg_texture_key = path.clone();
        self.bg_texture = None;
        if let Some(p) = path {
            let t = p.trim();
            if !t.is_empty() {
                // 解码放后台线程，避免大图在 UI 线程阻塞（启动/切背景卡顿）。
                let tx = self.tx.clone();
                let path = t.to_string();
                std::thread::spawn(move || {
                    let r = image::open(&path)
                        .map(|img| {
                            let rgba = img.to_rgba8();
                            (rgba.width() as usize, rgba.height() as usize, rgba.as_raw().clone())
                        })
                        .map_err(|e| format!("{path}: {e}"));
                    let _ = tx.send(UiEvent::BgImageDecoded(r));
                });
            }
        }
    }

    /// 后台解码结果 → UI 线程上传成纹理。
    fn apply_bg_image(&mut self, ctx: &egui::Context) {
        if let Some(r) = self.bg_image_pending.take() {
            match r {
                Ok((w, h, rgba)) => {
                    let ci = egui::ColorImage::from_rgba_unmultiplied([w, h], &rgba);
                    self.bg_texture = Some(ctx.load_texture("wb_bg", ci, egui::TextureOptions::LINEAR));
                }
                Err(e) => eprintln!("[bg] 背景图加载失败: {e}"),
            }
        }
    }

    /// 背景视频：配置路径变化 → 调后端 /api/bgvideo/import 抽帧，成功后载入帧纹理。
    /// 帧文件在本地（frames_dir 绝对路径），后端只做一次性抽帧。
    fn reload_bg_video(&mut self, _ctx: &egui::Context) {
        let path = self.config.bg_video.clone();
        if path == self.bg_video_key && !self.bg_video_frames.is_empty() {
            return;
        }
        self.bg_video_key = path.clone();
        if let Some(p) = path {
            let p2 = p.trim().to_string();
            if !p2.is_empty() {
                let http = self.http.clone();
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let mut obj = serde_json::Map::new();
                    obj.insert("path".into(), p2.into());
                    let r = http
                        .post_json("/api/bgvideo/import", &serde_json::Value::Object(obj))
                        .map(|b| {
                            let v: serde_json::Value = serde_json::from_str(&b).unwrap_or_default();
                            let count = v
                                .get("count")
                                .and_then(|x| x.as_u64())
                                .unwrap_or(0) as u32;
                            let fps = v.get("fps").and_then(|x| x.as_f64()).unwrap_or(12.0) as f32;
                            let dir = v
                                .get("frames_dir")
                                .and_then(|x| x.as_str())
                                .unwrap_or("")
                                .to_string();
                            (count, fps, dir)
                        });
                    let _ = tx.send(UiEvent::BgVideoImported(r));
                });
                return;
            }
        }
        self.bg_video_frames.clear();
    }

    /// 后台抽帧结果 → 载入帧纹理序列（每帧一 TextureHandle）。
    fn on_bg_video_imported(&mut self, ctx: &egui::Context, r: Result<(u32, f32, String), String>) {
        match r {
            Ok((count, fps, dir)) => {
                if count == 0 || dir.is_empty() {
                    self.toast = Some(("背景视频抽帧失败".into(), Instant::now() + Duration::from_secs(3)));
                    return;
                }
                let mut frames = Vec::with_capacity(count as usize);
                for i in 1..=count {
                    let p = format!("{}/frame_{:03}.jpg", dir, i);
                    match image::open(&p) {
                        Ok(img) => {
                            let rgba = img.to_rgba8();
                            let size = [rgba.width() as usize, rgba.height() as usize];
                            let ci = egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
                            frames.push(ctx.load_texture("wb_bgv", ci, egui::TextureOptions::LINEAR));
                        }
                        Err(e) => eprintln!("[bgv] 帧加载失败 {p}: {e}"),
                    }
                }
                if frames.is_empty() {
                    self.toast = Some(("背景视频帧加载失败".into(), Instant::now() + Duration::from_secs(3)));
                    return;
                }
                self.bg_video_frames = frames;
                self.bg_video_fps = fps.max(1.0);
                self.toast = Some((
                    format!("背景视频已启用（{count} 帧循环）"),
                    Instant::now() + Duration::from_secs(4),
                ));
            }
            Err(e) => {
                self.toast = Some((
                    format!("背景视频导入失败：{e}"),
                    Instant::now() + Duration::from_secs(4),
                ));
            }
        }
    }
}

impl eframe::App for VideoLensApp {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        self.drain_events();
        // 完成任务 → 保存进知识库（workbench 上报）
        let saves = self.wb.take_saves();
        for s in saves {
            self.save_task_to_history(s);
        }
        // 批量轮询/待保存等状态中 → 低频自动重绘（后端已处理完也能即时显示，不必动鼠标）
        if self.wb.wants_repaint() {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(160));
        }
        self.collect_screenshots(ui.ctx());
        self.debug_auto(ui.ctx());
        self.reload_bg_texture(ui.ctx());
        self.apply_bg_image(ui.ctx());
        if let Some(r) = self.bg_video_pending.take() {
            self.on_bg_video_imported(ui.ctx(), r);
        }
        self.reload_bg_video(ui.ctx());

        // 主题 + 缩放：检测到配置变化时应用（首帧 palette=None 必然应用一次）。
        // 尊重用户的深色开关 + 自定义主色/背景色，工作台各栏颜色统一走该调色板。
        let target = theme::palette_from_config(&self.config);
        if self.palette != Some(target) {
            self.palette = Some(target);
            theme::set_palette(target);
            theme::apply(ui.ctx());
        }
        let z = self.config.font_scale.clamp(0.6, 2.0);
        if (z - self.zoom).abs() > 0.001 {
            self.zoom = z;
            ui.ctx().set_zoom_factor(z);
        }

        // 背景（窗口级，覆盖标题栏）：视频帧循环 / 背景图 cover 铺满；工作台面板半透明露出。
        {
            let t = ui.ctx().input(|i| i.time);
            let bg_tex: Option<egui::TextureHandle> = if !self.bg_video_frames.is_empty() {
                let n = self.bg_video_frames.len();
                let idx = ((t as f32 * self.bg_video_fps).floor() as usize) % n;
                Some(self.bg_video_frames[idx].clone())
            } else {
                self.bg_texture.clone()
            };
            if let Some(tex) = bg_tex {
                let rect = ui.max_rect();
                let sz = tex.size_vec2();
                if sz.x > 0.0 && sz.y > 0.0 {
                    let scale = (rect.width() / sz.x).max(rect.height() / sz.y);
                    let disp = sz * scale;
                    let img_rect = egui::Rect::from_center_size(rect.center(), disp);
                    ui.painter().image(
                        tex.id(),
                        img_rect,
                        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                        egui::Color32::WHITE,
                    );
                    // 视频背景加一层高透明度遮罩保证文字对比度（图片背景不加）。
                    if !self.bg_video_frames.is_empty() {
                        let mask = if theme::is_dark() {
                            egui::Color32::from_rgba_unmultiplied(15, 17, 23, 238)
                        } else {
                            egui::Color32::from_rgba_unmultiplied(245, 246, 250, 240)
                        };
                        ui.painter().rect_filled(ui.max_rect(), 0, mask);
                    } else {
                        // 左侧暗部叠一层“左强右弱”的玻璃渐变，把深色背景抬亮成磨砂质感，避免左侧黑框；
                        // 右侧保持原本亮度（已是亮的，不再叠加）。
                        let rect = ui.max_rect();
                        let gw = 340.0f32;
                        let bands = 14usize;
                        let (br, bgc, bb, ba) = if theme::is_dark() {
                            (15u8, 17u8, 23u8, 165u8)
                        } else {
                            (250u8, 251u8, 252u8, 165u8)
                        };
                        for i in 0..bands {
                            let t = i as f32 / (bands - 1) as f32;
                            let a = (ba as f32 * (1.0 - t)) as u8;
                            if a < 2 {
                                break;
                            }
                            let x0 = rect.left() + gw * (i as f32 / bands as f32);
                            let x1 = rect.left() + gw * ((i + 1) as f32 / bands as f32);
                            let band = egui::Rect::from_min_max(
                                egui::pos2(x0, rect.top()),
                                egui::pos2(x1, rect.bottom()),
                            );
                            ui.painter().rect_filled(band, 0, egui::Color32::from_rgba_unmultiplied(br, bgc, bb, a));
                        }

                    }
                }
            }
        }

        // 顶部标题栏：毛玻璃，融入背景/主题（左右不再黑框）。
        egui::Panel::top("title_bar")
            .exact_size(46.0)
            .frame(
                egui::Frame::new()
                    .fill(theme::title_bar_fill())
                    .stroke(egui::Stroke::new(1.0, theme::border()))
                    .inner_margin(egui::Margin::symmetric(10, 0)),
            )
            .show(ui, |ui| self.title_bar(ui));

        // 中央＝工作台，占满窗口剩余区域。
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(theme::bg()).inner_margin(egui::Margin::ZERO))
            .show(ui, |ui| {
                self.toast_inline(ui);
                self.workbench_view(ui);
            });

        // 应用内视频播放器：按工作台上报的 vpbar rect 定位 WebView2 子窗口（跟随窗口 resize）。
        // 仅在图片内容存在、后端就绪时创建/更新；否则隐藏。
        if self.backend_status == BackendStatus::Ready {
            let ppp = ui.ctx().pixels_per_point();
            if let Some(ov) = self.wb.video_overlay() {
                self.video_player.update(frame, &ov, ppp, self.http.base());
            } else {
                self.video_player.hide();
            }
        } else {
            self.video_player.hide();
        }
        // 播放器日志（webview 创建 / bounds / seek）→ stderr，便于截图时控制台确认。
        for l in self.video_player.log.drain(..) {
            eprintln!("[video] {l}");
        }

        // 弹窗（覆盖层）
        if self.settings_open {
            self.settings_popup(ui.ctx());
        }
        if self.ai_settings_open {
            self.ai_settings_popup(ui.ctx());
        }
        if self.publish_result.is_some() {
            self.publish_dialog(ui.ctx());
        }
    }
}

impl Drop for VideoLensApp {
    fn drop(&mut self) {
        if let Some(b) = &mut self.backend {
            b.kill();
        }
    }
}

fn poll_health(http: Http, tx: Sender<UiEvent>) {
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        if http.get_json("/api/health").is_ok() {
            let _ = tx.send(UiEvent::BackendReady);
            return;
        }
        if std::time::Instant::now() > deadline {
            let _ = tx.send(UiEvent::BackendFailed("30 秒内未就绪".into()));
            return;
        }
        thread::sleep(Duration::from_millis(500));
    }
}

/// 顶部浅色标题栏按钮：透明底、hover 出浅灰圆角底；danger 时 hover 变红。
fn titlebar_button(ui: &mut egui::Ui, glyph: &str, hover_text: &str, danger: bool, bg: egui::Color32, text: egui::Color32) -> bool {
    let desired = egui::vec2(38.0, 28.0);
    let (rect, resp) = ui.allocate_exact_size(desired, egui::Sense::click());
    // 始终铺一张浅色卡片底 + 描边，避免与顶部背景同色而"看不见"。
    let base = egui::Color32::from_rgb(0xFF, 0xFF, 0xFF);
    let hover_bg = if danger {
        egui::Color32::from_rgb(0xE8, 0x1B, 0x1B)
    } else {
        egui::Color32::from_rgb(0xEC, 0xEF, 0xF4)
    };
    let (fill, fg) = if resp.hovered() {
        (hover_bg, if danger { egui::Color32::WHITE } else { text })
    } else {
        (base, text)
    };
    ui.painter().rect_filled(rect, egui::CornerRadius::same(7), fill);
    ui.painter().rect_stroke(
        rect,
        egui::CornerRadius::same(7),
        egui::Stroke::new(1.0, egui::Color32::from_rgb(0xDD, 0xE1, 0xE9)),
        egui::StrokeKind::Inside,
    );
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        glyph,
        egui::FontId::proportional(15.0),
        fg,
    );
    let _ = bg;
    resp.on_hover_text(hover_text).clicked()
}

/// 把标题转成安全文件名（去掉 Windows 非法字符，截断到 60 字符）。
fn safe_stem(s: &str) -> String {
    let mut out: String = s
        .chars()
        .filter(|c| !matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        .collect();
    out = out.trim().to_string();
    if out.chars().count() > 60 {
        out = out.chars().take(60).collect();
    }
    if out.is_empty() {
        "视频总结".to_string()
    } else {
        out
    }
}
