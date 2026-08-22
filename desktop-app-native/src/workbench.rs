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
use crate::http::{BatchCreated, BatchStatus, Http, ResolveResult};
use crate::images;
use crate::state::Config;
use crate::theme;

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
        }
    }

    // ---------------- 顶层渲染入口 ----------------

    pub fn show(&mut self, ui: &mut egui::Ui) {
        self.drain(ui.ctx());

        // 首次进入（或强制重载后）拉取卡片墙
        if !self.notes_loaded && !self.notes_loading && self.notes_error.is_none() {
            self.reload_notes();
        }

        let body_rect = ui.max_rect();

        // 动画 / 加载中持续重绘
        if self.notes_loading || self.active_loading || self.wf_resolving || self.wf_submitting {
            ui.ctx().request_repaint_after(Duration::from_millis(120));
        }
        let target = if self.detail_open { 1.0 } else { 0.0 };
        let diff = target - self.detail_slide;
        if diff.abs() > 0.005 {
            self.detail_slide += diff * 0.30;
            ui.ctx().request_repaint_after(Duration::from_millis(8));
        } else if !self.detail_open && self.active.is_some() {
            // 滑出完成 → 清空详情数据
            self.active = None;
            self.series = None;
            self.active_id = None;
            self.active_page = 0;
            self.seek_target = 0.0;
            self.seek_display = 0.0;
        }
        // 预览条动画
        let seek_diff = self.seek_target - self.seek_display;
        if seek_diff.abs() > 0.1 {
            self.seek_display += seek_diff * 0.25;
            ui.ctx().request_repaint_after(Duration::from_millis(8));
        }

        self.header(ui);
        ui.add_space(8.0);
        self.split(ui);

        if self.detail_open || self.detail_slide > 0.02 {
            self.detail_panel(ui.ctx(), body_rect);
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
            }
        }
    }

    // ---------------- 数据加载 ----------------

    fn reload_notes(&mut self) {
        if self.notes_loading {
            return;
        }
        self.notes_loading = true;
        self.notes_error = None;
        let http = self.http.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let r = http
                .get_json("/api/notes")
                .and_then(|b| parse_notes(&b));
            let _ = tx.send(WbEvent::NotesLoaded(r));
        });
    }

    fn load_note(&mut self, id: String) {
        self.active_id = Some(id.clone());
        self.active_loading = true;
        self.active_error = None;
        self.seek_target = 0.0;
        self.seek_display = 0.0;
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

    // ---------------- 顶部标题栏 ----------------

    fn header(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("工作台").size(22.0).strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if self.notes_loading {
                    ui.spinner();
                }
                if ui.button("重新加载").clicked() {
                    self.reload_notes();
                }
            });
        });
        ui.label(
            RichText::new("卡片墙 · 文档流 · 一键分P总结")
                .color(theme::muted())
                .size(12.5),
        );
    }

    // ---------------- 左右分栏 ----------------

    fn split(&mut self, ui: &mut egui::Ui) {
        let avail_h = ui.available_height();
        ui.horizontal_top(|ui| {
            // 左栏：工作流（固定宽 300）
            ui.vertical(|ui| {
                ui.set_width(300.0);
                ui.set_min_width(300.0);
                egui::ScrollArea::vertical()
                    .id_salt("wb_left")
                    .max_height(avail_h)
                    .auto_shrink([false, false])
                    .show(ui, |ui| self.workflow(ui));
            });
            ui.add_space(10.0);
            ui.separator();
            ui.add_space(10.0);
            // 右栏：卡片墙（弹性）
            ui.vertical(|ui| {
                let rem = ui.available_width().max(220.0);
                ui.set_min_width(rem);
                egui::ScrollArea::vertical()
                    .id_salt("wb_grid")
                    .max_height(avail_h)
                    .auto_shrink([false, false])
                    .show(ui, |ui| self.cardwall(ui));
            });
        });
    }

    // ---------------- 左栏：分P 总结工作流 ----------------

    fn workflow(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("分P总结工作流").size(15.0).strong());
        ui.add_space(4.0);
        ui.label(
            RichText::new("粘贴链接，一键批量总结全部分P。")
                .color(theme::muted())
                .size(12.0),
        );
        ui.add_space(10.0);

        // URL + 解析
        ui.horizontal(|ui| {
            let w = (ui.available_width() - 84.0).max(120.0);
            ui.add(
                egui::TextEdit::singleline(&mut self.wf_url)
                    .hint_text("粘贴 B站/抖音 链接…")
                    .desired_width(w),
            );
            if ui.button("解析").clicked() {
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
            ui.add_space(8.0);
            // 分P勾选列表
            ui.label(
                RichText::new(format!("分P（共 {} 集）", r.pages.len()))
                    .size(12.5)
                    .color(theme::muted()),
            );
            ui.add_space(4.0);
            for (i, p) in r.pages.iter().enumerate() {
                let checked = self.wf_pages_checked.get(i).copied().unwrap_or(true);
                let mut c = checked;
                let dur = p.duration as u32;
                ui.horizontal(|ui| {
                    if ui.checkbox(&mut c, "").changed() {
                        if i < self.wf_pages_checked.len() {
                            self.wf_pages_checked[i] = c;
                        }
                    }
                    ui.label(
                        RichText::new(format!(
                            "P{} · {}（{}s）",
                            p.index,
                            if p.part.is_empty() { "第{}集".to_string() } else { p.part.clone() },
                            dur
                        ))
                        .size(12.5)
                        .color(if c { theme::text() } else { theme::muted() }),
                    );
                });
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
                format!("一键分P总结（已选 {selected}）")
            } else {
                "请先勾选分P".to_string()
            };
            let btn_enabled = selected > 0 && !self.wf_submitting;
            let resp = ui.add_enabled(
                btn_enabled,
                egui::Button::new(RichText::new(btn_label).color(Color32::WHITE))
                    .fill(theme::accent())
                    .min_size(egui::vec2(ui.available_width(), 34.0)),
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
        }

        // 任务列表（轮询）
        let jobs = self.wf_batch_jobs.clone();
        if !jobs.is_empty() {
            ui.add_space(12.0);
            ui.label(RichText::new("任务").size(13.5).strong());
            ui.add_space(4.0);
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
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                // 封面小图
                if !r.pic.is_empty() {
                    self.pic_thumb(ui, &r.pic, "wf-pic", 92.0, 58.0);
                } else {
                    self.placeholder(ui, &r.title, 92.0, 58.0, Color32::from_rgb(0x2A, 0x2E, 0x3A));
                }
                ui.vertical(|ui| {
                    ui.label(RichText::new(zh(&r.title)).size(12.5).strong());
                    let dur = r.duration as u32;
                    ui.label(
                        RichText::new(format!(
                            "{} · {}P · {}",
                            if r.platform.is_empty() { "视频" } else { &r.platform },
                            r.pages.len(),
                            mmss(dur)
                        ))
                        .color(theme::muted())
                        .size(11.5),
                    );
                });
            });
        });
    }

    fn task_item(&mut self, ui: &mut egui::Ui, j: &TaskItem) {
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (chip, color) = match j.status.as_str() {
                    "done" => ("完成", theme::success()),
                    "error" => ("失败", theme::danger()),
                    "running" => ("处理中", theme::accent()),
                    _ => ("排队中", theme::muted()),
                };
                ui.label(RichText::new(chip).color(color).strong().size(12.0));
                ui.label(
                    RichText::new(format!("P{} {}", j.index, j.part))
                        .color(theme::text())
                        .size(12.0),
                );
            });
            if j.status == "running" {
                ui.add_space(4.0);
                ui.add(
                    egui::ProgressBar::new(j.progress)
                        .show_percentage()
                        .fill(theme::accent())
                        .desired_width(ui.available_width()),
                );
                if !j.msg.is_empty() {
                    ui.label(RichText::new(&j.msg).color(theme::muted()).size(11.0));
                }
            } else if j.status == "error" {
                ui.label(RichText::new(&j.msg).color(theme::danger()).size(11.0));
            } else if j.status == "done" {
                if !j.title.is_empty() {
                    ui.label(
                        RichText::new(format!("已存文库 · {}", j.title))
                            .color(theme::muted())
                            .size(11.0),
                    );
                }
            }
        });
        ui.add_space(4.0);
    }

    // ---------------- 音视频封面 / 占位 ----------------

    fn pic_thumb(&mut self, ui: &mut egui::Ui, raw: &str, key: &str, w: f32, h: f32) {
        let url = if raw.starts_with("http") {
            raw.to_string()
        } else {
            format!("{}{}", self.http.base(), raw)
        };
        self.request_image(key, &url);
        if let Some(tex) = self.textures.get(key) {
            draw_img_fit(ui, tex, w, h);
        } else if self.img_failed.contains(key) {
            self.placeholder(ui, "", w, h, Color32::from_rgb(0x2A, 0x2E, 0x3A));
        } else {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(w, h), egui::Sense::hover());
            ui.painter().rect_filled(
                rect,
                CornerRadius::same(8),
                Color32::from_rgb(0x2A, 0x2E, 0x3A),
            );
        }
    }

    /// 卡片封面：本地封面图优先；无则按类别渐变兜底。
    fn card_cover(&mut self, ui: &mut egui::Ui, n: &NoteCard, w: f32) {
        if let Some(cover) = &n.cover {
            let url = self.cover_url(cover);
            self.request_image(&n.id, &url);
            if let Some(tex) = self.textures.get(&n.id) {
                draw_img_fit(ui, tex, w, w * 0.6);
                return;
            }
            if self.img_failed.contains(&n.id) {
                self.placeholder(ui, &n.title, w, w * 0.6, category_color(&n.category));
                return;
            }
            // 加载中
            let (rect, _) = ui.allocate_exact_size(egui::vec2(w, w * 0.6), egui::Sense::hover());
            ui.painter().rect_filled(rect, CornerRadius::same(8), category_color(&n.category));
            let p = ui.painter();
            p.text(rect.center(), Align2::CENTER_CENTER, "…", egui::FontId::proportional(16.0), theme::muted());
            return;
        }
        self.placeholder(ui, &n.title, w, w * 0.6, category_color(&n.category));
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

    fn placeholder(&mut self, ui: &mut egui::Ui, title: &str, w: f32, h: f32, color: Color32) {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(w, h), egui::Sense::hover());
        ui.painter()
            .rect_filled(rect, CornerRadius::same(8), color);
        let glyph = title.chars().next().unwrap_or('音');
        let p = ui.painter();
        p.text(rect.center(), Align2::CENTER_CENTER, glyph.to_string(), egui::FontId::proportional(18.0), Color32::from_rgba_unmultiplied(255, 255, 255, 200));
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

        self.card_toolbar(ui);
        ui.add_space(8.0);

        let filtered = filter_notes(&self.notes, &self.search, &self.filter);
        if filtered.is_empty() {
            ui.label(RichText::new("没有符合条件的笔记。").color(theme::muted()));
            return;
        }

        let card_w = 236.0;
        let gap = 14.0;
        let full = ui.available_width();
        let cols = (((full + gap) / (card_w + gap)).floor() as usize).max(1);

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

    fn card_toolbar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let w = (ui.available_width() - 240.0).max(140.0);
            ui.add(
                egui::TextEdit::singleline(&mut self.search)
                    .hint_text("搜索标题 / 标签 / 来源…")
                    .desired_width(w),
            );
            if !self.search.trim().is_empty() && ui.small_button("×").clicked() {
                self.search.clear();
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(
                    RichText::new(format!("共 {} 条", self.notes.len()))
                        .color(theme::muted())
                        .size(12.0),
                );
            });
        });
        ui.add_space(8.0);
        // 筛选 chips
        let n = self.notes.len();
        ui.horizontal(|ui| {
            let (all, series, single) = counts_by_kind(&self.notes);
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
            if n > 0 {
                ui.label(RichText::new("·").color(theme::muted()));
                ui.label(
                    RichText::new("提示: 点击卡片打开详情")
                        .color(theme::muted())
                        .size(11.5),
                );
            }
            self.filter = cur;
        });
    }

    fn note_card(&mut self, ui: &mut egui::Ui, n: &NoteCard, card_w: f32) {
        let inner = theme::card().show(ui, |ui| {
            ui.set_min_width(card_w - 28.0);
            // 封面
            self.card_cover(ui, n, card_w - 28.0);
            ui.add_space(6.0);
            // 标题
            ui.label(
                RichText::new(zh(n.title.as_str()))
                    .size(14.0)
                    .strong()
                    .color(theme::text()),
            );
            ui.add_space(2.0);
            // meta
            ui.label(
                RichText::new(format!(
                    "{} · {}",
                    if n.platform.is_empty() { "视频" } else { &n.platform },
                    if n.date.is_empty() { n.created_at.to_string() } else { n.date.clone() }
                ))
                .color(theme::muted())
                .size(11.5),
            );
            if let Some(s) = &n.series {
                ui.label(
                    RichText::new(format!("系列 · {}·{}", s.title, s.page.as_deref().unwrap_or("")))
                        .color(theme::accent())
                        .size(11.5),
                );
            }
            if !n.tags.is_empty() {
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    for t in &n.tags {
                        theme::chip(ui, t);
                    }
                });
            }
            ui.add_space(4.0);
            // 状态 chip
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(if n.status == "pending" { "待处理" } else { "已生成" })
                        .color(if n.status == "pending" { theme::warning() } else { theme::success() })
                        .size(11.5)
                        .strong(),
                );
                if n.kind == "series" {
                    ui.label(RichText::new("系列").color(theme::accent()).size(11.5));
                }
                let d = n.duration();
                if d > 0.0 {
                    ui.label(
                        RichText::new(format!("{}", mmss(d as u32)))
                            .color(theme::muted())
                            .size(11.5),
                    );
                }
            });
        });
        if inner.response.interact(egui::Sense::click()).clicked() {
            self.open_note(n);
        }
    }

    // ---------------- 详情面板 ----------------

    fn detail_panel(&mut self, ctx: &egui::Context, body_rect: egui::Rect) {
        let inset = 16.0;
        let w = (body_rect.width() - inset * 2.0).max(320.0);
        let h = (body_rect.height() - inset * 2.0).max(240.0);
        let target_top = body_rect.top() + inset;
        let y = target_top - (1.0 - self.detail_slide) * h;
        let pos = egui::pos2(body_rect.left() + inset, y);

        egui::Area::new(egui::Id::new("wb_detail"))
            .fixed_pos(pos)
            .constrain(false)
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(theme::card_color())
                    .stroke(Stroke::new(1.0, theme::border()))
                    .corner_radius(CornerRadius::same(12))
                    .inner_margin(Margin::same(0))
                    .show(ui, |ui| {
                        ui.set_width(w);
                        ui.set_height(h);
                        self.detail_content(ui, w);
                    });
            });
    }

    fn detail_content(&mut self, ui: &mut egui::Ui, w: f32) {
        // 顶部：标题 + 元信息 + 关闭
        ui.horizontal(|ui| {
            ui.set_width(w);
            let title = self
                .active
                .as_ref()
                .map(|d| d.entry.title.clone())
                .unwrap_or_else(|| "加载中…".to_string());
            ui.label(RichText::new(zh(&title)).size(17.0).strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("×").clicked() {
                    self.close_detail();
                }
            });
        });
        if let Some(d) = &self.active {
            ui.label(
                RichText::new(format!(
                    "{} · {} · {}",
                    if d.entry.platform.is_empty() { "视频" } else { &d.entry.platform },
                    d.entry.id,
                    if d.entry.date.is_empty() { "" } else { &d.entry.date }
                ))
                .color(theme::muted())
                .size(11.5),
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

        // 分P条（仅系列）
        if d.entry.kind == "series" {
            if let Some(ov) = self.series.clone() {
                if !ov.pages.is_empty() {
                    ui.horizontal_wrapped(|ui| {
                        for p in &ov.pages {
                            let current = p.note_id == d.entry.id;
                            let label = format!(
                                "P{} {}",
                                p.page.as_deref().unwrap_or(""),
                                if p.page_title.is_empty() { "" } else { &p.page_title }
                            );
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

        // 文档流（滚动）
        egui::ScrollArea::vertical()
            .id_salt("wb_doc")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.set_width(w - 40.0);
                if d.doc.is_empty() {
                    ui.weak("暂无文档流。");
                    return;
                }
                for b in &d.doc {
                    self.doc_block(ui, b, d.entry.duration());
                }
            });
    }

    // 占位视频预览条
    fn vpbar(&mut self, ui: &mut egui::Ui, entry: &NoteCard) {
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                // 缩略图
                if let Some(cover) = &entry.cover {
                    let url = self.cover_url(cover);
                    self.request_image(&entry.id, &url);
                    if let Some(tex) = self.textures.get(&entry.id) {
                        draw_img_fit(ui, tex, 110.0, 62.0);
                    } else if self.img_failed.contains(&entry.id) {
                        self.placeholder(ui, &entry.title, 110.0, 62.0, Color32::from_rgb(0x1E, 0x29, 0x3B));
                    } else {
                        let (rect, _) = ui.allocate_exact_size(egui::vec2(110.0, 62.0), egui::Sense::hover());
                        ui.painter().rect_filled(rect, CornerRadius::same(8), Color32::from_rgb(0x1E, 0x29, 0x3B));
                    }
                } else {
                    self.placeholder(ui, &entry.title, 110.0, 62.0, Color32::from_rgb(0x1E, 0x29, 0x3B));
                }
                ui.add_space(10.0);
                // 信息 + 进度条
                ui.vertical(|ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new(zh(&entry.title)).size(12.5).strong());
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
                ui.label(
                    RichText::new(zh(&b.text))
                        .font(theme::bold_font(16.5))
                        .color(theme::text()),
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
                        ui.label(RichText::new(&b.text).monospace().size(12.5).color(theme::muted()));
                        if let Some(t) = &b.time {
                            if time_pill(ui, t) {
                                self.seek_target = t.sec as f32;
                            }
                        }
                    });
            }
            _ => {
                ui.label(RichText::new(zh(&b.text)).size(13.5).color(theme::text()));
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
        self.wf_submitting = true;
        self.wf_batch_error = None;
        self.wf_batch_title = title.clone();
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

fn parse_notes(b: &str) -> Result<Vec<NoteCard>, String> {
    let v: serde_json::Value = serde_json::from_str(b).map_err(|e| e.to_string())?;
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

/// 类别 / 状态 → 兜底渐变主色。
fn category_color(cat: &str) -> Color32 {
    match cat {
        "gold" => Color32::from_rgb(0xB4, 0x8A, 0x1E),
        "blue" => Color32::from_rgb(0x25, 0x62, 0xEB),
        "purple" => Color32::from_rgb(0x93, 0x3E, 0xAE),
        "orange" => Color32::from_rgb(0xD9, 0x77, 0x06),
        "indigo" => Color32::from_rgb(0x4F, 0x46, 0xE5),
        _ => Color32::from_rgb(0x47, 0x55, 0x69),
    }
}

/// 把图片纹理按比例缩放进 (w,h)，居中。
fn draw_img_fit(ui: &mut egui::Ui, tex: &egui::TextureHandle, w: f32, h: f32) {
    let sz = tex.size_vec2();
    let scale = (w / sz.x).min(h / sz.y).min(1.0);
    let disp = sz * scale;
    ui.add(egui::Image::from_texture(tex).fit_to_exact_size(disp));
}

/// 筛选 chip（可点）：选中用 accent 浅底 + accent 文字。
fn filter_chip(ui: &mut egui::Ui, text: &str, selected: bool) -> egui::Response {
    let fill = if selected {
        theme::accent_soft_active()
    } else {
        theme::accent_soft()
    };
    let txt_color = if selected { theme::accent() } else { theme::muted() };
    egui::Frame::new()
        .fill(fill)
        .corner_radius(CornerRadius::same(255))
        .inner_margin(Margin::symmetric(10, 4))
        .show(ui, |ui| {
            ui.label(RichText::new(text).color(txt_color).size(12.0));
        })
        .response
        .interact(egui::Sense::click())
}

/// 通用 chip 按钮（分P条胶囊）。
fn chip_button(ui: &mut egui::Ui, text: &str, selected: bool) -> egui::Response {
    let fill = if selected {
        theme::accent_soft_active()
    } else {
        theme::accent_soft()
    };
    let txt_color = if selected { theme::accent() } else { theme::muted() };
    egui::Frame::new()
        .fill(fill)
        .corner_radius(CornerRadius::same(255))
        .inner_margin(Margin::symmetric(10, 4))
        .show(ui, |ui| {
            ui.label(RichText::new(text).color(txt_color).size(12.0));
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
            ui.label(RichText::new(label).color(theme::accent()).size(11.5));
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
