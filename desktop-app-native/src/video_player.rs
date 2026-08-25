//! 应用内视频播放器：用 wry(WebView2) 把本地 HTML5 `<video>` 播放器叠加到工作台「视频预览条」rect。
//!
//! 思路（egui-wry 式，wry v0.56 + eframe 0.36，winit 0.30 已验证兼容）：
//! - 在 `eframe::Frame`（实现了 `HasWindowHandle`）上创建 wry `build_as_child` 子窗口；
//! - 每帧把工作台记录的 vpbar rect（egui 全局点坐标）乘 `pixels_per_point` 得物理像素，
//!   调 `set_bounds` 让播放器贴合预览条并跟随窗口 resize；
//! - 详情关闭 / 非详情时 `set_visible(false)` 隐藏；
//! - 点击文档流/章节 [来源 mm:ss] 胶囊 → workbench 置 seek_target → 本模块 `evaluate_script` 定位。

/// 工作台每帧上报的「视频预览条」覆盖层信息（egui 全局点坐标）。
#[derive(Clone)]
pub struct Overlay {
    pub note_id: String,
    pub rect: egui::Rect,
    pub seek: f32,
}

/// 播放器宿主：持有 WebView2 子窗口，按覆盖层每帧定位。
pub struct VideoPlayer {
    webview: Option<wry::WebView>,
    note_id: String,
    last_seek: f32,
    tried_once: bool,
    /// 运行日志（webview 创建 / bounds / seek 等，供截图与排查确认）。
    pub log: Vec<String>,
}

impl VideoPlayer {
    pub fn new() -> Self {
        VideoPlayer {
            webview: None,
            note_id: String::new(),
            last_seek: -1.0,
            tried_once: false,
            log: Vec::new(),
        }
    }

    fn ensure_built(&mut self, frame: &eframe::Frame, base: &str, note_id: &str) -> bool {
        if self.webview.is_some() {
            return true;
        }
        if !self.tried_once {
            self.log.clear();
            self.tried_once = true;
        }
        let url = format!("{base}/api/notes/{note_id}/player");
        // 根治黑窗：创建前就「不可见 + 屏幕外」——wry builder 支持 with_visible/with_bounds，
        // 避免 build_as_child 创建瞬间以默认位置(左上角)闪现黑块；后续定位成功才显示。
        let off = wry::Rect {
            position: wry::dpi::Position::Physical(wry::dpi::PhysicalPosition::new(-10000, -10000)),
            size: wry::dpi::Size::Physical(wry::dpi::PhysicalSize::new(1, 1)),
        };
        match wry::WebViewBuilder::new()
            .with_url(&url)
            .with_autoplay(false)
            .with_visible(false)
            .with_bounds(off)
            .build_as_child(frame)
        {
            Ok(wv) => {
                // 二次保险：再收一次屏幕外+隐藏（部分平台 builder 选项可能滞后生效）
                let _ = wv.set_visible(false);
                let _ = wv.set_bounds(off);
                self.webview = Some(wv);
                self.note_id = note_id.to_string();
                self.log.push(format!("wry WebView2 创建成功(创建前屏外+隐藏) -> {url}"));
                true
            }
            Err(e) => {
                self.log.push(format!("wry WebView2 创建失败: {e}"));
                false
            }
        }
    }

    /// 详情关闭 / 非详情时隐藏播放器。
    pub fn hide(&mut self) {
        if let Some(wv) = &self.webview {
            let _ = wv.set_visible(false);
        }
    }

    /// 每帧驱动：定位 / 显隐 / 切笔记 / 时间戳定位。
    pub fn update(&mut self, frame: &eframe::Frame, ov: &Overlay, ppp: f32, base: &str) {
        if ov.note_id.is_empty() {
            return self.hide();
        }
        if !self.ensure_built(frame, base, &ov.note_id) {
            return;
        }

        let scale = ppp.max(0.01);
        let x = (ov.rect.min.x * scale).round();
        let y = (ov.rect.min.y * scale).round();
        let w = (ov.rect.width() * scale).round();
        let h = (ov.rect.height() * scale).round();
        let bounds = wry::Rect {
            position: wry::dpi::Position::Physical(wry::dpi::PhysicalPosition::new(x as i32, y as i32)),
            size: wry::dpi::Size::Physical(wry::dpi::PhysicalSize::new(w as u32, h as u32)),
        };

        let mut errs: Vec<String> = Vec::new();
        let mut new_note: Option<String> = None;
        let mut seeked: Option<f32> = None;
        let rect_ok = w > 8.0 && h > 8.0 && x.is_finite() && y.is_finite()
            && x as i64 >= 0 && y as i64 >= 0;
        if let Some(wv) = &self.webview {
            if rect_ok {
                if let Err(e) = wv.set_bounds(bounds) {
                    errs.push(format!("set_bounds 失败: {e}"));
                    // 定位失败 → 保持隐藏（避免以旧/默认位置露出黑块）
                    let _ = wv.set_visible(false);
                } else {
                    let _ = wv.set_visible(true);
                }
            } else {
                // 矩形非法（详情滑出/布局未定）→ 隐藏
                let _ = wv.set_visible(false);
            }
            // 笔记切换 → 重新加载对应播放器页（后端 /player 同源，含该笔记视频源）。
            if self.note_id != ov.note_id {
                let url = format!("{base}/api/notes/{}/player", ov.note_id);
                if let Err(e) = wv.load_url(&url) {
                    errs.push(format!("load_url 失败: {e}"));
                }
                new_note = Some(ov.note_id.clone());
            }
            // 时间戳定位：seek_target 变化 → currentTime（未加载时由页面 pendingSeek 兜底）。
            if ov.seek >= 0.0 && (ov.seek - self.last_seek).abs() > 0.001 {
                let js = format!("window.seekTo && window.seekTo({});", ov.seek);
                let _ = wv.evaluate_script(&js);
                seeked = Some(ov.seek);
            }
        }
        self.log.extend(errs);
        if let Some(id) = new_note {
            self.note_id = id;
            self.last_seek = -1.0;
        }
        if let Some(s) = seeked {
            self.last_seek = s;
            self.log.push(format!("seek -> {}s", s));
        }
    }
}
