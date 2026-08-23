//! 顶层 App：三视图导航 + 解析主流程 + 结构化结果渲染。
//! UI 线程永不阻塞：请求走后台线程 + mpsc，每帧 drain；图片走独立线程解码后注册纹理。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use base64::Engine as _;
use crate::backend::Backend;
use crate::http::{BatchCreated, BatchStatus, Http, JobStatus, MindNode, ResolveResult, Structured};
use crate::state::{self, migrate_legacy, Config, HistoryDetail, HistoryEntry, HistoryStore};
use crate::styles;
use crate::theme;

#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Parse,
    Library,
    Workbench,
    Publish,
    Settings,
}

/// 导航图标类型（自绘线稿，与汉堡徽标同一视觉语言）。
enum NavKind {
    Parse,
    Library,
    Publish,
    Settings,
}

#[derive(Clone, Copy)]
enum PaletteAction {
    Parse,
    Library,
    Settings,
    ToggleDrawer,
}

/// PDF 导出时关键帧的来源：解析结果为后端相对路径，历史为本地文件。
#[derive(Clone)]
enum FrameSource {
    Urls(Vec<String>),
    Local(Vec<PathBuf>),
}

#[derive(Clone)]
enum ParseStage {
    Idle,
    Resolving,
    Resolved(ResolveResult),
    Submitting,
    Running { job_id: String, progress: f32, msg: String, partial: Option<String> },
    /// 分P批量排队总结:每个分P一个子任务,顺序执行。
    Batch {
        batch_id: String,
        title: String,
        jobs: Vec<BatchJobItem>,
    },
    Done {
        title: String,
        markdown: String,
        srt: String,
        structured: Structured,
        frames: Vec<String>,
    },
    Error(String),
}

/// 批量任务里的单个分P状态(随轮询更新;saved 标记是否已写入文库)。
#[derive(Clone)]
struct BatchJobItem {
    job_id: String,
    index: u32,
    part: String,
    status: String,
    progress: f32,
    msg: String,
    title: String,
    saved: bool,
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
    Resolved(Result<ResolveResult, String>),
    JobCreated(Result<String, String>),
    JobPoll(JobStatus),
    BatchCreated(Result<BatchCreated, String>),
    BatchPoll(BatchStatus),
    /// 批量任务中某分P完成:取其详情入库(job_id, 详情)。
    BatchDetail(String, JobStatus),
    UploadPicked(Option<PathBuf>),
    HistorySaved(HistoryEntry),
    BgImagePicked(Option<PathBuf>),
    /// 发布结果：(ok, 消息, 文档链接)。
    PublishResult(bool, String, Option<String>),
    /// AI 成本估算结果：(结果, 等待确认的提交快照)。
    CostEstimate(Result<serde_json::Value, String>, CostConfirm),
    Toast(String),
    /// 知识库卡片墙索引（GET /api/notes）。
    NoteIndex(Result<Vec<NoteCard>, String>),
    /// 单条笔记详情（GET /api/notes/{id}）。
    NoteDetailLoaded(Result<NoteDetail, String>),
    /// 系列概览（GET /api/series/{sid}/overview）。
    SeriesOverview(Result<SeriesOverview, String>),
}

/// 等待用户确认的 AI 成本提交（提交按钮先查价,确认后才真正提交）。
#[derive(Clone)]
struct CostConfirm {
    url: String,
    title: String,
    bvid: String,
    /// 空 = 单任务提交;非空 = 批量分P提交(每项 {index,cid,part})。
    pages: Vec<serde_json::Value>,
    est: serde_json::Value,
}

enum ImageMsg {
    Loaded(String, Result<egui::ColorImage, String>),
}

// ---------------- 文库工作台（v0.6）数据模型 ----------------
// 来自后端 /api/notes 系端点，仅视图使用，不改后端。

/// 卡片墙索引条目。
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

#[derive(Clone, Default, serde::Deserialize)]
pub struct NoteSeries {
    #[serde(default)] pub id: String,
    #[serde(default)] pub title: String,
    #[serde(default)] pub page: Option<String>,
    #[serde(default)] pub page_title: String,
    #[serde(default)] pub total: Option<String>,
}

/// count 子对象：mindmap/timeline/qa/glossary。
#[derive(Clone, Default, serde::Deserialize)]
pub struct NoteCounts {
    #[serde(default)] pub mindmap: u32,
    #[serde(default)] pub timeline: u32,
    #[serde(default)] pub qa: u32,
    #[serde(default)] pub glossary: u32,
}

/// 单条笔记详情（含文档流块）。
#[derive(Clone, Default, serde::Deserialize)]
pub struct NoteDetail {
    pub entry: NoteCard,
    #[serde(default)] pub frontmatter: serde_json::Map<String, serde_json::Value>,
    #[serde(default)] pub structured: Structured,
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
#[derive(Clone, Default, serde::Deserialize)]
pub struct SeriesOverview {
    #[serde(default)] pub series_title: String,
    #[serde(default)] pub total: u32,
    #[serde(default)] pub done: u32,
    #[serde(default)] pub pages: Vec<SeriesPage>,
}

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

pub struct VideoLensApp {
    backend: Option<Backend>,
    http: Http,
    view: View,
    /// 独立工作台视图（v0.6）：卡片墙 + 详情面板 + 精简工作流。
    wb: crate::workbench::State,
    url_input: String,
    stage: ParseStage,
    backend_status: BackendStatus,
    tx: Sender<UiEvent>,
    rx: Receiver<UiEvent>,
    img_tx: Sender<ImageMsg>,
    img_rx: Receiver<ImageMsg>,
    textures: HashMap<String, egui::TextureHandle>,
    img_requested: HashSet<String>,
    img_failed: HashSet<String>,
    history: HistoryStore,
    config: Config,
    selected_history: Option<String>,
    detail: Option<HistoryDetail>,
    pending_source: String,
    pending_platform: String,
    last_url: String,
    last_job_id: String,
    last_platform: String,
    /// 分P勾选状态(与解析结果的 pages 一一对应,默认全选)。
    page_checked: Vec<bool>,
    /// 批量任务标题(提交时快照)。
    batch_title: String,
    toast: Option<(String, Instant)>,
    nav_open: bool,
    // 外观运行时状态
    palette: Option<theme::Palette>,
    zoom: f32,
    bg_image_path: Option<PathBuf>,
    // 历史多选删除
    history_selected: HashSet<String>,
    confirm_delete: bool,
    // 文库视图搜索/筛选
    library_search: String,
    library_filter: String,
    // 结果大纲跳转
    scroll_target: Option<String>,
    // 结果页内搜索 + 高亮
    result_search: String,
    result_match: usize,
    // 思维导图节点折叠状态（节点 key → 已折叠）
    mm_collapsed: HashSet<String>,
    // 思维导图视图:true=导图 / false=大纲
    mm_view_map: bool,
    // 发布结果对话框：(ok, 消息, 文档链接)
    publish_result: Option<(bool, String, Option<String>)>,
    // AI 成本确认弹窗(提交前估算):Some=等待用户确认
    cost_confirm: Option<CostConfirm>,
    // 最近一次解析的整视频时长(秒),成本估算兜底用
    last_duration_sec: f64,
    // 命令面板（Ctrl+K）
    palette_open: bool,
    palette_query: String,
    // 后端未就绪时暂存的拖拽文件路径（就绪后自动上传）
    pending_drop: Option<PathBuf>,
    // 设置页暂存副本：编辑只改副本，点「保存设置」才写入 config 并整体生效
    staged_config: Option<Config>,
    // 调试截图（SHIYU_SHOT / SHIYU_AUTOVIEW 环境变量触发，正常使用无感）
    debug_start: Instant,
    debug_loaded: bool,
    shot_requested: usize,
    shot_saved: usize,
    // 文库工作台（v0.6）：卡片墙索引
    notes_index: Option<Vec<NoteCard>>,
    notes_loading: bool,
    notes_error: Option<String>,
    notes_dirty: bool,
    // 文库工作台：详情面板
    active_note: Option<NoteDetail>,
    active_note_loading: bool,
    active_note_error: Option<String>,
    /// 详情面板是否展开（关闭时保持数据做退场动画，t=0 后清空）。
    detail_slide_open: bool,
    /// 当前选中分P（0=总览，>0 = 第 N 个分P）。
    active_page: usize,
    /// 当前系列概览（仅 kind=series 时有）。
    series_overview: Option<SeriesOverview>,
    /// 视频预览条定位（秒）。
    seek_sec: f32,
    /// 文库卡片墙筛选：all / series / single / book。
    library_kind: String,
    /// 封面图片 key（避免重复请求）。
    cover_fallback: bool,
}

/// 把 AI 配置字段写入请求体(只带非空字段,改设置即生效;单任务/批量共用)。
fn insert_api_config(obj: &mut serde_json::Map<String, serde_json::Value>, cfg: &Config) {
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

/// 构造创建任务的请求体：只携带非空的 AI 配置字段（改设置即生效）。
fn job_payload(url: String, cfg: Config) -> serde_json::Value {
    let mut obj = serde_json::Map::new();
    obj.insert("url".into(), url.into());
    obj.insert("language".into(), "zh".into());
    obj.insert("do_ai_clean".into(), true.into());
    insert_api_config(&mut obj, &cfg);
    serde_json::Value::Object(obj)
}

impl VideoLensApp {
    pub fn new() -> Self {
        let (tx, rx) = channel::<UiEvent>();
        let (img_tx, img_rx) = channel::<ImageMsg>();

        let (backend, http, backend_status) = match Backend::spawn() {
            Ok(b) => {
                let http = Http::new(b.port);
                let tx2 = tx.clone();
                let h = http.clone();
                thread::spawn(move || poll_health(h, tx2));
                (Some(b), http, BackendStatus::Starting)
            }
            Err(e) => (None, Http::new(0), BackendStatus::Failed(e)),
        };

        let config = Config::load();

        let mut history = HistoryStore::load();
        let migrated = migrate_legacy(&mut history);
        let mut auto_deleted = 0usize;
        if let Some(days) = config.auto_delete_days {
            auto_deleted = history.prune_older_than(days);
        }
        let initial_toast = if migrated > 0 {
            Some((
                format!("已从旧版导入 {migrated} 条历史"),
                Instant::now() + Duration::from_secs(6),
            ))
        } else if auto_deleted > 0 {
            Some((
                format!("已按设置自动清理 {auto_deleted} 条过期历史"),
                Instant::now() + Duration::from_secs(6),
            ))
        } else {
            None
        };

        Self {
            backend,
            wb: crate::workbench::State::new(http.clone()),
            http,
            view: View::Workbench,
            url_input: String::new(),
            stage: ParseStage::Idle,
            backend_status,
            tx,
            rx,
            img_tx,
            img_rx,
            textures: HashMap::new(),
            img_requested: HashSet::new(),
            img_failed: HashSet::new(),
            history,
            config,
            selected_history: None,
            detail: None,
            pending_source: String::new(),
            pending_platform: String::new(),
            last_url: String::new(),
            last_job_id: String::new(),
            last_platform: String::new(),
            page_checked: Vec::new(),
            batch_title: String::new(),
            toast: initial_toast,
            nav_open: true,
            palette: None,
            zoom: 0.0,
            bg_image_path: None,
            history_selected: HashSet::new(),
            confirm_delete: false,
            library_search: String::new(),
            library_filter: String::new(),
            scroll_target: None,
            result_search: String::new(),
            result_match: 0,
            mm_collapsed: HashSet::new(),
            mm_view_map: true,
            publish_result: None,
            cost_confirm: None,
            last_duration_sec: 0.0,
            palette_open: false,
            palette_query: String::new(),
            pending_drop: None,
            staged_config: None,
            debug_start: Instant::now(),
            debug_loaded: false,
            shot_requested: 0,
            shot_saved: 0,
            notes_index: None,
            notes_loading: false,
            notes_error: None,
            notes_dirty: false,
            active_note: None,
            active_note_loading: false,
            active_note_error: None,
            detail_slide_open: false,
            active_page: 0,
            series_overview: None,
            seek_sec: 0.0,
            library_kind: "all".to_string(),
            cover_fallback: false,
        }
    }

    fn drain_events(&mut self) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                UiEvent::BackendReady => self.backend_status = BackendStatus::Ready,
                UiEvent::BackendFailed(e) => self.backend_status = BackendStatus::Failed(e),
                UiEvent::Resolved(Ok(r)) => {
                    // 分P勾选默认全选
                    self.page_checked = vec![true; r.pages.len()];
                    self.last_duration_sec = r.duration as f64;
                    self.stage = ParseStage::Resolved(r);
                }
                UiEvent::Resolved(Err(e)) => self.stage = ParseStage::Error(e),
                UiEvent::JobCreated(Ok(id)) => {
                    self.stage = ParseStage::Running {
                        job_id: id.clone(),
                        progress: 0.0,
                        msg: "排队中".into(),
                        partial: None,
                    };
                    self.start_job_poll(id);
                }
                UiEvent::JobCreated(Err(e)) => self.stage = ParseStage::Error(e),
                UiEvent::BatchCreated(Ok(b)) => {
                    let jobs = b
                        .jobs
                        .iter()
                        .map(|j| BatchJobItem {
                            job_id: j.job_id.clone(),
                            index: j.index,
                            part: j.part.clone(),
                            status: "pending".into(),
                            progress: 0.0,
                            msg: "排队中".into(),
                            title: String::new(),
                            saved: false,
                        })
                        .collect();
                    let batch_id = b.batch_id.clone();
                    self.stage = ParseStage::Batch {
                        batch_id: batch_id.clone(),
                        title: self.batch_title.clone(),
                        jobs,
                    };
                    self.start_batch_poll(batch_id);
                }
                UiEvent::BatchCreated(Err(e)) => self.stage = ParseStage::Error(e),
                UiEvent::BatchPoll(b) => {
                    // 已完成且未入库的分P:拉详情写文库
                    let saved_ids: HashMap<String, bool> = match &self.stage {
                        ParseStage::Batch { jobs, .. } => jobs
                            .iter()
                            .map(|j| (j.job_id.clone(), j.saved))
                            .collect(),
                        _ => HashMap::new(),
                    };
                    for s in b.jobs.iter() {
                        if (s.status == "done" || s.status == "error")
                            && !saved_ids.get(&s.job_id).copied().unwrap_or(false)
                            && s.status == "done"
                        {
                            let job_id = s.job_id.clone();
                            let tx = self.tx.clone();
                            let http = self.http.clone();
                            thread::spawn(move || {
                                if let Ok(raw) = http.get_json(&format!("/api/jobs/{job_id}")) {
                                    if let Ok(d) = serde_json::from_str::<JobStatus>(&raw) {
                                        let _ = tx.send(UiEvent::BatchDetail(job_id, d));
                                    }
                                }
                            });
                        }
                    }
                    let jobs = b
                        .jobs
                        .iter()
                        .map(|s| {
                            let saved = saved_ids.get(&s.job_id).copied().unwrap_or(false);
                            BatchJobItem {
                                job_id: s.job_id.clone(),
                                index: s.index,
                                part: s.part.clone(),
                                status: s.status.clone(),
                                progress: s.progress,
                                msg: s.msg.clone(),
                                title: s.title.clone(),
                                saved,
                            }
                        })
                        .collect();
                    let (batch_id, title) = match &self.stage {
                        ParseStage::Batch { batch_id, title, .. } => {
                            (batch_id.clone(), title.clone())
                        }
                        _ => (b.batch_id.clone(), self.batch_title.clone()),
                    };
                    self.stage = ParseStage::Batch { batch_id, title, jobs };
                }
                UiEvent::BatchDetail(job_id, s) => {
                    if s.status == "done" {
                        let title = s.title.clone();
                        let md = s.markdown.clone().unwrap_or_default();
                        let srt = s.srt.clone().unwrap_or_default();
                        let structured = s.structured.clone().unwrap_or_default();
                        let frames = s.frames.clone();
                        let source = self.pending_source.clone();
                        let platform = self.pending_platform.clone();
                        self.save_history(
                            job_id.clone(),
                            title.clone(),
                            md,
                            srt,
                            structured,
                            frames,
                            source,
                            platform,
                        );
                    }
                    if let ParseStage::Batch { jobs, .. } = &mut self.stage {
                        if let Some(j) = jobs.iter_mut().find(|j| j.job_id == job_id) {
                            j.saved = true;
                            if !s.title.is_empty() {
                                j.title = s.title.clone();
                            }
                        }
                    }
                }
                UiEvent::JobPoll(s) => match s.status.as_str() {
                    "done" => {
                        let job_id = s.id.clone();
                        self.last_job_id = job_id.clone();
                        let title = s.title.clone();
                        let md = s.markdown.clone().unwrap_or_default();
                        let srt = s.srt.clone().unwrap_or_default();
                        let structured = s.structured.clone().unwrap_or_default();
                        let frames = s.frames.clone();
                        let source = self.pending_source.clone();
                        let platform = self.pending_platform.clone();
                        self.stage = ParseStage::Done {
                            title: title.clone(),
                            markdown: md.clone(),
                            srt: srt.clone(),
                            structured: structured.clone(),
                            frames: frames.clone(),
                        };
                        self.save_history(job_id, title, md, srt, structured, frames, source, platform);
                    }
                    "error" => self.stage = ParseStage::Error(s.msg.clone()),
                    _ => {
                        self.stage = ParseStage::Running {
                            job_id: s.id.clone(),
                            progress: s.progress,
                            msg: s.msg.clone(),
                            partial: s.partial.clone(),
                        };
                    }
                },
                UiEvent::UploadPicked(Some(p)) => self.start_upload(p),
                UiEvent::UploadPicked(None) => {}
                UiEvent::BgImagePicked(Some(p)) => {
                    let key = p.to_string_lossy().to_string();
                    // 设置页处于暂存模式：写入暂存副本，点「保存设置」才生效；
                    // 其余视图直接写入 config 并保存。
                    if self.view == View::Settings {
                        let staged = self
                            .staged_config
                            .get_or_insert_with(|| self.config.clone());
                        staged.bg_image = Some(key.clone());
                    } else {
                        self.config.bg_image = Some(key.clone());
                        self.config.save();
                    }
                    // 清除该路径的失败/在途标记并重置当前路径，允许同一路径重新解码。
                    self.img_failed.remove(&key);
                    self.img_requested.remove(&key);
                    self.bg_image_path = None;
                }
                UiEvent::BgImagePicked(None) => {}
                UiEvent::HistorySaved(e) => {
                    self.history.insert(e);
                    // 文库卡片墙随保存刷新
                    self.notes_dirty = true;
                }
                UiEvent::PublishResult(ok, msg, url) => {
                    self.publish_result = Some((ok, msg, url));
                }
                UiEvent::Toast(msg) => {
                    self.toast = Some((msg, Instant::now() + Duration::from_secs(4)));
                }
                UiEvent::CostEstimate(r, snapshot) => {
                    match r {
                        Ok(est) => {
                            self.cost_confirm = Some(CostConfirm { est, ..snapshot });
                        }
                        Err(msg) => {
                            // 估算接口不可用(旧后端/网络)也允许直接提交,不阻塞用户
                            self.toast = Some((format!("成本估算失败,直接提交:{msg}"), Instant::now()));
                            self.run_cost_submit(snapshot);
                        }
                    }
                }
                UiEvent::NoteIndex(r) => {
                    self.notes_loading = false;
                    match r {
                        Ok(notes) => {
                            self.notes_index = Some(notes);
                            self.notes_error = None;
                            self.notes_dirty = false;
                        }
                        Err(e) => self.notes_error = Some(e),
                    }
                }
                UiEvent::NoteDetailLoaded(r) => {
                    self.active_note_loading = false;
                    match r {
                        Ok(d) => {
                            self.active_note = Some(d);
                            self.active_note_error = None;
                        }
                        Err(e) => self.active_note_error = Some(e),
                    }
                }
                UiEvent::SeriesOverview(r) => {
                    match r {
                        Ok(ov) => self.series_overview = Some(ov),
                        Err(_) => self.series_overview = None,
                    }
                }
            }
        }
    }

    fn drain_images(&mut self, ctx: &egui::Context) {
        while let Ok(ImageMsg::Loaded(key, result)) = self.img_rx.try_recv() {
            match result {
                Ok(img) => {
                    let tex = ctx.load_texture(key.clone(), img, egui::TextureOptions::LINEAR);
                    self.textures.insert(key, tex);
                }
                Err(_) => {
                    self.img_failed.insert(key);
                }
            }
        }
    }

    /// 请求加载一张图片（异步，去重）。key 同时作为纹理名与去重键。
    fn request_image(&mut self, key: &str, url: &str) {
        if self.textures.contains_key(key)
            || self.img_requested.contains(key)
            || self.img_failed.contains(key)
        {
            return;
        }
        self.img_requested.insert(key.to_string());
        let key2 = key.to_string();
        let url2 = url.to_string();
        let http = self.http.clone();
        let tx = self.img_tx.clone();
        thread::spawn(move || {
            let result = http.get_bytes(&url2).and_then(|b| crate::images::decode_image(&b));
            let _ = tx.send(ImageMsg::Loaded(key2, result));
        });
    }

    fn frame_url(&self, path: &str) -> String {
        if path.starts_with("http") {
            path.to_string()
        } else {
            format!("{}{}", self.http.base(), path)
        }
    }

    fn show_texture(&self, ui: &mut egui::Ui, key: &str, max_w: f32) {
        match self.textures.get(key) {
            Some(tex) => {
                let sz = tex.size_vec2();
                let scale = (max_w / sz.x).min(1.0);
                let disp = sz * scale;
                ui.add(egui::Image::from_texture(tex).fit_to_exact_size(disp));
            }
            None => {
                if self.img_failed.contains(key) {
                    ui.weak("图片加载失败");
                } else {
                    ui.spinner();
                }
            }
        }
    }

    fn start_resolve(&mut self) {
        let url = self.url_input.trim().to_string();
        if url.is_empty() {
            return;
        }
        self.stage = ParseStage::Resolving;
        let tx = self.tx.clone();
        let http = self.http.clone();
        thread::spawn(move || {
            let payload = serde_json::json!({ "url": url });
            let r = http
                .post_json("/api/resolve", &payload)
                .and_then(|b| serde_json::from_str::<ResolveResult>(&b).map_err(|e| e.to_string()));
            let _ = tx.send(UiEvent::Resolved(r));
        });
    }

    fn start_submit(&mut self) {
        let url = self.url_input.trim().to_string();
        self.submit_url(url);
    }

    /// 提交 / 重新解析 / 上传前从磁盘重读配置，避免用到启动时缓存的旧值。
    /// 用户手动改 config.json 或改后未重启时，self.config 会过期，
    /// 导致 AI 用旧 Key / 模型 / 地址而调用失败。
    fn fresh_config(&mut self) -> Config {
        self.config = Config::load();
        self.config.clone()
    }

    /// 提交一个链接开始转录（start_submit / 重新解析共用）。
    fn submit_url(&mut self, url: String) {
        if url.is_empty() {
            return;
        }
        self.last_url = url.clone();
        let platform = match &self.stage {
            ParseStage::Resolved(r) if !r.platform.is_empty() => r.platform.clone(),
            _ if !self.last_platform.is_empty() => self.last_platform.clone(),
            _ => "链接".to_string(),
        };
        self.last_platform = platform.clone();
        self.pending_source = url.clone();
        self.pending_platform = platform;
        self.stage = ParseStage::Submitting;
        let tx = self.tx.clone();
        let http = self.http.clone();
        let cfg = self.fresh_config();
        thread::spawn(move || {
            let payload = job_payload(url, cfg);
            let r = http.post_json("/api/jobs", &payload).and_then(|b| {
                let v: serde_json::Value = serde_json::from_str(&b).map_err(|e| e.to_string())?;
                v["job_id"]
                    .as_str()
                    .map(|s| s.to_string())
                    .ok_or_else(|| "响应缺少 job_id".to_string())
            });
            let _ = tx.send(UiEvent::JobCreated(r));
        });
    }

    /// 提交前查价:按已勾选分P的时长估算 AI 成本,弹窗确认后才真正提交。
    /// 单任务 pages 为空;批量任务 pages 为 [{index,cid,part}]。
    fn request_cost_confirm(&mut self, url: String, title: String, bvid: String,
                            pages: Vec<serde_json::Value>) {
        if url.is_empty() {
            return;
        }
        // 收集时长(已勾选分P的 duration;解析结果里拿)
        let mut durations: Vec<f64> = Vec::new();
        if let ParseStage::Resolved(r) = &self.stage {
            for (i, p) in r.pages.iter().enumerate() {
                let checked = p.index <= 1 || self.page_checked.get(i).copied().unwrap_or(true);
                if pages.is_empty() {
                    // 单任务:只取第 1P 时长
                    if p.index == 1 {
                        durations.push(p.duration as f64);
                    }
                } else if checked {
                    durations.push(p.duration as f64);
                }
            }
        }
        if durations.is_empty() && self.last_duration_sec > 0.0 {
            durations.push(self.last_duration_sec);
        }
        let snapshot = CostConfirm {
            url,
            title,
            bvid,
            pages,
            est: serde_json::Value::Null,
        };
        let tx = self.tx.clone();
        let http = self.http.clone();
        let cfg = self.fresh_config();
        thread::spawn(move || {
            let mut obj = serde_json::Map::new();
            obj.insert("durations".into(), serde_json::Value::Array(
                durations.into_iter().map(|d| serde_json::json!(d)).collect()));
            obj.insert("vision".into(), if cfg.vision == Some(true) || cfg.vision.is_none() { serde_json::json!(true) } else { serde_json::json!(false) });
            insert_api_config(&mut obj, &cfg);
            let payload = serde_json::Value::Object(obj);
            let r = http.post_json("/api/jobs/cost-estimate", &payload)
                .and_then(|b| serde_json::from_str::<serde_json::Value>(&b).map_err(|e| e.to_string()))
                .map(|v| v.get("est").cloned().unwrap_or(v));
            let _ = tx.send(UiEvent::CostEstimate(r, snapshot));
        });
    }

    /// 用户已确认/估算失败回退:执行实际提交。
    fn run_cost_submit(&mut self, cc: CostConfirm) {
        if cc.pages.is_empty() {
            self.submit_url(cc.url);
        } else {
            self.submit_batch_pages(cc.url, cc.title, cc.bvid, cc.pages);
        }
    }

    /// 一键分P总结:把勾选的分P批量提交排队(默认全选,可在卡片里取消勾选)。
    fn start_batch(&mut self) {
        let url = self.url_input.trim().to_string();
        if url.is_empty() {
            return;
        }
        let (title, bvid, pages): (String, String, Vec<serde_json::Value>) = match &self.stage {
            ParseStage::Resolved(r) => {
                let pages = r
                    .pages
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| self.page_checked.get(*i).copied().unwrap_or(true))
                    .map(|(_, p)| {
                        serde_json::json!({"index": p.index, "cid": p.cid, "part": p.part})
                    })
                    .collect();
                (r.title.clone(), r.bvid.clone(), pages)
            }
            _ => return,
        };
        if pages.is_empty() {
            return;
        }
        self.request_cost_confirm(url, title, bvid, pages);
    }

    /// 批量提交(确定后的执行路径;请求体与旧 start_batch 一致)。
    fn submit_batch_pages(&mut self, url: String, title: String, bvid: String,
                          pages: Vec<serde_json::Value>) {
        if pages.is_empty() {
            return;
        }
        self.batch_title = title.clone();
        self.pending_source = url.clone();
        self.pending_platform = "bilibili".to_string();
        self.stage = ParseStage::Submitting;
        let tx = self.tx.clone();
        let http = self.http.clone();
        let cfg = self.fresh_config();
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
            insert_api_config(&mut obj, &cfg);
            let payload = serde_json::Value::Object(obj);
            let r = http
                .post_json("/api/jobs/batch", &payload)
                .and_then(|b| serde_json::from_str::<BatchCreated>(&b).map_err(|e| e.to_string()));
            let _ = tx.send(UiEvent::BatchCreated(r));
        });
    }

    /// 轮询批量任务进度,全部结束(完成/失败)后停止。
    fn start_batch_poll(&self, batch_id: String) {
        let tx = self.tx.clone();
        let http = self.http.clone();
        thread::spawn(move || loop {
            thread::sleep(Duration::from_millis(2500));
            match http.get_json(&format!("/api/batches/{batch_id}")) {
                Ok(b) => {
                    if let Ok(st) = serde_json::from_str::<BatchStatus>(&b) {
                        let finished = st
                            .jobs
                            .iter()
                            .all(|j| j.status == "done" || j.status == "error");
                        let _ = tx.send(UiEvent::BatchPoll(st));
                        if finished {
                            break;
                        }
                    }
                }
                Err(_) => {}
            }
        });
    }

    /// 对上一次链接重新跑完整转录 + AI 清洗（用户对结果不满意时）。
    fn start_reparse(&mut self) {
        let url = self.last_url.trim().to_string();
        self.submit_url(url);
    }

    /// 只重新 AI 清洗总结：复用已转录文本（跳过下载/转录），用当前设置重新生成结果。
    fn start_reclean(&mut self) {
        let job_id = self.last_job_id.trim().to_string();
        if job_id.is_empty() {
            return;
        }
        self.stage = ParseStage::Running {
            job_id: job_id.clone(),
            progress: 0.0,
            msg: "重新解析总结中…".into(),
            partial: None,
        };
        let tx = self.tx.clone();
        let http = self.http.clone();
        let cfg = self.fresh_config();
        thread::spawn(move || {
            let mut obj = serde_json::Map::new();
            if !cfg.api_key.is_empty() {
                obj.insert("api_key".into(), cfg.api_key.into());
            }
            if !cfg.base_url.is_empty() {
                obj.insert("base_url".into(), cfg.base_url.into());
            }
            if !cfg.api_model.is_empty() {
                obj.insert("api_model".into(), cfg.api_model.into());
            }
            if !cfg.style_prompt.is_empty() {
                obj.insert("style_prompt".into(), cfg.style_prompt.into());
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
            let payload = serde_json::Value::Object(obj);
            let r = http
                .post_json(&format!("/api/jobs/{job_id}/reclean"), &payload)
                .map(|_| job_id.clone());
            let _ = tx.send(UiEvent::JobCreated(r));
        });
    }

    fn start_upload(&mut self, path: PathBuf) {
        let name = path
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "本地视频".to_string());
        self.pending_source = name;
        self.pending_platform = "本地视频".to_string();
        self.stage = ParseStage::Submitting;
        let tx = self.tx.clone();
        let http = self.http.clone();
        let cfg = self.fresh_config();
        let p = path.to_string_lossy().to_string();
        thread::spawn(move || {
            let r = http
                .post_upload("/api/jobs/upload", &p, "zh", &cfg.api_key, &cfg.base_url, &cfg.api_model)
                .and_then(|b| {
                    let v: serde_json::Value = serde_json::from_str(&b).map_err(|e| e.to_string())?;
                    v["job_id"]
                        .as_str()
                        .map(|s| s.to_string())
                        .ok_or_else(|| "响应缺少 job_id".to_string())
                });
            let _ = tx.send(UiEvent::JobCreated(r));
        });
    }

    fn pick_local_file(&self) {
        let tx = self.tx.clone();
        thread::spawn(move || {
            let picked = rfd::FileDialog::new()
                .add_filter("视频", &["mp4", "mkv", "mov", "webm", "flv", "avi", "m4v", "ts", "wmv"])
                .pick_file();
            let _ = tx.send(UiEvent::UploadPicked(picked));
        });
    }

    fn start_job_poll(&self, job_id: String) {
        let tx = self.tx.clone();
        let http = self.http.clone();
        thread::spawn(move || loop {
            thread::sleep(Duration::from_millis(1500));
            match http.get_json(&format!("/api/jobs/{job_id}")) {
                Ok(b) => {
                    if let Ok(s) = serde_json::from_str::<JobStatus>(&b) {
                        let done = s.status == "done" || s.status == "error";
                        let _ = tx.send(UiEvent::JobPoll(s));
                        if done {
                            break;
                        }
                    }
                }
                Err(_) => {}
            }
        });
    }

    /// 一体化标题栏：☰ + 应用名 + 后端状态 + 最小化/最大化/关闭，整条可拖拽移动窗口。
    fn title_bar(&mut self, ui: &mut egui::Ui) {
        // 整条标题栏作为拖拽区（先注册；其上的按钮会优先吃掉点击，不触发拖拽）。
        let drag = ui.interact(
            ui.max_rect(),
            ui.id().with("title_drag"),
            egui::Sense::click_and_drag(),
        );
        if drag.drag_started() {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }

        ui.horizontal(|ui| {
            // 汉堡按钮：切换导航抽屉（绘制线稿汉堡，与应用图标同款）
            if theme::titlebar_burger_button(ui, "菜单") {
                self.nav_open = !self.nav_open;
            }
            ui.add_space(2.0);
            ui.label(
                egui::RichText::new("拾语")
                    .size(15.0)
                    .font(theme::bold_font_id())
                    .color(theme::text()),
            );

            // 后端状态：色点 + 短标签
            ui.add_space(6.0);
            let (color, label, tip): (egui::Color32, &str, String) = match &self.backend_status {
                BackendStatus::Starting => (theme::warning(), "启动中…", "后端启动中".into()),
                BackendStatus::Ready => (theme::success(), "就绪", "后端就绪".into()),
                BackendStatus::Failed(e) => (theme::danger(), "失败", format!("后端失败：{e}")),
            };
            let (dot_rect, dot_resp) =
                ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
            ui.painter().circle_filled(dot_rect.center(), 3.0, color);
            ui.label(egui::RichText::new(label).color(theme::muted()).size(12.0))
                .on_hover_text(tip);
            let _ = dot_resp;

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if theme::titlebar_button(ui, "×", "关闭", true) {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
                let maximized = ui.ctx().input(|i| i.viewport().maximized.unwrap_or(false));
                if theme::titlebar_button(
                    ui,
                    if maximized { "▢" } else { "□" },
                    if maximized { "还原" } else { "最大化" },
                    false,
                ) {
                    ui.ctx()
                        .send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
                }
                if theme::titlebar_button(ui, "−", "最小化", false) {
                    ui.ctx()
                        .send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                }
            });
        });
    }

    /// 汉堡导航抽屉：图标 + 选中高亮。切换视图后保持打开；
    /// 「设置」固定于抽屉左下角。
    fn nav_drawer(&mut self, ui: &mut egui::Ui) {
        ui.add_space(2.0);
        ui.horizontal(|ui| {
            // 汉堡徽标头像（与应用图标同款）
            let (av, _) = ui.allocate_exact_size(egui::vec2(34.0, 34.0), egui::Sense::hover());
            ui.painter().circle_filled(av.center(), 17.0, theme::accent_soft_active());
            theme::paint_burger(ui.painter(), av.shrink(7.0), theme::accent());
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new("拾语")
                    .size(16.0)
                    .font(theme::bold_font_id())
                    .color(theme::text()),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add(egui::Button::new("×").frame(false))
                    .on_hover_text("收起菜单")
                    .clicked()
                {
                    self.nav_open = false;
                }
            });
        });
        ui.add_space(6.0);
        ui.separator();
        ui.add_space(6.0);

        // 顶部：解析 / 文库 / 发布
        ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
            for (v, kind, label) in [
                (View::Parse, NavKind::Parse, "解析"),
                (View::Library, NavKind::Library, "文库"),
                (View::Workbench, NavKind::Library, "工作台"),
                (View::Publish, NavKind::Publish, "发布"),
            ] {
                if nav_item(ui, kind, label, self.view == v).clicked() {
                    self.view = v;
                }
            }
        });

        // 底部：设置固定于左下角
        ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
            if nav_item(ui, NavKind::Settings, "设置", self.view == View::Settings).clicked() {
                self.view = View::Settings;
            }
        });
    }

    fn main_panel(&mut self, ui: &mut egui::Ui) {
        self.toast_inline(ui);
        // 离开设置页即丢弃未保存的暂存副本，重新进入时从 config 重新快照。
        if self.view != View::Settings {
            self.staged_config = None;
        }
        match self.view {
            View::Parse => self.parse_view(ui),
            View::Library => self.library_view(ui),
            View::Workbench => self.workbench_view(ui),
            View::Publish => self.publish_view(ui),
            View::Settings => self.settings_view(ui),
        }
    }

    /// 工作台（v0.6）视图：委托给自包含的 workbench 模块。
    fn workbench_view(&mut self, ui: &mut egui::Ui) {
        self.wb.show(ui);
        // 左栏「设置 / AI 设置」按钮 → 切到设置视图
        if self.wb.take_open_settings() {
            self.view = View::Settings;
        }
    }

    fn parse_view(&mut self, ui: &mut egui::Ui) {
        ui.add_space(2.0);
        ui.label(egui::RichText::new("解析视频").size(22.0).strong());
        ui.label(egui::RichText::new("粘贴 B 站或抖音链接，或直接上传本地视频。").color(theme::muted()));
        ui.add_space(12.0);

        let ready = self.backend_status == BackendStatus::Ready;
        let stage = self.stage.clone();
        let editable = matches!(
            stage,
            ParseStage::Idle | ParseStage::Resolved(_) | ParseStage::Error(_) | ParseStage::Done { .. }
        );

        let mut resolve_clicked = false;
        let mut upload_clicked = false;
        ui.horizontal(|ui| {
            let edit_w = (ui.available_width() - 230.0).max(160.0);
            ui.add_enabled(
                editable && ready,
                egui::TextEdit::singleline(&mut self.url_input)
                    .id(egui::Id::new("url_input"))
                    .hint_text("https://www.bilibili.com/video/BV…")
                    .desired_width(edit_w),
            );
            resolve_clicked = if editable && ready && !self.url_input.trim().is_empty() {
                theme::primary_button(ui, "解析")
            } else {
                ui.add_enabled(false, egui::Button::new("解析")).clicked()
            };
            upload_clicked = ui
                .add_enabled(editable && ready, egui::Button::new("上传本地视频"))
                .clicked();
        });

        if resolve_clicked {
            self.start_resolve();
        }
        if upload_clicked {
            self.pick_local_file();
        }

        ui.add_space(10.0);

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                match stage {
                    ParseStage::Idle => {
                        empty_state_burger(ui, "输入链接后点击「解析」，或上传本地视频开始");
                    }
                    ParseStage::Resolving => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("解析中…");
                        });
                    }
                    ParseStage::Resolved(r) => self.render_card(ui, &r, ready),
                    ParseStage::Submitting => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("提交中…");
                        });
                    }
                    ParseStage::Running { progress, msg, partial, .. } => {
                        theme::card().show(ui, |ui| {
                            ui.label(msg);
                            ui.add_space(8.0);
                            ui.add(
                                egui::ProgressBar::new(progress)
                                    .show_percentage()
                                    .fill(theme::accent()),
                            );
                        });
                        if let Some(p) = partial {
                            let p = p.trim();
                            if !p.is_empty() {
                                ui.add_space(8.0);
                                theme::card().show(ui, |ui| {
                                    theme::section_title(ui, "实时字幕");
                                    ui.add_space(4.0);
                                    egui::ScrollArea::vertical()
                                        .stick_to_bottom(true)
                                        .max_height(180.0)
                                        .show(ui, |ui| {
                                            ui.set_width(ui.available_width());
                                            for line in p.lines() {
                                                let line = line.trim();
                                                if !line.is_empty() {
                                                    ui.label(line);
                                                }
                                            }
                                        });
                                });
                            }
                        }
                    }
                    ParseStage::Batch { title, jobs, .. } => {
                        self.render_batch(ui, &title, &jobs);
                    }
                    ParseStage::Done { title, markdown, structured, frames, srt } => {
                        self.render_result(ui, &title, &markdown, &structured, &frames, &frames);
                        ui.add_space(10.0);
                        let fs = FrameSource::Urls(frames.clone());
                        self.render_actions(ui, &title, &markdown, &srt, &structured, &fs, &self.pending_source.clone());
                        ui.add_space(8.0);
                        self.render_reparse_actions(ui);
                    }
                    ParseStage::Error(e) => {
                        ui.colored_label(theme::danger(), format!("错误：{e}"));
                    }
                }
            });
    }

    /// 解析后的视频信息卡片（含封面缩略图）。
    fn render_card(&mut self, ui: &mut egui::Ui, r: &ResolveResult, ready: bool) {
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                if !r.pic.is_empty() {
                    let thumb_w = 168.0;
                    ui.vertical(|ui| {
                        ui.set_width(thumb_w);
                        self.request_image(&r.pic, &r.pic);
                        self.show_texture(ui, &r.pic, thumb_w);
                    });
                    ui.add_space(12.0);
                }
                ui.vertical(|ui| {
                    ui.label(egui::RichText::new(&r.title).size(16.0).strong());
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        if !r.owner.is_empty() {
                            ui.label(
                                egui::RichText::new(format!("UP主 {}", r.owner)).color(theme::muted()),
                            );
                        }
                        ui.label(
                            egui::RichText::new(format!("时长 {}", fmt_duration(r.duration)))
                                .color(theme::muted()),
                        );
                        if !r.platform.is_empty() {
                            theme::chip(ui, &r.platform);
                        }
                    });
                });
            });
            if !r.desc.is_empty() {
                ui.add_space(6.0);
                ui.collapsing("简介", |ui| {
                    ui.label(egui::RichText::new(&r.desc).color(theme::muted()));
                });
            }
            if r.pages.len() > 1 {
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(format!("分P（{} 集，默认全选）", r.pages.len())).strong(),
                    );
                    ui.add_space(8.0);
                    if ui.small_button("全选").clicked() {
                        for c in self.page_checked.iter_mut() {
                            *c = true;
                        }
                    }
                    if ui.small_button("全不选").clicked() {
                        for c in self.page_checked.iter_mut() {
                            *c = false;
                        }
                    }
                });
                ui.add_space(4.0);
                if self.page_checked.len() != r.pages.len() {
                    self.page_checked = vec![true; r.pages.len()];
                }
                for (i, p) in r.pages.iter().enumerate() {
                    let mut checked = self.page_checked.get(i).copied().unwrap_or(true);
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut checked, "");
                        ui.label(format!(
                            "P{}. {}（{}）",
                            p.index,
                            p.part,
                            fmt_duration(p.duration)
                        ));
                    });
                    if i < self.page_checked.len() {
                        self.page_checked[i] = checked;
                    }
                }
            } else if !r.pages.is_empty() {
                ui.collapsing(format!("分P（{} 集）", r.pages.len()), |ui| {
                    for p in &r.pages {
                        ui.label(format!("{}. {}（{}）", p.index, p.part, fmt_duration(p.duration)));
                    }
                });
            }
        });
        ui.add_space(10.0);
        let multi = r.pages.len() > 1;
        let sel: usize = self.page_checked.iter().filter(|c| **c).count();
        let submit_label = if multi { "只总结第 1P" } else { "提交转录" };
        let submit = if ready {
            theme::primary_button(ui, submit_label)
        } else {
            ui.add_enabled(false, egui::Button::new(submit_label)).clicked()
        };
        if submit {
            let url = self.url_input.trim().to_string();
            self.request_cost_confirm(url, String::new(), String::new(), Vec::new());
        }
        if multi {
            ui.add_space(6.0);
            let label = format!("一键分P总结（已选 {sel} 集）");
            let batch_clicked = if ready && sel > 0 {
                theme::primary_button(ui, &label)
            } else {
                ui.add_enabled(false, egui::Button::new(label)).clicked()
            };
            if batch_clicked {
                self.start_batch();
            }
        }
    }

    /// 分P批量排队总结视图:整体进度 + 每集状态。
    fn render_batch(&mut self, ui: &mut egui::Ui, title: &str, jobs: &[BatchJobItem]) {
        let done = jobs
            .iter()
            .filter(|j| j.status == "done" || j.status == "error")
            .count();
        let total = jobs.len().max(1);
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                egui::RichText::new(format!("📚 分P合集《{title}》"))
                    .size(16.0)
                    .strong(),
            );
            ui.label(
                egui::RichText::new(format!("排队总结中：{done}/{total} 集完成"))
                    .color(theme::muted()),
            );
            ui.add_space(8.0);
            ui.add(
                egui::ProgressBar::new(done as f32 / total as f32)
                    .show_percentage()
                    .fill(theme::accent()),
            );
        });
        ui.add_space(10.0);
        for j in jobs {
            theme::card().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let (chip, color) = match j.status.as_str() {
                        "done" => ("✅ 完成", theme::success()),
                        "error" => ("❌ 失败", theme::danger()),
                        "running" => ("⏳ 处理中", theme::accent()),
                        _ => ("🕓 排队中", theme::muted()),
                    };
                    ui.label(egui::RichText::new(chip).color(color).strong());
                    ui.label(
                        egui::RichText::new(format!("P{} {}", j.index, j.part)).strong(),
                    );
                });
                if j.status == "running" {
                    ui.add_space(6.0);
                    ui.label(egui::RichText::new(&j.msg).color(theme::muted()));
                    ui.add(
                        egui::ProgressBar::new(j.progress)
                            .show_percentage()
                            .fill(theme::accent()),
                    );
                } else if j.status == "error" {
                    ui.add_space(4.0);
                    ui.label(egui::RichText::new(&j.msg).color(theme::danger()));
                } else if j.status == "done" {
                    ui.add_space(4.0);
                    ui.label(
                        egui::RichText::new(format!("已存入文库 · {}", j.title))
                            .color(theme::muted()),
                    );
                }
            });
            ui.add_space(6.0);
        }
        if done == total {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("全部结束 ✅").color(theme::success()));
                ui.add_space(8.0);
                if ui.button("解析新链接").clicked() {
                    self.stage = ParseStage::Idle;
                }
            });
        }
    }

    /// 结构化结果渲染：hero / 要点 / 标签 / 时间轴 / 对比 / 总结 / 思维导图 / 关键帧 / 完整内容。
    /// `frames` 供关键帧时间轴用；`mm_frames` 供思维导图节点缩略图用（历史详情为本地路径）。
    #[allow(clippy::too_many_arguments)]
    fn render_result(
        &mut self,
        ui: &mut egui::Ui,
        title: &str,
        markdown: &str,
        s: &Structured,
        frames: &[String],
        mm_frames: &[String],
    ) {
        let is_structured = s.mode.as_deref() == Some("structured");

        // ===== 结果内搜索（高亮 + 上一个/下一个）=====
        let ql = self.result_search.trim().to_lowercase();
        let markdown_lines: Vec<&str> = markdown.lines().collect();
        let mut match_lines: Vec<usize> = Vec::new();
        if !ql.is_empty() {
            for (i, line) in markdown_lines.iter().enumerate() {
                if line.to_lowercase().contains(&ql) {
                    match_lines.push(i);
                }
            }
        }
        let total = match_lines.len();
        if self.result_match >= total && total > 0 {
            self.result_match = 0;
        }
        let mut next_match = false;
        let mut prev_match = false;
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.result_search)
                    .hint_text("在结果中搜索…")
                    .desired_width(220.0),
            );
            if !ql.is_empty() {
                let cur = if total == 0 { 0 } else { self.result_match + 1 };
                ui.label(egui::RichText::new(format!("{cur} / {total}")).color(theme::muted()));
                if ui.button("上一个").clicked() {
                    prev_match = true;
                }
                if ui.button("下一个").clicked() {
                    next_match = true;
                }
                if ui.button("清除").clicked() {
                    self.result_search.clear();
                    self.result_match = 0;
                }
            }
        });
        if total > 0 {
            if prev_match {
                self.result_match = (self.result_match + total - 1) % total;
            } else if next_match {
                self.result_match = (self.result_match + 1) % total;
            }
        }
        ui.add_space(8.0);

        // ===== 结果大纲目录（点击跳转）=====
        self.render_outline(ui, s, frames);

        // ===== Hero 大字区（结构化视图模式）=====
        if is_structured && (!s.one_liner.is_empty() || !s.title.is_empty() || !s.sentiment.is_empty())
        {
            theme::card().show(ui, |ui| {
                ui.set_width(ui.available_width());
                if !s.sentiment.is_empty() {
                    ui.label(
                        egui::RichText::new(format!("情感 · {}", s.sentiment))
                            .color(theme::muted())
                            .size(12.0),
                    );
                }
                if !s.one_liner.is_empty() {
                    ui.add_space(4.0);
                    ui.label(egui::RichText::new(&s.one_liner).size(20.0).strong());
                }
                if !s.title.is_empty() {
                    ui.add_space(4.0);
                    ui.label(egui::RichText::new(&s.title).color(theme::muted()));
                }
            });
            ui.add_space(10.0);
        }

        // ===== 位置介绍（默认模式 lead）=====
        if !is_structured && !s.position.is_empty() {
            ui.label(egui::RichText::new(&s.position).italics().color(theme::muted()));
            ui.add_space(8.0);
        }

        // ===== 画面分析标记（视觉模型参与了总结）=====
        if s.vision == Some(true) {
            ui.horizontal(|ui| {
                theme::chip(ui, "🖼 已结合关键帧画面分析");
            });
            ui.add_space(8.0);
        }

        // ===== 要点卡片（结构化 key_points / 默认 highlights）=====
        let points: Vec<&str> = if is_structured {
            s.key_points.iter().map(|x| x.as_str()).collect()
        } else {
            s.highlights.iter().map(|x| x.as_str()).collect()
        };
        if !points.is_empty() {
            self.section_card(ui, "points", "要点", |_s, ui| {
                for (i, p) in points.iter().enumerate() {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(format!("{:02}", i + 1))
                                .strong()
                                .color(theme::accent())
                                .monospace(),
                        );
                        ui.label(*p);
                    });
                }
            });
            ui.add_space(10.0);
        }

        // ===== 关键词标签云（结构化）=====
        if !s.keywords.is_empty() {
            ui.horizontal_wrapped(|ui| {
                for k in &s.keywords {
                    theme::chip(ui, k);
                }
            });
            ui.add_space(10.0);
        }

        // ===== 时间轴 =====
        if !s.timeline.is_empty() {
            self.section_card(ui, "timeline", "时间轴", |_s, ui| {
                for t in &s.timeline {
                    let body = if !t.event.is_empty() { &t.event } else { &t.title };
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(&t.time)
                                .strong()
                                .monospace()
                                .color(theme::accent()),
                        );
                        ui.label(body);
                    });
                }
            });
            ui.add_space(10.0);
        }

        // ===== 对比 =====
        if let Some(cmp) = &s.comparison {
            if !cmp.left_label.is_empty() {
                let head = if cmp.title.is_empty() { "对比" } else { cmp.title.as_str() };
                self.section_card(ui, "comparison", head, |_s, ui| {
                    ui.columns(2, |cols| {
                        cols[0].label(egui::RichText::new(&cmp.left_label).strong());
                        for p in &cmp.left_points {
                            cols[0].label(format!("• {p}"));
                        }
                        cols[1].label(egui::RichText::new(&cmp.right_label).strong());
                        for p in &cmp.right_points {
                            cols[1].label(format!("• {p}"));
                        }
                    });
                });
                ui.add_space(10.0);
            }
        }

        // ===== 总结 =====
        // 优先渲染详细总结（蒸馏后的结构化总结），缺省回退一句话总结。
        let summary = if !s.summary_md.is_empty() { s.summary_md.as_str() } else { s.summary.as_str() };
        if !summary.is_empty() {
            self.section_card(ui, "summary", "总结", |_s, ui| {
                if !s.summary_md.is_empty() && !s.summary.is_empty() && s.summary != s.summary_md {
                    ui.label(egui::RichText::new(&s.summary).strong().color(theme::accent()));
                    ui.add_space(6.0);
                }
                render_md_lines(ui, summary);
            });
            ui.add_space(10.0);
        }

        // ===== 精华速览（主题分节 + 要点/引述/时间点）=====
        if !s.essence.is_empty() {
            self.section_card(ui, "essence", "精华速览", |_s, ui| {
                for (i, sec) in s.essence.iter().enumerate() {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(format!("{}.", i + 1))
                                .strong()
                                .color(theme::accent())
                                .monospace(),
                        );
                        ui.label(egui::RichText::new(&sec.title).strong());
                    });
                    for p in &sec.points {
                        ui.horizontal_wrapped(|ui| {
                            ui.add_space(14.0);
                            ui.label(egui::RichText::new("·").color(theme::muted()));
                            ui.label(&p.title);
                            if !p.quote.is_empty() {
                                ui.label(
                                    egui::RichText::new(format!("：{}", p.quote))
                                        .color(theme::muted())
                                        .size(12.5),
                                );
                            }
                            if !p.time.is_empty() {
                                ui.label(
                                    egui::RichText::new(&p.time)
                                        .monospace()
                                        .color(theme::accent())
                                        .size(11.0),
                                );
                            }
                        });
                    }
                    ui.add_space(4.0);
                }
            });
            ui.add_space(10.0);
        }

        // ===== 深度问答 =====
        if !s.qa.is_empty() {
            self.section_card(ui, "qa", "深度问答", |_s, ui| {
                for item in &s.qa {
                    ui.horizontal(|ui| {
                        // Q 徽章
                        let (qr, _) = ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::hover());
                        ui.painter().circle_filled(qr.center(), 9.0, theme::accent());
                        ui.painter().text(
                            qr.center(),
                            egui::Align2::CENTER_CENTER,
                            "Q",
                            egui::FontId::proportional(10.5),
                            egui::Color32::WHITE,
                        );
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(&item.q).font(theme::bold_font_id()),
                            )
                            .wrap(),
                        );
                    });
                    ui.add_space(2.0);
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(format!("A：{}", item.a))
                                .color(theme::muted()),
                        )
                        .wrap(),
                    );
                    ui.add_space(6.0);
                }
            });
            ui.add_space(10.0);
        }

        // ===== 术语解释 + 受众 + 关键词 =====
        if !s.glossary.is_empty() || !s.audience.is_empty() || !s.keywords.is_empty() {
            self.section_card(ui, "extras", "术语与受众", |_s, ui| {
                for g in &s.glossary {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(egui::RichText::new(&g.term).strong().color(theme::accent()));
                        if !g.def.is_empty() {
                            ui.label(format!("：{}", g.def));
                        }
                    });
                }
                if !s.audience.is_empty() {
                    ui.add_space(4.0);
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(format!("适合人群：{}", s.audience.join("、")))
                                .color(theme::muted())
                                .size(12.5),
                        )
                        .wrap(),
                    );
                }
                if !s.keywords.is_empty() {
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        for k in &s.keywords {
                            theme::chip(ui, k);
                        }
                    });
                }
            });
            ui.add_space(10.0);
        }

        // ===== 思维导图（导图/大纲视图切换）=====
        self.section_card(ui, "mindmap", "思维导图", |app, ui| {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("视图").color(theme::muted()).size(12.0));
                if ui.selectable_label(app.mm_view_map, "导图").clicked() {
                    app.mm_view_map = true;
                }
                if ui.selectable_label(!app.mm_view_map, "大纲").clicked() {
                    app.mm_view_map = false;
                }
            });
            ui.add_space(4.0);
            if app.mm_view_map {
                app.render_mindmap(ui, title, s, mm_frames);
            } else {
                app.render_outline_view(ui, s);
            }
        });
        ui.add_space(10.0);

        // ===== 关键帧时间轴 =====
        self.render_frames(ui, frames, s);
        ui.add_space(10.0);

        // ===== 完整内容（Markdown，搜索时高亮并跳到当前匹配行）=====
        let searching = !ql.is_empty();
        egui::CollapsingHeader::new("完整内容（Markdown）")
            .default_open(searching)
            .show(ui, |ui| {
                let current_line = if searching && total > 0 {
                    match_lines[self.result_match]
                } else {
                    usize::MAX
                };
                for (i, line) in markdown_lines.iter().enumerate() {
                    let is_current = i == current_line;
                    // 渲染时插入 CJK 断行提示:英文词不拆行;搜索仍按原文行匹配
                    let wrapped = cjk_wrap_hints(line);
                    let resp = ui.add(
                        egui::Label::new(highlight_job(&wrapped, &ql, is_current)).wrap(),
                    );
                    if is_current {
                        resp.scroll_to_me(Some(egui::Align::Center));
                    }
                }
            });
    }

    /// 关键帧时间轴：横向滚动的缩略图 + 时间标签 + 画面说明。
    fn render_frames(&mut self, ui: &mut egui::Ui, frames: &[String], s: &Structured) {
        if frames.is_empty() {
            return;
        }
        let title_resp = ui.label(egui::RichText::new("关键帧时间轴").strong());
        if self.scroll_target.as_deref() == Some("frames") {
            title_resp.scroll_to_me(Some(egui::Align::TOP));
            self.scroll_target = None;
        }
        ui.add_space(4.0);
        egui::ScrollArea::horizontal().show(ui, |ui| {
            ui.horizontal(|ui| {
                for (i, fp) in frames.iter().enumerate() {
                    let url = self.frame_url(fp);
                    let thumb_w = 160.0;
                    ui.vertical(|ui| {
                        ui.set_width(thumb_w);
                        self.request_image(fp, &url);
                        self.show_texture(ui, fp, thumb_w);
                        let cap = match s.timeline.get(i) {
                            Some(t) if !t.time.is_empty() => t.time.clone(),
                            _ => format!("关键帧 {}", i + 1),
                        };
                        ui.weak(cap);
                        if let Some(t) = s.timeline.get(i) {
                            let body = if !t.title.is_empty() { &t.title } else { &t.event };
                            if !body.is_empty() {
                                ui.weak(body);
                            }
                            // 画面说明（视觉模型生成的图注）
                            let caption = t.caption.trim();
                            if !caption.is_empty() {
                                ui.label(
                                    egui::RichText::new(format!("📷 {caption}"))
                                        .color(theme::muted())
                                        .size(11.5),
                                );
                            }
                        }
                    });
                    ui.add_space(10.0);
                }
            });
        });
    }

    fn library_view(&mut self, ui: &mut egui::Ui) {
        ui.add_space(2.0);
        ui.label(egui::RichText::new("文库").size(22.0).strong());
        ui.add_space(4.0);
        ui.label(
            egui::RichText::new("搜索、筛选、导出与查看已转录的笔记。").color(theme::muted()),
        );
        ui.add_space(10.0);

        // 详情视图（点「查看」后进入）
        if let Some(id) = self.selected_history.clone() {
            ui.add_space(6.0);
            if ui.button("← 返回列表").clicked() {
                self.selected_history = None;
                self.detail = None;
            }
            ui.add_space(8.0);
            if self.detail.as_ref().map(|d| d.entry.id.as_str()) != Some(id.as_str()) {
                let root = self.history.root_dir().to_path_buf();
                self.detail = state::load_history_detail(&root, &id);
            }
            if let Some(d) = self.detail.clone() {
                self.render_history_detail(ui, &d);
            } else {
                ui.weak("记录缺失（目录可能已被删除）。");
            }
            return;
        }

        let all = self.history.entries().to_vec();
        if all.is_empty() {
            empty_state(ui, NavKind::Library, "暂无笔记。完成一次转录后会自动保存到这里。");
            return;
        }

        // 搜索 + 平台筛选
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.library_search)
                    .hint_text("搜索标题 / 来源 / 平台…")
                    .desired_width(280.0),
            );
            if !self.library_search.trim().is_empty() && ui.small_button("×").clicked() {
                self.library_search.clear();
            }
            egui::ComboBox::from_id_salt("library_filter")
                .selected_text(if self.library_filter.is_empty() {
                    "全部平台"
                } else {
                    self.library_filter.as_str()
                })
                .width(120.0)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.library_filter, String::new(), "全部平台");
                    for p in ["bilibili", "other", "本地视频", "旧数据"] {
                        ui.selectable_value(&mut self.library_filter, p.to_string(), p);
                    }
                });
        });

        // 过滤后的条目
        let q = self.library_search.trim().to_lowercase();
        let entries: Vec<HistoryEntry> = all
            .into_iter()
            .filter(|e| {
                let hit = q.is_empty()
                    || e.title.to_lowercase().contains(&q)
                    || e.source.to_lowercase().contains(&q)
                    || e.platform.to_lowercase().contains(&q);
                let ok_plat = self.library_filter.is_empty() || e.platform == self.library_filter;
                hit && ok_plat
            })
            .collect();

        ui.add_space(8.0);
        ui.label(
            egui::RichText::new(format!("共 {} 条记录", entries.len())).color(theme::muted()),
        );

        // 多选操作条：勾选若干条后出现，可全选/清空/批量删除（二次确认）。
        if !self.history_selected.is_empty() {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let n = self.history_selected.len();
                if ui.button("全选").clicked() {
                    self.history_selected = entries.iter().map(|e| e.id.clone()).collect();
                    self.confirm_delete = false;
                }
                if ui.button("清空选择").clicked() {
                    self.history_selected.clear();
                    self.confirm_delete = false;
                }
                let label = if self.confirm_delete {
                    format!("确认删除 {n} 条？")
                } else {
                    format!("删除选中（{n}）")
                };
                if ui
                    .add(egui::Button::new(egui::RichText::new(label).color(egui::Color32::WHITE)).fill(theme::danger()))
                    .clicked()
                {
                    if self.confirm_delete {
                        let ids: Vec<String> = self.history_selected.iter().cloned().collect();
                        for id in ids {
                            self.delete_history(&id);
                        }
                        self.history_selected.clear();
                        self.confirm_delete = false;
                        self.toast = Some((
                            format!("已删除 {n} 条笔记"),
                            Instant::now() + Duration::from_secs(4),
                        ));
                    } else {
                        self.confirm_delete = true;
                    }
                }
            });
        } else {
            self.confirm_delete = false;
        }
        ui.add_space(6.0);

        if entries.is_empty() {
            empty_state(ui, NavKind::Parse, "没有符合条件的记录。");
            return;
        }

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for e in entries {
                    theme::card().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            let mut checked = self.history_selected.contains(&e.id);
                            if ui.checkbox(&mut checked, "").changed() {
                                if checked {
                                    self.history_selected.insert(e.id.clone());
                                } else {
                                    self.history_selected.remove(&e.id);
                                }
                            }
                            ui.vertical(|ui| {
                                // 标题：搜索时高亮命中的子串（主色浅底），置顶加前缀。
                                if e.pinned {
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            egui::RichText::new("[置顶]").strong().color(theme::accent()),
                                        );
                                        if q.is_empty() {
                                            ui.label(egui::RichText::new(&e.title).strong());
                                        } else {
                                            ui.add(
                                                egui::Label::new(highlight_job(&e.title, &q, false))
                                                    .wrap(),
                                            );
                                        }
                                    });
                                } else if q.is_empty() {
                                    ui.label(egui::RichText::new(&e.title).strong());
                                } else {
                                    ui.add(
                                        egui::Label::new(highlight_job(&e.title, &q, false)).wrap(),
                                    );
                                }
                                ui.add_space(2.0);
                                if q.is_empty() {
                                    ui.label(
                                        egui::RichText::new(format!(
                                            "{} · {}",
                                            e.platform,
                                            fmt_ts(e.created_at as i64)
                                        ))
                                        .color(theme::muted())
                                        .size(12.5),
                                    );
                                } else {
                                    ui.add(
                                        egui::Label::new(highlight_job(
                                            &format!("{} · {}", e.platform, fmt_ts(e.created_at as i64)),
                                            &q,
                                            false,
                                        ))
                                        .wrap(),
                                    );
                                }
                                if !e.source.is_empty() {
                                    if q.is_empty() {
                                        ui.label(
                                            egui::RichText::new(&e.source)
                                                .color(theme::muted())
                                                .size(12.5),
                                        );
                                    } else {
                                        ui.add(
                                            egui::Label::new(highlight_job(&e.source, &q, false))
                                                .wrap(),
                                        );
                                    }
                                }
                            });
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.small_button("删除").clicked() {
                                    self.delete_history(&e.id);
                                    self.history_selected.remove(&e.id);
                                    self.confirm_delete = false;
                                }
                                if ui.small_button("查看").clicked() {
                                    self.selected_history = Some(e.id.clone());
                                    let root = self.history.root_dir().to_path_buf();
                                    self.detail = state::load_history_detail(&root, &e.id);
                                }
                                if ui.small_button("pdf").clicked() {
                                    self.export_history_pdf(&e.id, &e.title);
                                }
                                if ui.small_button("srt").clicked() {
                                    self.download_history_file(&e.id, &e.title, "srt");
                                }
                                if ui.small_button("md").clicked() {
                                    self.download_history_file(&e.id, &e.title, "md");
                                }
                                let pin_label = if e.pinned { "取消置顶" } else { "置顶" };
                                if ui.small_button(pin_label).clicked() {
                                    self.history.set_pin(&e.id, !e.pinned);
                                }
                            });
                        });
                    });
                    ui.add_space(8.0);
                }
            });
    }

    /// 历史详情：标题/来源 + 操作按钮 + 本地关键帧 + 结构化结果。
    fn render_history_detail(&mut self, ui: &mut egui::Ui, d: &HistoryDetail) {
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.label(egui::RichText::new(&d.entry.title).size(18.0).strong());
                ui.weak(format!("{} · {}", d.entry.platform, fmt_ts(d.entry.created_at as i64)));
                if !d.entry.source.is_empty() {
                    ui.weak(&d.entry.source);
                }
                ui.add_space(6.0);
                let fs = FrameSource::Local(d.frame_paths.clone());
                self.render_actions(ui, &d.entry.title, &d.markdown, &d.srt, &d.structured, &fs, &d.entry.source);
                ui.add_space(8.0);
                self.render_local_frames(ui, &d.frame_paths, &d.structured);
                ui.add_space(8.0);
                let mm_frames: Vec<String> = d
                    .frame_paths
                    .iter()
                    .map(|p| p.to_string_lossy().to_string())
                    .collect();
                self.render_result(ui, &d.entry.title, &d.markdown, &d.structured, &[], &mm_frames);
            });
    }

    /// 历史里的关键帧是本地文件，走本地加载而非后端 URL。
    fn render_local_frames(&mut self, ui: &mut egui::Ui, frame_paths: &[PathBuf], s: &Structured) {
        if frame_paths.is_empty() {
            return;
        }
        ui.label(egui::RichText::new("关键帧时间轴").strong());
        ui.add_space(4.0);
        egui::ScrollArea::horizontal().show(ui, |ui| {
            ui.horizontal(|ui| {
                for (i, p) in frame_paths.iter().enumerate() {
                    let key = p.to_string_lossy().to_string();
                    let thumb_w = 160.0;
                    ui.vertical(|ui| {
                        ui.set_width(thumb_w);
                        self.request_local_image(&key, p);
                        self.show_texture(ui, &key, thumb_w);
                        let cap = match s.timeline.get(i) {
                            Some(t) if !t.time.is_empty() => t.time.clone(),
                            _ => format!("关键帧 {}", i + 1),
                        };
                        ui.weak(cap);
                        if let Some(t) = s.timeline.get(i) {
                            let caption = t.caption.trim();
                            if !caption.is_empty() {
                                ui.label(
                                    egui::RichText::new(format!("📷 {caption}"))
                                        .color(theme::muted())
                                        .size(11.5),
                                );
                            }
                        }
                    });
                    ui.add_space(10.0);
                }
            });
        });
    }

    /// 发布设置：配置飞书发布方式（群机器人 webhook / lark-cli 文档）。
    fn publish_view(&mut self, ui: &mut egui::Ui) {
        ui.add_space(2.0);
        ui.label(egui::RichText::new("发布设置").size(22.0).strong());
        ui.add_space(4.0);
        ui.label(
            egui::RichText::new("把笔记发布到飞书等应用。改动在点击「保存发布设置」后写入磁盘。")
                .color(theme::muted()),
        );
        ui.add_space(12.0);

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                theme::card().show(ui, |ui| {
                    theme::section_title(ui, "飞书");
                    ui.add_space(6.0);

                    ui.label(egui::RichText::new("发布方式").color(theme::muted()));
                    ui.horizontal(|ui| {
                        ui.selectable_value(
                            &mut self.config.feishu_mode,
                            "webhook".to_string(),
                            "群机器人 Webhook（推荐）",
                        );
                        ui.selectable_value(
                            &mut self.config.feishu_mode,
                            "".to_string(),
                            "lark-cli 文档",
                        );
                    });
                    ui.add_space(8.0);

                    if self.config.feishu_mode == "webhook" {
                        ui.label(egui::RichText::new("Webhook 地址").color(theme::muted()));
                        ui.add(
                            egui::TextEdit::singleline(&mut self.config.feishu_webhook)
                                .hint_text("https://open.feishu.cn/open-apis/bot/v2/hook/…")
                                .desired_width(400.0),
                        );
                        ui.add_space(4.0);
                        ui.label(
                            egui::RichText::new(
                                "在飞书群「设置 → 群机器人 → 添加机器人 → 自定义机器人」里复制 Webhook 地址。",
                            )
                            .color(theme::muted())
                            .size(12.0),
                        );
                    } else {
                        ui.label(
                            egui::RichText::new(
                                "需先在终端登录一次：npm i -g @larksuite/cli && lark-cli auth，之后即可把笔记发布为飞书文档。",
                            )
                            .color(theme::muted())
                            .size(12.0),
                        );
                    }
                });

                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if theme::primary_button(ui, "保存发布设置") {
                        self.config.save();
                        self.toast = Some((
                            "发布设置已保存".to_string(),
                            Instant::now() + Duration::from_secs(4),
                        ));
                    }
                    if ui.button("测试发布").clicked() {
                        self.test_publish();
                    }
                });
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new("更多应用（如飞书文档、Notion、语雀）将在后续版本支持。")
                        .color(theme::muted())
                        .size(12.0),
                );
            });
    }

    fn settings_view(&mut self, ui: &mut egui::Ui) {
        // 暂存副本：编辑只改副本，点「保存设置」才写入 config 并整体生效。
        // 这样拖动字号/色板时不会每帧触发主题与缩放重刷，避免画面鬼畜。
        let mut staged = self
            .staged_config
            .clone()
            .unwrap_or_else(|| self.config.clone());

        ui.add_space(2.0);
        ui.label(egui::RichText::new("设置").size(22.0).strong());
        ui.add_space(4.0);
        ui.label(
            egui::RichText::new("AI 整理与外观配置。改动在点击「保存设置」后统一生效。")
                .color(theme::muted()),
        );
        ui.add_space(12.0);

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                theme::card().show(ui, |ui| {
                    egui::Grid::new("settings_grid")
                        .num_columns(2)
                        .spacing([12.0, 12.0])
                        .show(ui, |ui| {
                            ui.label("API Key");
                            ui.add(
                                egui::TextEdit::singleline(&mut staged.api_key)
                                    .password(true)
                                    .hint_text("sk-…")
                                    .desired_width(360.0),
                            );
                            ui.end_row();

                            ui.label("Base URL");
                            ui.add(
                                egui::TextEdit::singleline(&mut staged.base_url)
                                    .hint_text("https://api.openai.com/v1")
                                    .desired_width(360.0),
                            );
                            ui.end_row();

                            ui.label("模型");
                            ui.add(
                                egui::TextEdit::singleline(&mut staged.api_model)
                                    .hint_text("gpt-4o-mini")
                                    .desired_width(360.0),
                            );
                            ui.end_row();

                            ui.label("");
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(
                                        "提示：长视频建议用更强的模型（如 deepseek-v4-pro / gpt-4o / claude）获得更深入的总结。",
                                    )
                                    .color(theme::muted())
                                    .size(11.5),
                                )
                                .wrap(),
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
                                    1 => "开启（总结结合关键帧画面）",
                                    2 => "关闭",
                                    _ => "自动",
                                })
                                .width(250.0)
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(&mut vision_choice, 0usize, "自动");
                                    ui.selectable_value(&mut vision_choice, 1usize, "开启（总结结合关键帧画面）");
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
                                    .width(250.0)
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

                            ui.label("");
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(
                                        "画面理解走所配 API 的多模态模型：DeepSeek 官方自动用 deepseek-v4-flash-vision-exp 分析关键帧（文本总结仍用上方配置的模型）；其他 OpenAI 兼容接口自动探测图片能力，不支持则跳过图注。",
                                    )
                                    .color(theme::muted())
                                    .size(11.5),
                                )
                                .wrap(),
                            );
                            ui.end_row();

                            ui.label("风格提示词");
                            ui.add(
                                egui::TextEdit::multiline(&mut staged.style_prompt)
                                    .hint_text("例如：简洁、学术风、面向初学者")
                                    .desired_rows(3)
                                    .desired_width(360.0),
                            );
                            ui.end_row();
                        });
                });

                ui.add_space(12.0);
                // 总结风格预设：点选即填充风格提示词 + 对应 PDF 导出主题
                theme::card().show(ui, |ui| {
                    theme::section_title(ui, "总结风格");
                    ui.add_space(4.0);
                    ui.label(
                        egui::RichText::new("选择内置风格，或直接在上方「风格提示词」里自定义。")
                            .color(theme::muted()),
                    );
                    ui.add_space(8.0);
                    let selected_id = staged.style_preset.clone();
                    egui::Grid::new("style_grid")
                        .num_columns(2)
                        .spacing([12.0, 8.0])
                        .show(ui, |ui| {
                            for p in styles::STYLE_PRESETS {
                                let is_sel = selected_id.as_deref() == Some(p.id);
                                if style_card(ui, p, is_sel).clicked() {
                                    staged.style_preset = Some(p.id.to_string());
                                    staged.style_prompt = p.prompt.to_string();
                                }
                                ui.end_row();
                            }
                        });
                    if staged.style_preset.is_some() {
                        ui.add_space(6.0);
                        if ui.button("恢复默认（自定义提示词）").clicked() {
                            staged.style_preset = None;
                        }
                    }
                });

                ui.add_space(12.0);
                // 外观设置（全部暂存，保存后统一应用）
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
                    ui.label(egui::RichText::new("背景图片").color(theme::muted()));
                    ui.horizontal(|ui| {
                        if ui.button("选择图片…").clicked() {
                            self.pick_bg_image();
                        }
                        if staged.bg_image.is_some() && ui.button("清除图片").clicked() {
                            staged.bg_image = None;
                        }
                        if let Some(p) = &staged.bg_image {
                            ui.label(egui::RichText::new(p).color(theme::muted()).size(12.0));
                        }
                    });

                    ui.add_space(6.0);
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

                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if theme::primary_button(ui, "保存设置") {
                        self.config = staged.clone();
                        self.config.save();
                        self.staged_config = None;
                        // 应用自动清理副作用
                        let mut msg = "设置已保存".to_string();
                        if let Some(days) = self.config.auto_delete_days {
                            let n = self.history.prune_older_than(days);
                            if n > 0 {
                                msg = format!("设置已保存，并清理 {n} 条过期历史");
                            }
                        }
                        self.toast = Some((msg, Instant::now() + Duration::from_secs(4)));
                    }
                    if ui.button("清理缓存").clicked() {
                        self.cleanup_cache();
                    }
                });
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new("清理缓存会删除已完成任务产生的中间媒体文件（不影响历史笔记）。")
                        .color(theme::muted())
                        .size(12.0),
                );
            });

        // 未点保存则保留暂存，供下一帧继续编辑（尤其字号拖动）。
        self.staged_config = Some(staged);
    }

    /// 结果操作条（解析结果与历史详情共用）：复制全文/视频链接 + 下载 md/srt + 飞书发布。
    #[allow(clippy::too_many_arguments)]
    fn render_actions(
        &mut self,
        ui: &mut egui::Ui,
        title: &str,
        markdown: &str,
        srt: &str,
        structured: &Structured,
        frames: &FrameSource,
        source: &str,
    ) {
        ui.horizontal_wrapped(|ui| {
            if theme::primary_button(ui, "复制全文") {
                ui.ctx().copy_text(markdown.to_string());
                self.toast = Some((
                    "已复制全文到剪贴板".to_string(),
                    Instant::now() + Duration::from_secs(4),
                ));
            }
            if source.starts_with("http") {
                if ui.button("复制视频链接").clicked() {
                    ui.ctx().copy_text(source.to_string());
                    self.toast = Some((
                        "已复制视频链接".to_string(),
                        Instant::now() + Duration::from_secs(4),
                    ));
                }
            }
            if ui.button("下载 Markdown").clicked() {
                self.download_text(markdown, format!("{}.md", safe_stem(title)), "Markdown", &["md"]);
            }
            if ui.button("下载 SRT").clicked() {
                self.download_text(srt, format!("{}.srt", safe_stem(title)), "SRT 字幕", &["srt"]);
            }
            if ui.button("导出 PDF").clicked() {
                self.export_pdf(title, structured, frames.clone());
            }
            if ui.button("发布到飞书").clicked() {
                self.publish_feishu(markdown, title);
            }
        });
    }

    /// 导出卡片式 PDF：选择保存路径后收集关键帧字节，POST /api/pdf 并在后台写盘。
    /// 主题跟随当前选中的风格预设（styles.rs 的 theme_for_preset）。
    fn export_pdf(&self, title: &str, structured: &Structured, frames: FrameSource) {
        let theme = styles::theme_for_preset(self.config.style_preset.as_deref()).to_string();
        let structured_v = match serde_json::to_value(structured) {
            Ok(v) => v,
            Err(_) => serde_json::json!({}),
        };
        // 关键帧时间标签：解析结果取时间轴对应项，历史取「关键帧 N」。
        let timeline_times: Vec<String> = structured.timeline.iter().map(|t| t.time.clone()).collect();
        let timeline_caps: Vec<String> = structured.timeline.iter().map(|t| t.caption.clone()).collect();
        let default_name = format!("{}.pdf", safe_stem(title));
        let title = title.to_string();
        let tx = self.tx.clone();
        let http = self.http.clone();
        let base = self.http.base().to_string();
        thread::spawn(move || {
            let Some(path) = rfd::FileDialog::new()
                .set_file_name(&default_name)
                .add_filter("PDF 文档", &["pdf"])
                .save_file()
            else {
                return;
            };
            // 收集关键帧字节 → base64
            let mut frame_payloads = Vec::new();
            match &frames {
                FrameSource::Urls(urls) => {
                    for (i, fp) in urls.iter().enumerate() {
                        let url = if fp.starts_with("http") {
                            fp.clone()
                        } else {
                            format!("{base}{fp}")
                        };
                        if let Ok(bytes) = http.get_bytes(&url) {
                            let time = timeline_times.get(i).cloned().unwrap_or_else(|| format!("关键帧 {}", i + 1));
                            frame_payloads.push(serde_json::json!({
                                "time": time,
                                "caption": timeline_caps.get(i).cloned().unwrap_or_default(),
                                "data": base64::engine::general_purpose::STANDARD.encode(bytes),
                            }));
                        }
                    }
                }
                FrameSource::Local(paths) => {
                    for (i, p) in paths.iter().enumerate() {
                        if let Ok(bytes) = std::fs::read(p) {
                            frame_payloads.push(serde_json::json!({
                                "time": format!("关键帧 {}", i + 1),
                                "caption": timeline_caps.get(i).cloned().unwrap_or_default(),
                                "data": base64::engine::general_purpose::STANDARD.encode(bytes),
                            }));
                        }
                    }
                }
            }
            let payload = serde_json::json!({
                "title": title,
                "structured": structured_v,
                "theme": theme,
                "frames": frame_payloads,
            });
            let msg = match http
                .post_json_bytes("/api/pdf", &payload)
                .and_then(|bytes| std::fs::write(&path, bytes).map_err(|e| e.to_string()))
            {
                Ok(_) => format!("已保存到 {}", path.display()),
                Err(e) => format!("PDF 导出失败：{e}"),
            };
            let _ = tx.send(UiEvent::Toast(msg));
        });
    }

    /// 重新解析操作条（仅解析视图的 Done 状态显示）：重新转录 / 重新解析总结。
    fn render_reparse_actions(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let can_reparse = !self.last_url.trim().is_empty();
            if ui
                .add_enabled(can_reparse, egui::Button::new("重新转录"))
                .on_hover_text(if can_reparse {
                    "用同一链接重新下载、转录并 AI 清洗"
                } else {
                    "仅对链接解析的任务可用（本地视频请重新上传）"
                })
                .clicked()
            {
                self.start_reparse();
            }
            let can_reclean = !self.last_job_id.trim().is_empty();
            if ui
                .add_enabled(can_reclean, egui::Button::new("重新解析总结"))
                .on_hover_text(if can_reclean {
                    "跳过下载/转录，只重新 AI 清洗（改设置后重试）"
                } else {
                    "仅对本次会话刚解析的任务可用"
                })
                .clicked()
            {
                self.start_reclean();
            }
        });
    }

    /// 用系统保存对话框导出文本（在后台线程写盘，避免阻塞 UI）。
    fn download_text(&self, content: &str, default_name: String, filter_name: &'static str, exts: &'static [&'static str]) {
        let bytes = content.as_bytes().to_vec();
        let tx = self.tx.clone();
        thread::spawn(move || {
            if let Some(path) = rfd::FileDialog::new()
                .set_file_name(&default_name)
                .add_filter(filter_name, exts)
                .save_file()
            {
                match std::fs::write(&path, &bytes) {
                    Ok(_) => {
                        let _ = tx.send(UiEvent::Toast(format!("已保存到 {}", path.display())));
                    }
                    Err(e) => {
                        let _ = tx.send(UiEvent::Toast(format!("保存失败：{e}")));
                    }
                }
            }
        });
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

    /// 从历史目录读结构化结果再导出 PDF（历史任务不依赖后端内存态）。
    fn export_history_pdf(&self, id: &str, title: &str) {
        let root = self.history.root_dir().to_path_buf();
        let detail = state::load_history_detail(&root, id);
        let (structured, frames) = match detail {
            Some(d) => (d.structured, FrameSource::Local(d.frame_paths)),
            None => (Structured::default(), FrameSource::Local(Vec::new())),
        };
        self.export_pdf(title, &structured, frames);
    }

    /// 清理缓存：删除后端 workspace 里已完成/失败任务的中间媒体文件。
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

    /// 调用后端无状态飞书发布接口，把 Markdown 文本推给 webhook 或 lark-cli。
    /// 结果弹「发布结果」对话框（可复制链接 / 浏览器打开），而不是一闪而过的 toast。
    fn publish_feishu(&mut self, markdown: &str, title: &str) {
        let mode = self.config.feishu_mode.clone();
        let webhook = self.config.feishu_webhook.clone();
        if mode == "webhook" && webhook.trim().is_empty() {
            self.publish_result = Some((
                false,
                "未配置飞书 Webhook。请到「发布」页选择群机器人 Webhook 并粘贴地址。".to_string(),
                None,
            ));
            return;
        }
        let payload = serde_json::json!({
            "markdown": markdown,
            "title": title,
            "mode": mode,
            "webhook": webhook,
        });
        let tx = self.tx.clone();
        let http = self.http.clone();
        thread::spawn(move || {
            let r = http
                .post_json("/api/feishu/publish", &payload)
                .and_then(|b| serde_json::from_str::<serde_json::Value>(&b).map_err(|e| e.to_string()));
            let (ok, msg, url) = match r {
                Ok(v) => {
                    if v.get("ok").and_then(|x| x.as_bool()).unwrap_or(false) {
                        match v.get("url").and_then(|u| u.as_str()) {
                            Some(url) if !url.is_empty() => {
                                (true, format!("已发布为飞书文档：\n{url}"), Some(url.to_string()))
                            }
                            _ => {
                                let chunks = v.get("chunks").and_then(|c| c.as_i64()).unwrap_or(0);
                                if chunks > 1 {
                                    (true, format!("已发布到飞书群（分 {chunks} 条消息）"), None)
                                } else {
                                    (true, "已发布到飞书群".to_string(), None)
                                }
                            }
                        }
                    } else {
                        (
                            false,
                            format!(
                                "飞书发布失败：{}",
                                v.get("error").and_then(|e| e.as_str()).unwrap_or("未知错误")
                            ),
                            None,
                        )
                    }
                }
                Err(e) => (false, format!("飞书发布失败：{e}"), None),
            };
            let _ = tx.send(UiEvent::PublishResult(ok, msg, url));
        });
    }

    /// 发送一条短测试消息到当前配置的飞书通道，验证发布是否可用。
    fn test_publish(&self) {
        let mode = self.config.feishu_mode.clone();
        let webhook = self.config.feishu_webhook.clone();
        let payload = serde_json::json!({
            "markdown": "# 拾语发布测试\n\n这是一条测试消息，说明发布通道已连通。",
            "title": "拾语发布测试",
            "mode": mode,
            "webhook": webhook,
        });
        let tx = self.tx.clone();
        let http = self.http.clone();
        thread::spawn(move || {
            let r = http
                .post_json("/api/feishu/publish", &payload)
                .and_then(|b| serde_json::from_str::<serde_json::Value>(&b).map_err(|e| e.to_string()));
            let (ok, msg, url) = match r {
                Ok(v) if v.get("ok").and_then(|x| x.as_bool()).unwrap_or(false) => {
                    (true, "发布测试成功，请到飞书查看".to_string(), None)
                }
                Ok(v) => (
                    false,
                    format!(
                        "发布测试失败：{}",
                        v.get("error").and_then(|e| e.as_str()).unwrap_or("未知错误")
                    ),
                    None,
                ),
                Err(e) => (false, format!("发布测试失败：{e}"), None),
            };
            let _ = tx.send(UiEvent::PublishResult(ok, msg, url));
        });
    }

    /// AI 成本确认弹窗：显示「预计 ¥X(峰谷时段)」,确认后提交 / 取消留在解析页。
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
        egui::Window::new("cost_confirm")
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
                ui.set_min_width(380.0);
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("💰").size(24.0));
                    ui.label(egui::RichText::new("确认 AI 总结成本").strong().size(16.0));
                });
                ui.add_space(8.0);
                ui.label(format!(
                    "预计花费 **¥{:.2}**（{}）",
                    cny,
                    peak_text
                ));
                ui.label(
                    egui::RichText::new(format!(
                        "约 {} 个文本片段 · 输入约 {}k / 输出约 {}k token · {} 个任务",
                        n_blocks,
                        in_tok / 1000,
                        out_tok / 1000,
                        jobs,
                    ))
                    .size(12.0)
                    .color(theme::muted()),
                );
                ui.add_space(4.0);
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(
                            if peak {
                                "当前为高峰时段(9:00-12:00 / 14:00-18:00),价格为高峰价。"
                            } else {
                                "当前为空闲时段,享受半价。"
                            },
                        )
                        .size(11.5)
                        .color(theme::muted()),
                    )
                    .wrap(),
                );
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    if theme::primary_button(ui, "确认开始") {
                        confirmed = true;
                    }
                    if ui.button("取消").clicked() {
                        close = true;
                    }
                });
            });
        if confirmed {
            self.cost_confirm = None;
            self.run_cost_submit(cc);
        }
        if close {
            self.cost_confirm = None;
        }
    }

    /// 发布结果对话框：结果状态 + 链接复制 / 浏览器打开 / 关闭。
    fn publish_dialog(&mut self, ctx: &egui::Context) {
        let Some((ok, msg, url)) = self.publish_result.clone() else {
            return;
        };
        let mut close = false;
        let mut open_browser = false;
        let mut copied = false;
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
                ui.set_min_width(420.0);
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(if ok { "✅" } else { "⚠️" }).size(26.0));
                    ui.label(
                        egui::RichText::new(if ok { "发布成功" } else { "发布失败" })
                            .strong()
                            .size(16.0),
                    );
                });
                ui.add_space(8.0);
                ui.add(egui::Label::new(egui::RichText::new(&msg).size(13.0)).wrap());
                if let Some(u) = &url {
                    ui.add_space(6.0);
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(u).color(theme::accent()).size(12.5),
                        )
                        .wrap(),
                    );
                }
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    if url.is_some() && theme::primary_button(ui, "复制链接") {
                        if let Some(u) = &url {
                            ui.ctx().copy_text(u.clone());
                        }
                        copied = true;
                    }
                    if url.is_some() && ui.button("在浏览器打开").clicked() {
                        open_browser = true;
                    }
                    if ui.button("关闭").clicked() {
                        close = true;
                    }
                });
                if copied {
                    ui.add_space(4.0);
                    ui.label(egui::RichText::new("链接已复制到剪贴板").color(theme::success()).size(12.0));
                }
            });
        if open_browser {
            if let Some(u) = url.clone() {
                let _ = std::process::Command::new("explorer").arg(&u).spawn();
            }
        }
        if close {
            self.publish_result = None;
        }
    }

    /// 后台写历史目录（md/srt/structured/meta + 关键帧），完成后回传条目。
    fn save_history(
        &self,
        job_id: String,
        title: String,
        markdown: String,
        srt: String,
        structured: Structured,
        frames: Vec<String>,
        source: String,
        platform: String,
    ) {
        let tx = self.tx.clone();
        let http = self.http.clone();
        let base = self.http.base().to_string();
        let root = self.history.root_dir().to_path_buf();
        thread::spawn(move || {
            match state::write_history_job(
                &root, &job_id, &title, &markdown, &srt, &structured, &frames, &base, &http,
                &source, &platform,
            ) {
                Ok(entry) => {
                    let _ = tx.send(UiEvent::HistorySaved(entry));
                }
                Err(e) => {
                    let _ = tx.send(UiEvent::Toast(format!("保存历史失败：{e}")));
                }
            }
        });
    }

    fn delete_history(&mut self, id: &str) {
        self.history.remove(id);
        self.notes_dirty = true;
        if self.selected_history.as_deref() == Some(id) {
            self.selected_history = None;
            self.detail = None;
        }
        if self.active_note.as_ref().map(|d| d.entry.id.clone()) == Some(id.to_string()) {
            self.close_detail();
        }
    }

    /// 关闭应用级工作台详情面板（删除笔记时同步；本方法仅为既有引用补全）。
    fn close_detail(&mut self) {
        self.detail_slide_open = false;
        self.active_note = None;
        self.series_overview = None;
        self.active_page = 0;
        self.seek_sec = 0.0;
    }

    /// 请求加载一张本地图片（异步，去重）。
    fn request_local_image(&mut self, key: &str, path: &Path) {
        if self.textures.contains_key(key) || self.img_requested.contains(key) || self.img_failed.contains(key) {
            return;
        }
        self.img_requested.insert(key.to_string());
        let key2 = key.to_string();
        let path2 = path.to_path_buf();
        let tx = self.img_tx.clone();
        thread::spawn(move || {
            let result = std::fs::read(&path2)
                .map_err(|e| e.to_string())
                .and_then(|b| crate::images::decode_image(&b));
            let _ = tx.send(ImageMsg::Loaded(key2, result));
        });
    }

    /// 帧图统一入口：后端相对路径/绝对 URL 走 HTTP，本地绝对路径走磁盘。
    fn request_frame_image(&mut self, key: &str, src: &str) {
        if src.starts_with("http") || src.starts_with('/') {
            self.request_image(key, &self.frame_url(src));
        } else {
            self.request_local_image(key, Path::new(src));
        }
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

    /// 键盘快捷键：Ctrl+1..3 切换视图，Ctrl+L 聚焦输入框，Ctrl+K 命令面板，Ctrl+Enter 开始解析。
    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        let (cmd, num1, num2, num3, num4, key_l, key_k, enter) = ctx.input(|i| {
            (
                i.modifiers.command,
                i.key_pressed(egui::Key::Num1),
                i.key_pressed(egui::Key::Num2),
                i.key_pressed(egui::Key::Num3),
                i.key_pressed(egui::Key::Num4),
                i.key_pressed(egui::Key::L),
                i.key_pressed(egui::Key::K),
                i.key_pressed(egui::Key::Enter),
            )
        });
        if cmd && num1 {
            self.view = View::Parse;
        } else if cmd && num2 {
            self.view = View::Library;
        } else if cmd && num3 {
            self.view = View::Settings;
        } else if cmd && num4 {
            self.view = View::Settings;
        }
        if cmd && key_l {
            self.view = View::Parse;
            ctx.memory_mut(|m| m.request_focus(egui::Id::new("url_input")));
        }
        if cmd && key_k {
            self.palette_open = !self.palette_open;
            self.palette_query.clear();
        }
        if cmd && enter && self.stage_editable() && self.backend_status == BackendStatus::Ready {
            self.start_resolve();
        }
    }

    /// 命令面板（Ctrl+K）：输入过滤命令，回车执行首条，Esc 关闭。
    fn command_palette(&mut self, ctx: &egui::Context) {
        let commands: [(&str, &str, PaletteAction); 4] = [
            ("解析视频", "Ctrl+1", PaletteAction::Parse),
            ("文库", "Ctrl+2", PaletteAction::Library),
            ("设置", "Ctrl+3", PaletteAction::Settings),
            ("收起/展开导航栏", "", PaletteAction::ToggleDrawer),
        ];

        let mut pending: Option<PaletteAction> = None;
        egui::Window::new("command_palette")
            .anchor(egui::Align2::CENTER_TOP, [0.0, 64.0])
            .collapsible(false)
            .resizable(false)
            .title_bar(false)
            .frame(theme::card().inner_margin(egui::Margin::same(12)))
            .show(ctx, |ui| {
                ui.set_min_width(360.0);
                ui.add(
                    egui::TextEdit::singleline(&mut self.palette_query)
                        .hint_text("输入命令…")
                        .desired_width(336.0),
                );
                ui.add_space(6.0);
                let q = self.palette_query.trim().to_lowercase();
                let filtered: Vec<&(&str, &str, PaletteAction)> = commands
                    .iter()
                    .filter(|(name, _, _)| q.is_empty() || name.to_lowercase().contains(&q))
                    .collect();
                if filtered.is_empty() {
                    ui.weak("无匹配命令");
                } else {
                    for (name, hint, action) in filtered {
                        let label = if hint.is_empty() {
                            (*name).to_string()
                        } else {
                            format!("{name} · {hint}")
                        };
                        if ui
                            .add_sized([ui.available_width(), 30.0], egui::Button::new(label))
                            .clicked()
                        {
                            pending = Some(*action);
                        }
                    }
                }
            });

        // Esc 关闭；回车执行过滤后的首条（若尚未通过点击选中）。
        // 仅响应「纯回车」：Ctrl+Enter 交给 handle_shortcuts 触发解析，避免一次按键双重副作用。
        let (esc, enter) = ctx.input(|i| {
            (
                i.key_pressed(egui::Key::Escape),
                i.key_pressed(egui::Key::Enter) && !i.modifiers.command,
            )
        });
        if esc {
            self.palette_open = false;
            self.palette_query.clear();
            return;
        }
        if enter && pending.is_none() {
            let q = self.palette_query.trim().to_lowercase();
            if let Some((_, _, action)) = commands
                .iter()
                .find(|(name, _, _)| q.is_empty() || name.to_lowercase().contains(&q))
            {
                pending = Some(*action);
            }
        }

        if let Some(a) = pending {
            self.palette_open = false;
            self.palette_query.clear();
            match a {
                PaletteAction::Parse => self.view = View::Parse,
                PaletteAction::Library => self.view = View::Library,
                PaletteAction::Settings => self.view = View::Settings,
                PaletteAction::ToggleDrawer => self.nav_open = !self.nav_open,
            }
        }
    }

    /// 当前解析阶段是否允许发起新任务（空闲 / 已解析 / 出错 / 已完成）。
    /// 调试:SHIYU_SHOT 环境变量设置时,定时截帧保存(验证界面用);SHIYU_AUTOVIEW 打开
    /// 最新一条历史笔记,便于截图结果页。
    fn debug_auto(&mut self, ctx: &egui::Context) {
        if std::env::var("SHIYU_SHOT").is_err() {
            return;
        }
        let autoview = std::env::var("SHIYU_AUTOVIEW").ok();
        let workbench_autoview = autoview.as_deref() == Some("workbench");
        if autoview.is_some() && !self.debug_loaded && self.debug_start.elapsed().as_secs_f32() > 2.0 {
            self.debug_loaded = true;
            if workbench_autoview {
                self.view = View::Workbench;
            } else if let Some(first) = self.history.entries().first() {
                let id = first.id.clone();
                self.selected_history = Some(id.clone());
                self.detail = state::load_history_detail(self.history.root_dir(), &id);
                self.view = View::Library;
            }
        }
        let want = std::env::var("SHIYU_SHOT_COUNT")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(2);
        let target_t = 4.0 + 7.0 * self.shot_requested as f32;
        if self.shot_requested < want
            && self.debug_start.elapsed().as_secs_f32() > target_t
        {
            self.shot_requested += 1;
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
        }
        // Event::Screenshot 在发出命令后的下一帧才进入 input,而空闲界面默认不重绘,
        // 因此收齐前主动定时重绘,保证截图帧持续到来。
        if self.shot_saved < want {
            ctx.request_repaint_after(std::time::Duration::from_millis(300));
        }
    }

    /// 收集截帧事件并落盘。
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

    fn stage_editable(&self) -> bool {
        matches!(
            self.stage,
            ParseStage::Idle | ParseStage::Resolved(_) | ParseStage::Error(_) | ParseStage::Done { .. }
        )
    }

    /// 拖拽视频文件到窗口 → 直接上传转录。后端未就绪时暂存路径，就绪后自动上传。
    fn handle_dropped_files(&mut self, ctx: &egui::Context) {
        // 先处理上次因后端未就绪而暂存的文件。
        if let Some(p) = self.pending_drop.clone() {
            if self.backend_status == BackendStatus::Ready && self.stage_editable() {
                self.pending_drop = None;
                self.start_upload(p);
                return;
            }
        }
        let dropped = ctx.input_mut(|i| std::mem::take(&mut i.raw.dropped_files));
        let Some(path) = dropped.into_iter().find_map(|f| {
            let p = f.path();
            is_video_ext(p).then(|| p.to_path_buf())
        }) else {
            return;
        };
        if self.backend_status == BackendStatus::Ready && self.stage_editable() {
            self.start_upload(path);
        } else {
            self.pending_drop = Some(path);
        }
    }

    /// 绘制全窗口背景图（在面板之前绘制，中央面板半透明底透出它）。
    fn paint_background(&mut self, ui: &mut egui::Ui) {
        let Some(path) = &self.bg_image_path else {
            return;
        };
        let key = path.to_string_lossy().to_string();
        if let Some(tex) = self.textures.get(&key) {
            let rect = ui.max_rect();
            let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
            ui.painter().image(tex.id(), rect, uv, egui::Color32::WHITE);
        }
    }

    /// 同步背景图：config.bg_image 变化时发起异步解码，成功后注册纹理。
    fn sync_bg_image(&mut self) {
        let want = self.config.bg_image.clone();
        let have = self
            .bg_image_path
            .as_ref()
            .map(|p| p.to_string_lossy().to_string());
        if have == want {
            return;
        }
        self.bg_image_path = want.as_deref().map(PathBuf::from);
        let Some(path) = want else {
            return;
        };
        if self.textures.contains_key(&path) {
            return;
        }
        if self.img_requested.contains(&path) || self.img_failed.contains(&path) {
            return;
        }
        self.img_requested.insert(path.clone());
        let p = PathBuf::from(&path);
        let tx = self.img_tx.clone();
        thread::spawn(move || {
            let result = std::fs::read(&p)
                .map_err(|e| e.to_string())
                .and_then(|b| crate::images::decode_image(&b));
            let _ = tx.send(ImageMsg::Loaded(path.clone(), result));
        });
    }

    /// 弹出文件对话框选择背景图片（结果经 BgImagePicked 事件回传）。
    fn pick_bg_image(&self) {
        let tx = self.tx.clone();
        thread::spawn(move || {
            let picked = rfd::FileDialog::new()
                .add_filter("图片", &["png", "jpg", "jpeg", "webp"])
                .pick_file();
            let _ = tx.send(UiEvent::BgImagePicked(picked));
        });
    }

    /// 构建结果大纲条目（(锚点 key, 显示名)）。少于 2 段时不显示目录。
    fn outline_items(&self, s: &Structured, frames: &[String]) -> Vec<(&'static str, &'static str)> {
        let is_structured = s.mode.as_deref() == Some("structured");
        let points: Vec<&str> = if is_structured {
            s.key_points.iter().map(|x| x.as_str()).collect()
        } else {
            s.highlights.iter().map(|x| x.as_str()).collect()
        };
        let mut items: Vec<(&'static str, &'static str)> = Vec::new();
        if !points.is_empty() {
            items.push(("points", "要点"));
        }
        if !s.essence.is_empty() {
            items.push(("essence", "精华速览"));
        }
        if !s.qa.is_empty() {
            items.push(("qa", "深度问答"));
        }
        if !s.timeline.is_empty() {
            items.push(("timeline", "时间轴"));
        }
        if let Some(cmp) = &s.comparison {
            if !cmp.left_label.is_empty() {
                items.push(("comparison", "对比"));
            }
        }
        let summary = if is_structured { s.summary_md.as_str() } else { s.summary.as_str() };
        if !summary.is_empty() {
            items.push(("summary", "总结"));
        }
        items.push(("mindmap", "思维导图"));
        if !frames.is_empty() {
            items.push(("frames", "关键帧"));
        }
        items
    }

    /// 结果大纲目录：横向链接，点击后滚动到对应区块。
    fn render_outline(&mut self, ui: &mut egui::Ui, s: &Structured, frames: &[String]) {
        let items = self.outline_items(s, frames);
        if items.len() < 2 {
            return;
        }
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("目录").strong());
                ui.add_space(6.0);
                for (key, label) in items {
                    if ui.link(label).clicked() {
                        self.scroll_target = Some(key.to_string());
                    }
                    ui.add_space(4.0);
                }
            });
        });
        ui.add_space(10.0);
    }

    /// 区块卡片（方法版）：圆点标题 + 内容；被目录点击跳转时滚动到可视位置。
    fn section_card<R>(
        &mut self,
        ui: &mut egui::Ui,
        key: &str,
        title: &str,
        add: impl FnOnce(&mut Self, &mut egui::Ui) -> R,
    ) -> R {
        let inner = theme::card().show(ui, |ui| {
            theme::section_title(ui, title);
            ui.add_space(6.0);
            add(self, ui)
        });
        if self.scroll_target.as_deref() == Some(key) {
            inner.response.scroll_to_me(Some(egui::Align::TOP));
            self.scroll_target = None;
        }
        inner.inner
    }
}

impl eframe::App for VideoLensApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.drain_events();
        self.drain_images(ui.ctx());
        self.collect_screenshots(ui.ctx());
        self.debug_auto(ui.ctx());

        // 主题 + 缩放：检测到配置变化时应用（首帧 palette=None 必然应用一次）。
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
        self.sync_bg_image();

        // 键盘快捷键 + 拖拽上传
        self.handle_shortcuts(ui.ctx());
        self.handle_dropped_files(ui.ctx());

        // 后台任务进行中时主动请求重绘。egui 默认只在有输入事件（鼠标/键盘）时刷新，
        // 否则任务已完成但界面仍停留在进度条，要等用户动鼠标才更新。
        match self.stage {
            ParseStage::Resolving | ParseStage::Submitting => {
                ui.ctx().request_repaint_after(Duration::from_millis(200));
            }
            ParseStage::Running { .. } => {
                ui.ctx().request_repaint_after(Duration::from_millis(500));
            }
            _ => {}
        }

        // 背景图片（先画，标题栏/抽屉/中央面板的不透明底会盖在其上）
        self.paint_background(ui);

        egui::Panel::top("title_bar")
            .exact_size(42.0)
            .frame(
                egui::Frame::new()
                    .fill(theme::accent_soft_active())
                    .inner_margin(egui::Margin::symmetric(10, 0)),
            )
            .show(ui, |ui| self.title_bar(ui));

        // 工作台满窗视图：不渲染全局左侧导航。
        if self.nav_open && self.view != View::Workbench {
            egui::Panel::left("nav_drawer")
                .exact_size(196.0)
                .resizable(false)
                .frame(
                    egui::Frame::new()
                        .fill(theme::card_color())
                        .inner_margin(egui::Margin::symmetric(12, 8)),
                )
                .show(ui, |ui| self.nav_drawer(ui));
        }

        let frame = if self.view == View::Workbench {
            // 工作台自绘浅色底，去掉 central_frame 内边距，占满整个窗口。
            egui::Frame::new()
                .fill(crate::workbench::WB_BG)
                .inner_margin(egui::Margin::ZERO)
        } else {
            theme::central_frame()
        };
        egui::CentralPanel::default()
            .frame(frame)
            .show(ui, |ui| self.main_panel(ui));

        // 命令面板覆盖层（Ctrl+K）
        if self.palette_open {
            self.command_palette(ui.ctx());
        }

        // 发布结果对话框（覆盖层）
        if self.publish_result.is_some() {
            self.publish_dialog(ui.ctx());
        }

        // AI 成本确认弹窗（覆盖层,优先级更高）
        if self.cost_confirm.is_some() {
            self.cost_confirm_dialog(ui.ctx());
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

/// 导航项：自绘线稿图标 + 文字；选中态为主色左侧竖条 + 浅靛蓝底。
fn nav_item(ui: &mut egui::Ui, kind: NavKind, label: &str, selected: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), 34.0),
        egui::Sense::click(),
    );
    let bg = if selected {
        theme::accent_soft()
    } else if resp.hovered() {
        if theme::is_dark() {
            egui::Color32::from_rgb(0x26, 0x29, 0x36)
        } else {
            egui::Color32::from_rgb(0xF0, 0xF1, 0xF5)
        }
    } else {
        egui::Color32::TRANSPARENT
    };
    if bg != egui::Color32::TRANSPARENT {
        ui.painter().rect_filled(rect, egui::CornerRadius::same(8), bg);
    }
    if selected {
        let bar = egui::Rect::from_min_max(
            egui::pos2(rect.left() + 1.0, rect.top() + 7.0),
            egui::pos2(rect.left() + 4.0, rect.bottom() - 7.0),
        );
        ui.painter().rect_filled(bar, egui::CornerRadius::same(2), theme::accent());
    }
    let color = if selected { theme::accent() } else { theme::text() };
    paint_nav_icon(
        ui.painter(),
        egui::pos2(rect.left() + 20.0, rect.center().y),
        15.0,
        kind,
        color,
    );
    ui.painter().text(
        egui::pos2(rect.left() + 36.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        if selected {
            theme::bold_font_id()
        } else {
            egui::FontId::proportional(14.0)
        },
        color,
    );
    resp
}

/// 导航线稿图标：搜索 / 文库 / 上传 / 齿轮（center 为中心点，size 为图标框边长）。
fn paint_nav_icon(
    painter: &egui::Painter,
    center: egui::Pos2,
    size: f32,
    kind: NavKind,
    color: egui::Color32,
) {
    let c = center;
    let s = size / 15.0;
    let stroke = egui::Stroke::new(1.6 * s, color);
    let r = 7.5 * s;
    match kind {
        NavKind::Parse => {
            painter.circle_stroke(c + egui::vec2(-1.0 * s, -1.0 * s), r, stroke);
            painter.line_segment(
                [c + egui::vec2(5.0 * s, 5.0 * s), c + egui::vec2(11.5 * s, 11.5 * s)],
                stroke,
            );
        }
        NavKind::Library => {
            for (i, dy) in [-6.5f32, 0.0, 6.5].iter().enumerate() {
                let hw = if i == 1 { 6.5 } else { 5.0 };
                painter.line_segment(
                    [
                        egui::pos2(c.x - hw * s, c.y + *dy * s),
                        egui::pos2(c.x + hw * s, c.y + *dy * s),
                    ],
                    stroke,
                );
            }
        }
        NavKind::Publish => {
            painter.line_segment(
                [
                    egui::pos2(c.x - 6.0 * s, c.y + 7.0 * s),
                    egui::pos2(c.x + 6.0 * s, c.y + 7.0 * s),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x, c.y + 7.0 * s),
                    egui::pos2(c.x, c.y - 5.0 * s),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x, c.y - 5.0 * s),
                    egui::pos2(c.x - 4.0 * s, c.y - 1.0 * s),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x, c.y - 5.0 * s),
                    egui::pos2(c.x + 4.0 * s, c.y - 1.0 * s),
                ],
                stroke,
            );
        }
        NavKind::Settings => {
            painter.circle_stroke(c, 5.5 * s, stroke);
            for ang_deg in [0.0f32, 45.0, 90.0, 135.0] {
                let a = ang_deg.to_radians();
                let dir = egui::vec2(a.cos(), a.sin());
                painter.line_segment([c + dir * 5.5 * s, c + dir * 9.5 * s], stroke);
            }
        }
    }
}

/// 空状态：大线稿图标 + 弱文字提示，居中展示。
fn empty_state(ui: &mut egui::Ui, kind: NavKind, text: &str) {
    ui.add_space(48.0);
    ui.vertical_centered(|ui| {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(48.0, 48.0), egui::Sense::hover());
        paint_nav_icon(ui.painter(), rect.center(), 30.0, kind, theme::muted());
        ui.add_space(10.0);
        ui.label(egui::RichText::new(text).color(theme::muted()));
    });
}

/// 空状态（汉堡版）：解析页初始态。
fn empty_state_burger(ui: &mut egui::Ui, text: &str) {
    ui.add_space(40.0);
    ui.vertical_centered(|ui| {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(72.0, 72.0), egui::Sense::hover());
        theme::paint_burger(ui.painter(), rect, theme::muted());
        ui.add_space(12.0);
        ui.label(egui::RichText::new(text).color(theme::muted()));
    });
}

/// 风格预设卡片（设置页）：emoji + 名称 + 描述 + 预览样本，可点击选中。
fn style_card(ui: &mut egui::Ui, p: &styles::StylePreset, selected: bool) -> egui::Response {
    let fill = if selected { theme::accent_soft() } else { theme::card_color() };
    let stroke = if selected {
        egui::Stroke::new(1.5, theme::accent())
    } else {
        egui::Stroke::new(1.0, theme::border())
    };
    let inner = egui::Frame::new()
        .fill(fill)
        .stroke(stroke)
        .corner_radius(egui::CornerRadius::same(10))
        .inner_margin(egui::Margin::same(12))
        .show(ui, |ui| {
            ui.set_min_width(340.0);
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(p.emoji).size(20.0));
                ui.label(egui::RichText::new(p.name).strong());
                if selected {
                    ui.label(egui::RichText::new("✓").color(theme::accent()).strong());
                }
            });
            ui.add_space(2.0);
            ui.label(egui::RichText::new(p.desc).color(theme::muted()).size(12.0));
            ui.add_space(6.0);
            for line in p.sample.lines() {
                ui.label(
                    egui::RichText::new(line)
                        .color(theme::muted())
                        .size(12.5),
                );
            }
        });
    inner.response.interact(egui::Sense::click())
}

/// 行内 Markdown：**加粗** 与 `代码` → LayoutJob。
fn inline_md(text: &str, base_color: egui::Color32) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    let mut bold = false;
    let mut code = false;
    let mut last = 0usize;
    let bytes = text.as_bytes();
    let mut i = 0usize;
    let flush = |job: &mut egui::text::LayoutJob, seg: &str, bold: bool, code: bool| {
        if seg.is_empty() {
            return;
        }
        // egui 的 TextFormat 无字重字段：加粗用主题色、代码用等宽+浅底模拟。
        let (color, bg, font_id) = if code {
            (
                theme::accent(),
                theme::accent_soft(),
                egui::FontId::monospace(12.0),
            )
        } else if bold {
            (
                theme::accent(),
                egui::Color32::TRANSPARENT,
                egui::FontId::proportional(13.5),
            )
        } else {
            (
                base_color,
                egui::Color32::TRANSPARENT,
                egui::FontId::proportional(13.5),
            )
        };
        job.append(
            seg,
            0.0,
            egui::TextFormat {
                font_id,
                color,
                background: bg,
                italics: false,
                underline: egui::Stroke::NONE,
                strikethrough: egui::Stroke::NONE,
                valign: egui::Align::Center,
                ..Default::default()
            },
        );
    };
    while i < bytes.len() {
        let tok = if bytes[i..].starts_with(b"**") {
            Some((2usize, 0u8))
        } else if bytes[i..].starts_with(b"`") {
            Some((1usize, 1u8))
        } else {
            None
        };
        if let Some((len, kind)) = tok {
            if text.is_char_boundary(i) && text.is_char_boundary(i + len) {
                flush(&mut job, &text[last..i], bold, code);
                if kind == 0 {
                    bold = !bold;
                } else {
                    code = !code;
                }
                i += len;
                last = i;
                continue;
            }
        }
        let ch = text[i..].chars().next().expect("char");
        i += ch.len_utf8();
    }
    flush(&mut job, &text[last..], bold, code);
    job
}

/// 判断是否 CJK 字符（含中文/日文假名/全角）。
fn is_cjk_char(c: char) -> bool {
    matches!(c as u32,
        0x2E80..=0x9FFF | 0xF900..=0xFAFF | 0xFF00..=0xFFEF | 0x3000..=0x303F)
}

/// 在中英/数字边界插入零宽空格（U+200B）：egui 换行只发生在这些边界上，
/// 英文单词与术语（Agent Loop、Runtime）不会被拦腰拆成两行。
fn cjk_wrap_hints(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len() + text.len() / 8 + 8);
    for (i, &c) in chars.iter().enumerate() {
        if i > 0 {
            let prev = chars[i - 1];
            let prev_alnum = prev.is_ascii_alphanumeric();
            let cur_alnum = c.is_ascii_alphanumeric();
            if (is_cjk_char(prev) && cur_alnum) || (prev_alnum && is_cjk_char(c)) {
                out.push('\u{200B}');
            }
        }
        out.push(c);
    }
    out
}

/// 轻量 Markdown 行渲染（用于 summary_md）：标题、列表、表格、引用与行内加粗/代码。
fn render_md_lines(ui: &mut egui::Ui, md: &str) {
    let mut in_table = false;
    for line in md.lines() {
        // CJK 断行提示:英文单词不在词中间被拆行
        let wrapped = cjk_wrap_hints(line.trim());
        let t = wrapped.as_str();
        if t.is_empty() {
            in_table = false;
            continue;
        }
        // 表格行（|…|）：按单元格分列渲染；分隔行（---|---）跳过
        if t.starts_with('|') && t.ends_with('|') && t.len() > 2 {
            if t[1..t.len() - 1]
                .trim()
                .chars()
                .all(|c| c == '-' || c == ':' || c == '|' || c == ' ')
            {
                in_table = true;
                continue;
            }
            in_table = true;
            let cells: Vec<&str> = t
                .split('|')
                .map(|c| c.trim())
                .filter(|c| !c.is_empty())
                .collect();
            if !cells.is_empty() {
                ui.horizontal(|ui| {
                    for (i, c) in cells.iter().enumerate() {
                        if i > 0 {
                            ui.label(egui::RichText::new("│").color(theme::border()));
                        }
                        ui.label(
                            egui::RichText::new(*c).size(12.0).monospace(),
                        );
                    }
                });
            }
            continue;
        }
        in_table = false;
        if let Some(rest) = t.strip_prefix("### ") {
            ui.add_space(2.0);
            ui.label(
                egui::RichText::new(rest)
                    .font(theme::bold_font(13.5))
                    .color(theme::text()),
            );
        } else if let Some(rest) = t.strip_prefix("## ") {
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new(rest)
                    .font(theme::bold_font(15.0))
                    .color(theme::accent()),
            );
        } else if let Some(rest) = t.strip_prefix("# ") {
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new(rest)
                    .font(theme::bold_font(16.0))
                    .color(theme::accent()),
            );
        } else if let Some(rest) = t.strip_prefix("- ").or_else(|| t.strip_prefix("* ")) {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("•").color(theme::accent()));
                ui.add(egui::Label::new(inline_md(rest, theme::text())).wrap());
            });
        } else if let Some(rest) = t.strip_prefix("> ") {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("▎").color(theme::accent()));
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(rest).italics().color(theme::muted()).size(12.5),
                    )
                    .wrap(),
                );
            });
        } else if t.chars().next().map(|c| c.is_ascii_digit()).unwrap_or(false)
            && t.chars().nth(1) == Some('.')
        {
            ui.add(egui::Label::new(inline_md(t, theme::text())).wrap());
        } else {
            ui.add(egui::Label::new(inline_md(t, theme::text())).wrap());
        }
    }
    let _ = in_table;
}

/// 构造带高亮的文本 LayoutJob：query_lower（已小写）命中的子串加高亮背景。
/// `current` 为 true 时用主色实底白字（当前匹配），否则用主色浅底。
/// 注意：小写匹配假设查询/文本以中文+ASCII 为主（to_lowercase 字节长不变）。
fn highlight_job(text: &str, query_lower: &str, current: bool) -> egui::text::LayoutJob {
    let normal = egui::TextFormat {
        color: theme::text(),
        ..Default::default()
    };
    let mut job = egui::text::LayoutJob::default();
    if query_lower.is_empty() {
        job.append(text, 0.0, normal);
        return job;
    }
    let (bg, fg) = if current {
        (theme::accent(), egui::Color32::WHITE)
    } else {
        (theme::accent_soft(), theme::accent())
    };
    let lower = text.to_lowercase();
    let mut last = 0usize;
    let mut idx = 0usize;
    while let Some(rel) = lower[idx..].find(query_lower) {
        let start = idx + rel;
        let end = start + query_lower.len();
        // 大小写折叠极少会改变字节长（如 İ→i̇），此时字节索引不再对齐，放弃高亮以免越界。
        if !text.is_char_boundary(start) || !text.is_char_boundary(end) {
            break;
        }
        // 校验映射回原文后仍是同一匹配，否则跳过（宁可不高亮，也不高亮错字符）。
        if text[start..end].to_lowercase() != query_lower {
            idx = end;
            continue;
        }
        if start > last {
            job.append(&text[last..start], 0.0, normal.clone());
        }
        job.append(
            &text[start..end],
            0.0,
            egui::TextFormat {
                color: fg,
                background: bg,
                ..Default::default()
            },
        );
        last = end;
        idx = end;
    }
    if last < text.len() {
        job.append(&text[last..], 0.0, normal);
    }
    job
}

/// 节点类型 → 图标（知识类型 / 主题 / 兜底）。
fn node_icon(t: &str) -> &'static str {
    match t {
        "concept" => "🧠",
        "method" => "🛠",
        "step" => "➡",
        "data" => "📊",
        "conclusion" => "✅",
        "question" => "❓",
        "theme" => "📁",
        _ => "•",
    }
}

/// 思维导图渲染（图形化水平树，VideoLensApp 方法）。
/// 根节点居左；主题为一级分支、知识节点为叶子卡片；阶梯式连接线（一级主色）；
/// 主题带数量徽章；悬停节点在下方详情条显示说明/时间/关键帧缩略图；
/// 点击主题折叠/展开，点击带关键帧的叶子跳到关键帧时间轴。
impl VideoLensApp {
    fn render_mindmap(&mut self, ui: &mut egui::Ui, title: &str, s: &Structured, frames: &[String]) {
        let has_tree = !s.mindmap.children.is_empty();
        let has_legacy = !s.highlights.is_empty() || s.comparison.is_some() || !s.timeline.is_empty();
        if !has_tree && !has_legacy {
            ui.weak("（暂无结构化内容，配置 API Key 后可生成思维导图）");
            return;
        }
        if has_tree {
            let root = if s.mindmap.root.is_empty() {
                if title.is_empty() { "视频总结" } else { title }
            } else {
                s.mindmap.root.as_str()
            };
            self.render_mindmap_diagram(ui, root, s, frames);
            return;
        }
        // 旧数据回退：扁平展示
        let root = if title.is_empty() { "视频总结" } else { title };
        egui::CollapsingHeader::new(root)
            .default_open(true)
            .show(ui, |ui| {
                for h in &s.highlights {
                    ui.label(format!("▷ {h}"));
                }
                if let Some(cmp) = &s.comparison {
                    if !cmp.left_label.is_empty() {
                        let head = if cmp.title.is_empty() { "对比" } else { cmp.title.as_str() };
                        egui::CollapsingHeader::new(head).show(ui, |ui| {
                            ui.label(egui::RichText::new(&cmp.left_label).strong());
                            for p in &cmp.left_points {
                                ui.label(format!("  • {p}"));
                            }
                            ui.label(egui::RichText::new(&cmp.right_label).strong());
                            for p in &cmp.right_points {
                                ui.label(format!("  • {p}"));
                            }
                        });
                    }
                }
                for t in &s.timeline {
                    let body = if !t.title.is_empty() { &t.title } else { &t.event };
                    ui.label(format!("▷ {} {body}", t.time));
                }
            });
    }

    /// 节点稳定 key（折叠状态用）。
    fn mind_node_key(node: &MindNode) -> String {
        format!("{}|{}|{}", node.title, node.detail, node.time)
    }

    /// 图形化水平树导图：自绘节点卡片 + 阶梯连接线 + 悬停详情条。
    fn render_mindmap_diagram(
        &mut self,
        ui: &mut egui::Ui,
        root_label: &str,
        s: &Structured,
        frames: &[String],
    ) {
        const COL_W: f32 = 236.0;
        const GAP_X: f32 = 44.0;
        const NODE_H: f32 = 42.0;
        const LEAF_H: f32 = 34.0;
        const PAD_Y: f32 = 10.0;

        // 折叠快照（布局期只读）
        let collapsed = self.mm_collapsed.clone();

        // 预请求叶子关键帧缩略图（悬停详情条用）
        for c in &s.mindmap.children {
            for p in &c.children {
                if p.frame >= 0 && (p.frame as usize) < frames.len() {
                    let k = frames[p.frame as usize].clone();
                    self.request_frame_image(&k, &k);
                }
            }
        }

        let children_h: f32 = s
            .mindmap
            .children
            .iter()
            .map(|n| mm_subtree_height(n, &collapsed, NODE_H, LEAF_H, PAD_Y))
            .sum();
        let total_h = children_h + PAD_Y * 2.0 + NODE_H;
        let max_depth = mm_max_depth(&s.mindmap);
        let raw_total_w = COL_W + (max_depth + 1) as f32 * (COL_W + GAP_X) + 24.0;
        // 视口高度自适应:占窗口约 75%,上限 1400
        let vh = ui.ctx().input(|i| {
            i.viewport()
                .inner_rect
                .unwrap_or(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1100.0, 740.0),
                ))
                .height()
        });
        let view_h = (vh * 0.75).clamp(420.0, 1400.0);

        let mut entries: Vec<MmEntry> = Vec::new();
        egui::ScrollArea::both()
            .max_height(view_h)
            .show(ui, |ui| {
                // 按可用宽度自动缩放:整棵树立马可见,免横向滚动
                let avail_w = ui.available_width();
                let scale = ((avail_w - 24.0) / raw_total_w).clamp(0.5, 1.0);
                let col_w = COL_W * scale;
                let gap_x = GAP_X * scale;
                let scaled_total_w = col_w + (max_depth + 1) as f32 * (col_w + gap_x) + 24.0;
                let theme_font = egui::FontId::proportional((13.5 * scale).clamp(10.0, 13.5));
                let leaf_font = egui::FontId::proportional((12.5 * scale).clamp(9.5, 12.5));
                let root_font = egui::FontId::proportional((14.0 * scale).clamp(10.5, 14.0));
                let canvas = egui::vec2(scaled_total_w.max(avail_w), total_h.max(220.0));
                let (canvas_rect, _) = ui.allocate_exact_size(canvas, egui::Sense::hover());
                let orig = canvas_rect.min;
                let root_rect = egui::Rect::from_min_size(
                    orig + egui::vec2(10.0, (canvas.y - NODE_H) / 2.0),
                    egui::vec2(col_w, NODE_H),
                );
                let root_id = ui.id().with("mm_root");
                let _ = ui.interact(root_rect, root_id, egui::Sense::hover());

                let mut cy = orig.y + PAD_Y;
                for c in &s.mindmap.children {
                    cy += mm_collect(
                        ui,
                        &mut entries,
                        c,
                        &collapsed,
                        1,
                        orig.x + col_w + gap_x,
                        cy,
                        Some(egui::pos2(root_rect.right(), root_rect.center().y)),
                        col_w,
                        gap_x,
                        NODE_H,
                        LEAF_H,
                        PAD_Y,
                    );
                }

                // 点击动作（交互后、绘制前处理）
                let mut toggles: Vec<(String, bool)> = Vec::new();
                for e in &entries {
                    if e.clicked {
                        if e.theme {
                            toggles.push((e.key.clone(), collapsed.contains(&e.key)));
                        } else if e.node.frame >= 0 {
                            self.scroll_target = Some("frames".to_string());
                        }
                    }
                }
                for (k, was_collapsed) in toggles {
                    if was_collapsed {
                        self.mm_collapsed.remove(&k);
                    } else {
                        self.mm_collapsed.insert(k);
                    }
                }

                let painter = ui.painter();
                // 连接线（阶梯式；一级分支用主色）
                for e in &entries {
                    if let Some(pa) = e.parent_anchor {
                        let pb = egui::pos2(e.rect.left(), e.rect.center().y);
                        let mid_x = pa.x + (pb.x - pa.x) * 0.5;
                        let stroke = egui::Stroke::new(
                            if e.depth == 1 { 1.6 } else { 1.2 },
                            if e.depth == 1 { theme::accent() } else { theme::border() },
                        );
                        painter.line_segment([pa, egui::pos2(mid_x, pa.y)], stroke);
                        painter.line_segment([egui::pos2(mid_x, pa.y), egui::pos2(mid_x, pb.y)], stroke);
                        painter.line_segment([egui::pos2(mid_x, pb.y), pb], stroke);
                    }
                }
                // 节点卡片
                for e in &entries {
                    let fill = if e.theme { theme::accent_soft() } else { theme::card_color() };
                    let stroke = if e.hover {
                        egui::Stroke::new(1.5, theme::accent())
                    } else {
                        egui::Stroke::new(1.0, theme::border())
                    };
                    painter.rect_filled(e.rect, egui::CornerRadius::same(10), fill);
                    painter.rect_stroke(
                        e.rect,
                        egui::CornerRadius::same(10),
                        stroke,
                        egui::StrokeKind::Inside,
                    );
                    let label = if e.theme {
                        format!("📁 {}", e.node.title)
                    } else {
                        format!("{} {}", node_icon(&e.node.node_type), e.node.title)
                    };
                    let font = if e.theme { theme_font.clone() } else { leaf_font.clone() };
                    let (text, _) = mm_fit_text(ui.ctx(), &label, font.clone(), col_w - 34.0);
                    let color = if e.theme { theme::accent() } else { theme::text() };
                    painter.text(
                        egui::pos2(e.rect.left() + 12.0, e.rect.center().y),
                        egui::Align2::LEFT_CENTER,
                        text,
                        font,
                        color,
                    );
                    if e.theme {
                        let c = egui::pos2(e.rect.right() - 16.0, e.rect.center().y);
                        painter.circle_filled(c, 10.0, theme::accent());
                        painter.text(
                            c,
                            egui::Align2::CENTER_CENTER,
                            e.count.to_string(),
                            egui::FontId::proportional((11.0 * scale).clamp(9.0, 11.0)),
                            egui::Color32::WHITE,
                        );
                    } else if !e.node.time.is_empty() {
                        painter.text(
                            egui::pos2(e.rect.right() - 10.0, e.rect.center().y),
                            egui::Align2::RIGHT_CENTER,
                            &e.node.time,
                            egui::FontId::monospace((10.5 * scale).clamp(8.5, 10.5)),
                            theme::muted(),
                        );
                    }
                }
                // 根节点
                painter.rect_filled(root_rect, egui::CornerRadius::same(10), theme::accent());
                let (root_text, _) = mm_fit_text(
                    ui.ctx(),
                    root_label,
                    root_font.clone(),
                    col_w - 20.0,
                );
                painter.text(
                    egui::pos2(root_rect.left() + 10.0, root_rect.center().y),
                    egui::Align2::LEFT_CENTER,
                    root_text,
                    root_font,
                    egui::Color32::WHITE,
                );
            });

        // 悬停详情条（说明 / 时间 / 关键帧缩略图）
        if let Some(e) = entries.iter().find(|e| e.hover).cloned() {
            ui.add_space(6.0);
            let fill = if theme::is_dark() {
                egui::Color32::from_rgb(0x1F, 0x22, 0x2B)
            } else {
                egui::Color32::from_rgb(0xF3, 0xF4, 0xF8)
            };
            egui::Frame::new()
                .fill(fill)
                .corner_radius(egui::CornerRadius::same(8))
                .inner_margin(egui::Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        if e.node.frame >= 0 && (e.node.frame as usize) < frames.len() {
                            let k = frames[e.node.frame as usize].clone();
                            if let Some(tex) = self.textures.get(&k) {
                                let sz = tex.size_vec2();
                                let scale = (44.0 / sz.y).min(60.0 / sz.x).min(1.0);
                                let disp = sz * scale;
                                ui.add(
                                    egui::Image::from_texture(tex)
                                        .fit_to_exact_size(disp)
                                        .corner_radius(egui::CornerRadius::same(5)),
                                );
                            } else if !self.img_failed.contains(&k) {
                                ui.spinner();
                            }
                        }
                        ui.vertical(|ui| {
                            ui.label(egui::RichText::new(&e.node.title).strong());
                            if !e.node.detail.is_empty() {
                                ui.label(
                                    egui::RichText::new(&e.node.detail)
                                        .color(theme::muted())
                                        .size(12.5),
                                );
                            }
                            if !e.node.time.is_empty() {
                                ui.label(
                                    egui::RichText::new(&e.node.time)
                                        .monospace()
                                        .color(theme::accent())
                                        .size(11.5),
                                );
                            }
                        });
                    });
                });
        }
    }

    /// 数量徽章:圆底白字数字(主题节点要点数)。
    fn count_badge(&self, ui: &mut egui::Ui, n: usize) {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(22.0, 18.0), egui::Sense::hover());
        ui.painter().circle_filled(rect.center(), 9.0, theme::accent());
        ui.painter().text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            n.to_string(),
            egui::FontId::proportional(11.0),
            egui::Color32::WHITE,
        );
    }

    /// 文字大纲视图：导图树两级渲染（编号 + 主题 + 数量徽章 + 叶子要点/时间）。
    fn render_outline_view(&mut self, ui: &mut egui::Ui, s: &Structured) {
        if s.mindmap.children.is_empty() {
            ui.weak("（暂无结构化内容，配置 API Key 后可生成）");
            return;
        }
        let root = if s.mindmap.root.is_empty() {
            "视频总结".to_string()
        } else {
            s.mindmap.root.clone()
        };
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("🌳").size(15.0));
            ui.label(egui::RichText::new(&root).strong().size(15.0).color(theme::accent()));
        });
        ui.add_space(6.0);
        for (i, c) in s.mindmap.children.iter().enumerate() {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(format!("{}.", i + 1))
                        .strong()
                        .monospace()
                        .color(theme::accent()),
                );
                ui.label(egui::RichText::new(&c.title).strong());
                if !c.children.is_empty() {
                    self.count_badge(ui, c.children.len());
                }
            });
            for p in &c.children {
                ui.horizontal(|ui| {
                    ui.add_space(22.0);
                    ui.label(egui::RichText::new("·").color(theme::muted()));
                    ui.label(&p.title);
                    if !p.time.is_empty() {
                        ui.label(
                            egui::RichText::new(&p.time)
                                .monospace()
                                .color(theme::muted())
                                .size(11.0),
                        );
                    }
                });
            }
            ui.add_space(4.0);
        }
    }
}

/// 导图节点条目（交互收集后统一绘制）。
#[derive(Clone)]
struct MmEntry {
    key: String,
    rect: egui::Rect,
    theme: bool,
    hover: bool,
    clicked: bool,
    node: MindNode,
    depth: usize,
    count: usize,
    parent_anchor: Option<egui::Pos2>,
}

#[allow(clippy::too_many_arguments)]
fn mm_collect(
    ui: &mut egui::Ui,
    entries: &mut Vec<MmEntry>,
    node: &MindNode,
    collapsed: &HashSet<String>,
    depth: usize,
    x: f32,
    y: f32,
    parent_anchor: Option<egui::Pos2>,
    col_w: f32,
    gap_x: f32,
    node_h: f32,
    leaf_h: f32,
    pad_y: f32,
) -> f32 {
    let is_theme = !node.children.is_empty();
    let key = VideoLensApp::mind_node_key(node);
    let is_collapsed = is_theme && collapsed.contains(&key);
    let own_h = if is_theme { node_h } else { leaf_h };
    let rect = egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(col_w, own_h));
    let id = ui
        .id()
        .with("mm_node")
        .with(&node.title)
        .with(&node.detail)
        .with(x.to_bits())
        .with(y.to_bits());
    let resp = ui.interact(rect, id, egui::Sense::click());
    entries.push(MmEntry {
        key,
        rect,
        theme: is_theme,
        hover: resp.hovered(),
        clicked: resp.clicked(),
        node: node.clone(),
        depth,
        count: node.children.len(),
        parent_anchor,
    });
    let mut h = own_h + pad_y;
    if is_theme && !is_collapsed {
        let cx = x + col_w + gap_x;
        let anchor = Some(egui::pos2(rect.right(), rect.center().y));
        let mut cy = y + own_h + pad_y;
        for c in &node.children {
            cy += mm_collect(
                ui, entries, c, collapsed, depth + 1, cx, cy, anchor,
                col_w, gap_x, node_h, leaf_h, pad_y,
            );
        }
        h = cy - y;
    }
    h
}

fn mm_subtree_height(
    node: &MindNode,
    collapsed: &HashSet<String>,
    node_h: f32,
    leaf_h: f32,
    pad_y: f32,
) -> f32 {
    if node.children.is_empty() {
        leaf_h + pad_y
    } else if collapsed.contains(&VideoLensApp::mind_node_key(node)) {
        node_h + pad_y
    } else {
        node.children
            .iter()
            .map(|c| mm_subtree_height(c, collapsed, node_h, leaf_h, pad_y))
            .sum::<f32>()
            + pad_y
    }
}

fn mm_max_depth(mm: &crate::http::MindMap) -> usize {
    fn d(n: &MindNode) -> usize {
        if n.children.is_empty() {
            0
        } else {
            1 + n.children.iter().map(d).max().unwrap_or(0)
        }
    }
    mm.children.iter().map(d).max().unwrap_or(0) + 1
}

/// 文本按最大宽度截断(超宽尾部加 …)。
fn mm_fit_text(ctx: &egui::Context, text: &str, font: egui::FontId, max_w: f32) -> (String, f32) {
    let galley = ctx.fonts_mut(|f| f.layout_no_wrap(text.to_owned(), font.clone(), egui::Color32::WHITE));
    if galley.size().x <= max_w {
        return (text.to_owned(), galley.size().x);
    }
    let mut s = text.to_string();
    while !s.is_empty() {
        s.pop();
        let g = ctx.fonts_mut(|f| f.layout_no_wrap(format!("{s}…"), font.clone(), egui::Color32::WHITE));
        if g.size().x <= max_w {
            return (format!("{s}…"), g.size().x);
        }
    }
    (s, 0.0)
}

/// 轻量 Markdown 行渲染（用于 summary_md）：标题、列表、表格、引用与行内 **加粗** / `代码`。

/// 判断扩展名是否为受支持的视频文件（用于拖拽上传过滤）。
fn is_video_ext(p: &Path) -> bool {
    let ext = p
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        ext.as_str(),
        "mp4" | "mkv" | "mov" | "webm" | "flv" | "avi" | "m4v" | "ts" | "wmv"
    )
}

fn fmt_duration(secs: u64) -> String {
    let m = secs / 60;
    let s = secs % 60;
    if m > 0 {
        format!("{m}分{s}秒")
    } else {
        format!("{s}秒")
    }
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

/// unix 秒 → 本地时间字符串（YYYY-MM-DD HH:MM）。
fn fmt_ts(secs: i64) -> String {
    chrono::DateTime::from_timestamp(secs, 0)
        .map(|dt| dt.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_default()
}
