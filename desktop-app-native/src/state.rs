//! 历史持久化：每任务一目录 history/<job_id>/{meta,structured,result.md,result.srt,frames/}
//! + 轻量 index.json；启动时对账（index ↔ 磁盘目录），崩溃/手动删除都能恢复一致。
use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::http::{Http, Structured};

#[derive(Clone, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub id: String,
    pub title: String,
    pub source: String,   // 链接或本地文件名
    pub platform: String, // bilibili / other / 本地视频
    pub created_at: u64,  // unix 秒
    /// 置顶：排序时置顶条目排在最前（旧数据无此字段，缺省 false）。
    #[serde(default)]
    pub pinned: bool,
}

/// 打开一条历史记录后载入内存的完整内容。
#[allow(dead_code)]
#[derive(Clone)]
pub struct HistoryDetail {
    pub entry: HistoryEntry,
    pub markdown: String,
    pub srt: String,
    pub structured: Structured,
    pub frame_paths: Vec<PathBuf>,
}

pub struct HistoryStore {
    root: PathBuf,
    entries: Vec<HistoryEntry>,
    /// 墓碑：用户明确删除过的 id。对账/迁移都跳过，保证「删了就删了」。
    deleted: HashSet<String>,
}

/// 用户设置：AI 整理用的 API 配置 + 外观/历史自动清理。
/// 存 data_dir()/config.json。
#[derive(Clone, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)] pub api_key: String,
    #[serde(default)] pub base_url: String,
    #[serde(default)] pub api_model: String,
    #[serde(default)] pub style_prompt: String,
    /// 当前选中的内置风格预设 id（styles.rs），None 表示自定义/默认。
    #[serde(default)] pub style_preset: Option<String>,
    #[serde(default)] pub temperature: Option<f32>,
    #[serde(default)] pub max_tokens: Option<u32>,
    /// 关键帧画面分析：Some(true)=开 / Some(false)=关 / None=自动探测模型能力。
    #[serde(default)] pub vision: Option<bool>,
    /// 画面分析引擎：None 或 "api"=LLM 多模态（DeepSeek 原生视觉）。
    #[serde(default)] pub vision_provider: Option<String>,
    // 外观：主色/背景色/深色模式/背景图片/字号缩放
    #[serde(default)] pub accent: Option<String>,      // "#RRGGBB"
    #[serde(default)] pub bg_color: Option<String>,    // "#RRGGBB"
    #[serde(default)] pub dark_mode: bool,
    #[serde(default)] pub bg_image: Option<String>,    // 本地图片路径
    /// 背景视频（本地 mp4/webm/mov）路径；运行时由后端抽帧为循环帧序列。
    #[serde(default)] pub bg_video: Option<String>,
    /// 各卡片类型不透明度（0.4~1.0），配合背景实现毛玻璃质感。
    #[serde(default = "default_card_opacity")] pub card_opacity: f32,      // 卡片墙信息卡
    #[serde(default = "default_card_opacity")] pub workflow_opacity: f32,  // 左栏解析卡
    #[serde(default = "default_card_opacity")] pub detail_opacity: f32,    // 点开后详情信息卡
    #[serde(default = "default_card_opacity")] pub ai_opacity: f32,        // AI 助手卡
    #[serde(default = "default_card_opacity")] pub video_opacity: f32,     // 视频卡
    #[serde(default = "default_font_scale")] pub font_scale: f32,
    // 历史自动清理：Some(天数) 表示删除超过该天数的记录
    #[serde(default)] pub auto_delete_days: Option<u32>,
    // 飞书发布：mode="webhook" 走群机器人，否则走 lark-cli 文档
    #[serde(default)] pub feishu_mode: String,
    #[serde(default)] pub feishu_webhook: String,
}

fn default_font_scale() -> f32 {
    1.0
}

fn default_card_opacity() -> f32 {
    0.9
}

impl Default for Config {
    fn default() -> Self {
        Self {
            api_key: String::new(),
            base_url: String::new(),
            api_model: String::new(),
            style_prompt: String::new(),
            style_preset: None,
            temperature: None,
            max_tokens: None,
            vision: None,
            vision_provider: None,
            accent: None,
            bg_color: None,
            dark_mode: false,
            bg_image: None,
            bg_video: None,
            card_opacity: default_card_opacity(),
            workflow_opacity: default_card_opacity(),
            detail_opacity: default_card_opacity(),
            ai_opacity: default_card_opacity(),
            video_opacity: default_card_opacity(),
            font_scale: 1.0,
            auto_delete_days: None,
            feishu_mode: String::new(),
            feishu_webhook: String::new(),
        }
    }
}

impl Config {
    pub fn load() -> Self {
        let path = data_dir().join("config.json");
        std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        let _ = std::fs::create_dir_all(data_dir());
        if let Ok(txt) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(data_dir().join("config.json"), txt);
        }
    }
}

/// 用户数据根目录。
/// 本机（火绒/安全软件）会把「explorer 启动的进程」对 %LOCALAPPDATA% 的读写做文件隔离，
/// 导致双击启动时历史读空、且写不落盘；而 D:\ 不受影响。故优先放 D:\VideoLens 规避，
/// 无 D:\ 时退回 %LOCALAPPDATA%/VideoLens，也可用环境变量 VIDEOLENS_DATA_DIR 覆盖。
fn data_dir() -> PathBuf {
    if let Ok(p) = std::env::var("VIDEOLENS_DATA_DIR") {
        let p = p.trim();
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    if Path::new("D:\\").exists() {
        return PathBuf::from("D:\\VideoLens");
    }
    std::env::var("LOCALAPPDATA")
        .or_else(|_| std::env::var("APPDATA"))
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."))
        .join("VideoLens")
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn sort_desc(entries: &mut Vec<HistoryEntry>) {
    // 置顶条目排最前，组内按创建时间倒序（再按 id 稳定排序）。
    entries.sort_by(|a, b| {
        b.pinned
            .cmp(&a.pinned)
            .then_with(|| b.created_at.cmp(&a.created_at))
            .then_with(|| b.id.cmp(&a.id))
    });
}

/// 从文件名 stem 解析序号（frame_2 → 2），解析失败排到最后。
#[allow(dead_code)]
fn frame_index(p: &Path) -> u32 {
    p.file_stem()
        .and_then(|s| s.to_str())
        .and_then(|s| s.strip_prefix("frame_"))
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(u32::MAX)
}

impl HistoryStore {
    /// 载入历史索引并做对账：剔除磁盘已丢失的条目；补回磁盘有 meta.json 但索引缺失的条目。
    pub fn load() -> Self {
        let root = data_dir().join("history");
        let index = root.join("index.json");

        // 墓碑：用户删除过的 id，对账与迁移都据此跳过。
        let deleted: HashSet<String> = std::fs::read_to_string(root.join(".deleted.json"))
            .ok()
            .and_then(|t| serde_json::from_str::<Vec<String>>(&t).ok())
            .map(|v| v.into_iter().collect())
            .unwrap_or_default();

        // 读取 index.json，带重试（应对杀软/Defender 瞬时占用）。
        let mut entries: Vec<HistoryEntry> = Vec::new();
        for attempt in 0..3 {
            match std::fs::read_to_string(&index) {
                Ok(t) => {
                    if let Ok(v) = serde_json::from_str::<Vec<HistoryEntry>>(&t) {
                        entries = v;
                    }
                    break;
                }
                Err(_) => {
                    if attempt < 2 {
                        std::thread::sleep(std::time::Duration::from_millis(120));
                    }
                }
            }
        }

        let mut store = Self { root, entries, deleted };
        store.reconcile();
        store
    }

    /// 对账：剔除磁盘已丢失条目；补回磁盘有 meta.json 但索引缺失的条目，并回写 index.json。
    /// 可随时调用（刷新按钮 / 外部新写入后），无需重启应用。
    pub fn reconcile(&mut self) {
        // 对账 1：目录没了就剔除
        self.entries.retain(|e| self.root.join(&e.id).is_dir());

        // 对账 2：磁盘上有 meta.json 但索引缺失 → 补回（带重试）。
        let mut seen: HashSet<String> = self.entries.iter().map(|e| e.id.clone()).collect();
        let mut scan_errors = 0usize;
        for attempt in 0..3 {
            match std::fs::read_dir(&self.root) {
                Ok(rd) => {
                    for de in rd.flatten() {
                        if !de.path().is_dir() {
                            continue;
                        }
                        let id = de.file_name().to_string_lossy().to_string();
                        if seen.contains(&id) || self.deleted.contains(&id) {
                            continue;
                        }
                        let meta = de.path().join("meta.json");
                        match std::fs::read_to_string(&meta) {
                            Ok(txt) => match serde_json::from_str::<HistoryEntry>(&txt) {
                                Ok(e) => {
                                    seen.insert(id);
                                    self.entries.push(e);
                                }
                                Err(_) => scan_errors += 1,
                            },
                            // 没有 meta.json：正在删除/已删除的孤儿目录，静默跳过（不补回、不计错误）。
                            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                            Err(_) => scan_errors += 1,
                        }
                    }
                    break;
                }
                Err(_) => {
                    scan_errors += 1;
                    if attempt < 2 {
                        std::thread::sleep(std::time::Duration::from_millis(120));
                    }
                }
            }
        }

        // 墓碑兜底：即便 index.json 里还残留已删除 id，也强制剔除。
        self.entries.retain(|e| !self.deleted.contains(&e.id));

        sort_desc(&mut self.entries);

        // 关键修复：只有“干净扫描”（无任何瞬时读失败）时才回写 index.json，
        // 避免杀软/Defender 瞬时占用导致扫描不全时，把磁盘上完好的索引覆盖成空 []。
        if scan_errors == 0 {
            self.save_index();
        }
    }

    pub fn root_dir(&self) -> &Path {
        &self.root
    }

    pub fn entry_dir(&self, id: &str) -> PathBuf {
        self.root.join(id)
    }

    pub fn entries(&self) -> &[HistoryEntry] {
        &self.entries
    }

    pub fn insert(&mut self, entry: HistoryEntry) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.id == entry.id) {
            *e = entry;
        } else {
            self.entries.push(entry);
        }
        sort_desc(&mut self.entries);
        self.save_index();
    }

    pub fn remove(&mut self, id: &str) {
        self.entries.retain(|e| e.id != id);
        // 落墓碑：对账与迁移都跳过此 id，保证删除永久生效（即使目录删除失败）。
        self.deleted.insert(id.to_string());
        self.save_index();
        self.save_deleted();
        let dir = self.root.join(id);
        let meta = dir.join("meta.json");
        // 先反复删 meta.json（对账以它为准；即便目录残留，删掉它就不会被补回）。
        for attempt in 0..3 {
            if std::fs::remove_file(&meta).is_ok() {
                break;
            }
            if attempt < 2 {
                std::thread::sleep(std::time::Duration::from_millis(150));
            }
        }
        // 重试删除整目录（火绒/Defender 可能瞬时占用）。
        for attempt in 0..3 {
            match std::fs::remove_dir_all(&dir) {
                Ok(_) => break,
                Err(_) if attempt < 2 => std::thread::sleep(std::time::Duration::from_millis(150)),
                Err(_) => {}
            }
        }
    }

    /// 置顶 / 取消置顶一条记录，并落盘。
    #[allow(dead_code)]
    pub fn set_pin(&mut self, id: &str, pinned: bool) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.id == id) {
            e.pinned = pinned;
        }
        sort_desc(&mut self.entries);
        self.save_index();
    }

    /// 删除创建时间早于 `days` 天前的记录（含磁盘目录），返回删除条数。
    pub fn prune_older_than(&mut self, days: u32) -> usize {
        let cutoff = now_secs().saturating_sub(days as u64 * 86400);
        let stale: Vec<String> = self
            .entries
            .iter()
            .filter(|e| e.created_at < cutoff)
            .map(|e| e.id.clone())
            .collect();
        let n = stale.len();
        for id in stale {
            self.remove(&id);
        }
        n
    }

    fn save_index(&self) {
        let _ = std::fs::create_dir_all(&self.root);
        if let Ok(txt) = serde_json::to_string_pretty(&self.entries) {
            // 直接覆盖写 + 重试（应对杀软/Defender 瞬时占用）。
            // 注意：之前的 tmp+rename 原子写在本机 Windows 上 rename 会失败并遗留
            // index.json.tmp，故退回直接写。
            let dst = self.root.join("index.json");
            for attempt in 0..3 {
                if std::fs::write(&dst, &txt).is_ok() {
                    break;
                }
                if attempt < 2 {
                    std::thread::sleep(std::time::Duration::from_millis(120));
                }
            }
        }
    }

    fn save_deleted(&self) {
        let _ = std::fs::create_dir_all(&self.root);
        let mut ids: Vec<&String> = self.deleted.iter().collect();
        ids.sort();
        if let Ok(txt) = serde_json::to_string_pretty(&ids) {
            let dst = self.root.join(".deleted.json");
            for attempt in 0..3 {
                if std::fs::write(&dst, &txt).is_ok() {
                    break;
                }
                if attempt < 2 {
                    std::thread::sleep(std::time::Duration::from_millis(120));
                }
            }
        }
    }
}

/// 后台写一条历史：写 md/srt/structured/meta + 下载关键帧到本地目录，返回条目。
/// 不直接改 index——由调用方拿到条目后 insert（对账可在下次启动兜底）。
#[allow(dead_code)]
pub fn write_history_job(
    root: &Path,
    id: &str,
    title: &str,
    markdown: &str,
    srt: &str,
    structured: &Structured,
    frames: &[String],
    base: &str,
    http: &Http,
    source: &str,
    platform: &str,
) -> Result<HistoryEntry, String> {
    let dir = root.join(id);
    std::fs::create_dir_all(dir.join("frames")).map_err(|e| e.to_string())?;

    std::fs::write(dir.join("result.md"), markdown).map_err(|e| e.to_string())?;
    std::fs::write(dir.join("result.srt"), srt).map_err(|e| e.to_string())?;
    let sj = serde_json::to_string_pretty(structured).map_err(|e| e.to_string())?;
    std::fs::write(dir.join("structured.json"), sj).map_err(|e| e.to_string())?;

    let entry = HistoryEntry {
        id: id.to_string(),
        title: title.to_string(),
        source: source.to_string(),
        platform: platform.to_string(),
        created_at: now_secs(),
        pinned: false,
    };
    let mj = serde_json::to_string_pretty(&entry).map_err(|e| e.to_string())?;
    std::fs::write(dir.join("meta.json"), mj).map_err(|e| e.to_string())?;

    // 关键帧复制进历史目录（自包含，清理缓存后不裂图）。
    // 用成功计数而非原下标编号，避免个别帧下载失败造成编号空洞。
    let mut n = 0usize;
    for fp in frames.iter() {
        let url = if fp.starts_with("http") {
            fp.clone()
        } else {
            format!("{base}{fp}")
        };
        if let Ok(bytes) = http.get_bytes(&url) {
            n += 1;
            let _ = std::fs::write(dir.join("frames").join(format!("frame_{n}.jpg")), &bytes);
        }
    }

    Ok(entry)
}

/// 打开历史详情：读 meta / structured / result.md / result.srt / 关键帧本地路径。
#[allow(dead_code)]
pub fn load_history_detail(root: &Path, id: &str) -> Option<HistoryDetail> {
    let dir = root.join(id);
    if !dir.is_dir() {
        return None;
    }
    let entry: HistoryEntry = std::fs::read_to_string(dir.join("meta.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())?;
    let markdown = std::fs::read_to_string(dir.join("result.md")).unwrap_or_default();
    let srt = std::fs::read_to_string(dir.join("result.srt")).unwrap_or_default();
    let structured: Structured = std::fs::read_to_string(dir.join("structured.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();

    let mut frame_paths = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir.join("frames")) {
        let mut ps: Vec<PathBuf> = rd.flatten().map(|d| d.path()).collect();
        // 按文件名里的数字自然排序（frame_10 排在 frame_2 之后）
        ps.sort_by_key(|p| frame_index(p));
        frame_paths = ps;
    }

    Some(HistoryDetail {
        entry,
        markdown,
        srt,
        structured,
        frame_paths,
    })
}

/// 迁移旧版 web 版历史：扫描遗留 WORKSPACE 下每个 <id>/transcript.md，导入 history/。
/// 旧数据没有 title/source/platform 元信息——title 从 md 首行提取，source/platform 记为「旧数据」。
/// 返回迁移条数。已存在的 id 跳过（幂等）。
pub fn migrate_legacy(store: &mut HistoryStore) -> usize {
    // 一次性迁移：完成后写标记，避免每次启动都重扫旧 workspace 把已删条目「复活」。
    let marker = store.root_dir().join(".legacy_migrated");
    if marker.is_file() {
        return 0;
    }

    // 历史迁移根目录:仅由环境变量 VIDEOLENS_LEGACY_WORKSPACE 指定(用 ; 分隔多个),
    // 不写死任何机器路径。
    let roots: Vec<PathBuf> = std::env::var("VIDEOLENS_LEGACY_WORKSPACE")
        .ok()
        .map(|s| {
            s.split(';')
                .filter(|p| !p.trim().is_empty())
                .map(PathBuf::from)
                .collect()
        })
        .unwrap_or_default();

    let mut migrated = 0usize;
    for root in roots {
        let rd = match std::fs::read_dir(&root) {
            Ok(r) => r,
            Err(_) => continue,
        };
        for de in rd.flatten() {
            if !de.path().is_dir() {
                continue;
            }
            let id = de.file_name().to_string_lossy().to_string();
            if store.entries().iter().any(|e| e.id == id) || store.deleted.contains(&id) {
                continue;
            }
            let src = de.path();
            let md_path = src.join("transcript.md");
            if !md_path.is_file() {
                continue;
            }
            let Ok(md) = std::fs::read_to_string(&md_path) else {
                continue;
            };
            // title：md 首行，去掉 🎬 前缀与首尾空白
            let title = md
                .lines()
                .next()
                .unwrap_or("")
                .trim()
                .trim_start_matches('🎬')
                .trim()
                .to_string();
            let title = if title.is_empty() { id.clone() } else { title };
            // srt：raw 优先，缺则回退 cleaned
            let srt = std::fs::read_to_string(src.join("transcript_raw.srt"))
                .or_else(|_| std::fs::read_to_string(src.join("cleaned.srt")))
                .unwrap_or_default();
            let created_at = de
                .path()
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);

            let entry = HistoryEntry {
                id: id.clone(),
                title,
                source: "旧数据".to_string(),
                platform: "旧数据".to_string(),
                created_at,
                pinned: false,
            };

            let dst = store.entry_dir(&id);
            let _ = std::fs::create_dir_all(dst.join("frames"));
            let _ = std::fs::write(dst.join("result.md"), &md);
            let _ = std::fs::write(dst.join("result.srt"), &srt);
            let _ = std::fs::write(dst.join("structured.json"), "{}");
            if let Ok(mj) = serde_json::to_string_pretty(&entry) {
                let _ = std::fs::write(dst.join("meta.json"), mj);
            }
            // 关键帧复制进历史目录（自包含）
            if let Ok(frd) = std::fs::read_dir(src.join("frames")) {
                for f in frd.flatten() {
                    if f.path().is_file() {
                        let name = f.file_name();
                        let _ = std::fs::copy(f.path(), dst.join("frames").join(name));
                    }
                }
            }
            store.insert(entry);
            migrated += 1;
        }
    }
    // 写一次性标记：此后不再重扫旧 workspace，防止已删条目被重复导入。
    let _ = std::fs::write(&marker, "1");
    migrated
}
