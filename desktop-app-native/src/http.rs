//! 阻塞式 HTTP 客户端（reqwest + rustls）：GET/POST JSON、multipart 上传、图片字节，带超时。
use std::time::Duration;

use serde::{Deserialize, Serialize};

#[derive(Clone)]
pub struct Http {
    client: reqwest::blocking::Client,
    base: String,
}

impl Http {
    pub fn new(port: u16) -> Self {
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(60))
            .build()
            .unwrap_or_else(|_| reqwest::blocking::Client::new());
        Http {
            client,
            base: format!("http://127.0.0.1:{port}"),
        }
    }

    /// 后端基址（用于拼接关键帧等相对路径）。
    pub fn base(&self) -> &str {
        &self.base
    }

    pub fn get_json(&self, path: &str) -> Result<String, String> {
        let url = format!("{}{}", self.base, path);
        let resp = self.client.get(&url).send().map_err(|e| e.to_string())?;
        Self::body(resp)
    }

    pub fn post_json(&self, path: &str, payload: &serde_json::Value) -> Result<String, String> {
        let url = format!("{}{}", self.base, path);
        let resp = self
            .client
            .post(&url)
            .json(payload)
            .send()
            .map_err(|e| e.to_string())?;
        Self::body(resp)
    }

    /// POST JSON 并返回原始字节（用于 PDF 导出等二进制响应）。
    #[allow(dead_code)]
    pub fn post_json_bytes(&self, path: &str, payload: &serde_json::Value) -> Result<Vec<u8>, String> {
        let url = format!("{}{}", self.base, path);
        let resp = self
            .client
            .post(&url)
            .json(payload)
            .send()
            .map_err(|e| e.to_string())?;
        let status = resp.status();
        let bytes = resp.bytes().map_err(|e| e.to_string())?;
        if !status.is_success() {
            let text = String::from_utf8_lossy(&bytes).to_string();
            return Err(format!("HTTP {status}: {text}"));
        }
        Ok(bytes.to_vec())
    }

    pub fn delete(&self, path: &str) -> Result<String, String> {
        let url = format!("{}{}", self.base, path);
        let resp = self
            .client
            .delete(&url)
            .send()
            .map_err(|e| e.to_string())?;
        Self::body(resp)
    }

    /// 上传本地视频（multipart）：file 字段 + language 表单 + 可选 API 配置。
    #[allow(dead_code)]
    pub fn post_upload(
        &self,
        path: &str,
        file_path: &str,
        language: &str,
        api_key: &str,
        base_url: &str,
        api_model: &str,
    ) -> Result<String, String> {
        let part = reqwest::blocking::multipart::Part::file(file_path)
            .map_err(|e| format!("读取文件失败: {e}"))?;
        let mut form = reqwest::blocking::multipart::Form::new()
            .text("language", language.to_string())
            .part("file", part);
        if !api_key.is_empty() {
            form = form.text("api_key", api_key.to_string());
        }
        if !base_url.is_empty() {
            form = form.text("base_url", base_url.to_string());
        }
        if !api_model.is_empty() {
            form = form.text("api_model", api_model.to_string());
        }
        let url = format!("{}{}", self.base, path);
        let resp = self
            .client
            .post(&url)
            .multipart(form)
            .send()
            .map_err(|e| e.to_string())?;
        Self::body(resp)
    }

    /// 拉取任意绝对 URL 的字节（封面图 / 关键帧）。
    pub fn get_bytes(&self, url: &str) -> Result<Vec<u8>, String> {
        let resp = self.client.get(url).send().map_err(|e| e.to_string())?;
        let status = resp.status();
        let bytes = resp.bytes().map_err(|e| e.to_string())?;
        if !status.is_success() {
            return Err(format!("HTTP {status}"));
        }
        Ok(bytes.to_vec())
    }

    fn body(resp: reqwest::blocking::Response) -> Result<String, String> {
        let status = resp.status();
        let text = resp.text().map_err(|e| e.to_string())?;
        if !status.is_success() {
            return Err(format!("HTTP {status}: {text}"));
        }
        Ok(text)
    }
}

// ---- 后端响应结构 ----

#[allow(dead_code)]
#[derive(Clone, Deserialize)]
pub struct ResolveResult {
    #[serde(default)] pub platform: String,
    #[serde(default)] pub bvid: String,
    #[serde(default)] pub title: String,
    #[serde(default)] pub pic: String,
    #[serde(default)] pub desc: String,
    #[serde(default)] pub owner: String,
    #[serde(default)] pub duration: u64,
    #[serde(default)] pub pages: Vec<Page>,
}

#[derive(Clone, Deserialize)]
pub struct Page {
    #[serde(default)] pub index: u32,
    #[serde(default)] pub cid: Option<u64>,
    #[serde(default)] pub part: String,
    #[serde(default)] pub duration: u64,
}

/// 批量任务创建响应里的单个分P任务。
#[allow(dead_code)]
#[derive(Clone, Deserialize)]
pub struct BatchJob {
    #[serde(default)] pub job_id: String,
    #[serde(default)] pub index: u32,
    #[serde(default)] pub part: String,
}

#[allow(dead_code)]
#[derive(Clone, Deserialize)]
pub struct BatchCreated {
    #[serde(default)] pub batch_id: String,
    #[serde(default)] pub jobs: Vec<BatchJob>,
}

/// 批量任务进度里的单个分P状态。
#[allow(dead_code)]
#[derive(Clone, Deserialize)]
pub struct BatchJobStatus {
    #[serde(default)] pub job_id: String,
    #[serde(default)] pub index: u32,
    #[serde(default)] pub part: String,
    #[serde(default)] pub status: String,
    #[serde(default)] pub progress: f32,
    #[serde(default)] pub msg: String,
    #[serde(default)] pub title: String,
}

#[allow(dead_code)]
#[derive(Clone, Deserialize)]
pub struct BatchStatus {
    #[serde(default)] pub batch_id: String,
    #[serde(default)] pub jobs: Vec<BatchJobStatus>,
}

#[allow(dead_code)]
#[derive(Clone, Deserialize)]
pub struct JobStatus {
    #[serde(default)] pub id: String,
    #[serde(default)] pub status: String,
    #[serde(default)] pub progress: f32,
    #[serde(default)] pub msg: String,
    #[serde(default)] pub title: String,
    #[serde(default)] pub markdown: Option<String>,
    #[serde(default)] pub srt: Option<String>,
    #[serde(default)] pub frames: Vec<String>,
    #[serde(default)] pub structured: Option<Structured>,
    /// 转录实时字幕（累积文本），Running 状态下非空。
    #[serde(default)] pub partial: Option<String>,
}

/// 结构化笔记。两种模式共用一个结构体，缺省字段为空：
/// - 默认模式：{position, highlights, comparison, timeline, chapters, summary}
/// - 结构化视图模式：{mode:"structured", title, one_liner, summary_md, key_points, keywords, timeline, sentiment}
#[derive(Clone, Deserialize, Serialize, Default)]
pub struct Structured {
    #[serde(default)] pub mode: Option<String>,
    #[serde(default)] pub title: String,
    #[serde(default)] pub one_liner: String,
    #[serde(default)] pub position: String,
    #[serde(default)] pub summary_md: String,
    #[serde(default)] pub summary: String,
    #[serde(default)] pub sentiment: String,
    #[serde(default)] pub key_points: Vec<String>,
    #[serde(default)] pub keywords: Vec<String>,
    #[serde(default)] pub highlights: Vec<String>,
    #[serde(default)] pub comparison: Option<Comparison>,
    #[serde(default)] pub timeline: Vec<TimelineItem>,
    #[serde(default)] pub chapters: Vec<Chapter>,
    #[serde(default)] pub duration_sec: f64,
    /// 层级思维导图（默认模式由多阶段流水线生成，结构化模式为要点扁平成一层）。
    #[serde(default)] pub mindmap: MindMap,
    /// 本次总结是否结合了关键帧画面分析（视觉模型）。
    #[serde(default)] pub vision: Option<bool>,
    /// 精华速览：主题分节 + 要点（标题/引述/时间点）。
    #[serde(default)] pub essence: Vec<EssenceSection>,
    /// 深度问答。
    #[serde(default)] pub qa: Vec<QaItem>,
    /// 术语解释。
    #[serde(default)] pub glossary: Vec<GlossaryItem>,
    /// 目标受众。
    #[serde(default)] pub audience: Vec<String>,
}

#[derive(Clone, Deserialize, Serialize, Default)]
pub struct QaItem {
    #[serde(default)] pub q: String,
    #[serde(default)] pub a: String,
}

#[derive(Clone, Deserialize, Serialize, Default)]
pub struct GlossaryItem {
    #[serde(default)] pub term: String,
    #[serde(default)] pub def: String,
}

#[derive(Clone, Deserialize, Serialize, Default)]
pub struct EssenceSection {
    #[serde(default)] pub title: String,
    #[serde(default)] pub points: Vec<EssencePoint>,
}

#[derive(Clone, Deserialize, Serialize, Default)]
pub struct EssencePoint {
    #[serde(default)] pub title: String,
    #[serde(default)] pub quote: String,
    #[serde(default)] pub time: String,
}

/// 思维导图：根节点 + 递归子节点（真正的树，不是时间线列表）。
#[derive(Clone, Deserialize, Serialize, Default)]
pub struct MindMap {
    #[serde(default)] pub root: String,
    #[serde(default)] pub children: Vec<MindNode>,
}

/// 富导图节点：标题 + 类型图标 + 说明 + 重要度 + 时间点 + 关键帧引用。
#[derive(Clone, Deserialize, Serialize, Default)]
pub struct MindNode {
    #[serde(default)] pub title: String,
    #[serde(default)] pub detail: String,
    #[serde(rename = "type", default)] pub node_type: String,
    #[serde(default)] pub importance: i64,
    #[serde(default)] pub time: String,
    /// 关联关键帧下标（-1 = 无）。
    #[serde(default)] pub frame: i64,
    #[serde(default)] pub children: Vec<MindNode>,
}

#[derive(Clone, Deserialize, Serialize, Default)]
pub struct TimelineItem {
    #[serde(default)] pub time: String,
    #[serde(default)] pub title: String,
    #[serde(default)] pub desc: String,
    #[serde(default)] pub event: String,
    /// 关联关键帧下标（-1 = 无）。
    #[serde(default)] pub frame: i64,
    /// 关键帧画面说明（视觉模型生成）。
    #[serde(default)] pub caption: String,
}

#[derive(Clone, Deserialize, Serialize, Default)]
pub struct Comparison {
    #[serde(default)] pub title: String,
    #[serde(default)] pub left_label: String,
    #[serde(default)] pub right_label: String,
    #[serde(default)] pub left_points: Vec<String>,
    #[serde(default)] pub right_points: Vec<String>,
}

#[derive(Clone, Deserialize, Serialize, Default)]
pub struct Chapter {
    #[serde(default)] pub start: f64,
    #[serde(default)] pub end: f64,
    #[serde(default)] pub title: String,
    #[serde(default)] pub text: String,
    /// AI 润色版正文（缺省回退 text）。
    #[serde(default)] pub polished: String,
}
