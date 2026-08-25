# 拾语 (Shiyu)

**本地优先的 B 站视频 AI 笔记工具** —— 粘贴一个视频链接,得到一份「AI 摘要 + 精华速览 + 深度问答 + 思维导图 + 关键帧时间轴 + 完整润色正文」的智能笔记,并可一键导出 Markdown / SRT / PDF,或原生发布到飞书。

> English version: [README.en.md](README.en.md)

> 转录(Whisper)在本地 GPU 完成;AI 整理可选接入任意 OpenAI 兼容接口,密钥只保存在你自己的电脑上。
> 笔记内建「机器可读层」,可直接作为知识库(kb-rag)的入库源。

[![GitHub stars](https://img.shields.io/github/stars/YuMu247/shiyu-ai-knowledge-base?style=flat-square)](https://github.com/YuMu247/shiyu-ai-knowledge-base/stargazers)
[![License](https://img.shields.io/github/license/YuMu247/shiyu-ai-knowledge-base?style=flat-square)](LICENSE)
[![Top language](https://img.shields.io/github/languages/top/YuMu247/shiyu-ai-knowledge-base?style=flat-square)](https://github.com/YuMu247/shiyu-ai-knowledge-base)
[![Bilibili](https://img.shields.io/badge/平台-B站-00A1D6?style=flat-square)](https://www.bilibili.com)
[![Whisper](https://img.shields.io/badge/转录-faster--whisper%20large--v3-8A2BE2?style=flat-square)](https://github.com/SYSTRAN/faster-whisper)
[![Feishu](https://img.shields.io/badge/发布-飞书云文档-3370FF?style=flat-square)](https://www.feishu.cn)

> **English**: Shiyu is a local-first AI note-taking tool for Bilibili videos — paste a link and get
> AI summaries, essence highlights, Q&A, a mind map, keyframe timeline and polished full text, with
> Whisper transcription on your own GPU and export to Markdown / SRT / PDF or Feishu. See
> [Workflow](#工作流) and [Architecture](#架构) for the pipeline design.

![主界面](docs/screenshots/main.png)

## 特性

- **多来源**:B 站链接(官方 API 字幕优先 + DASH 流下载)、抖音、本地视频上传
- **GPU 转录**:faster-whisper large-v3 句级时间戳 + MFCC 谱聚类说话人标注
- **分块流水线清洗**(详见下方「工作流」):专名纠错、去口头语、全文润色
- **结构化总结**:精华速览 / 深度问答 / 术语与受众 / 关键词卡片 / 思维导图
- **关键帧视觉**:抽帧 + AI 多模态引擎为每个关键帧生成画面图注(时间轴图文对照)
- **双文本层**:人读版正文 + 文末「📦 机器可读层」(结构化 YAML),直接入库 RAG
- **多格式输出**:Markdown、SRT、PDF(图形化思维导图)、飞书云文档(原生思维导图画板)
- **原生桌面工作台**:Rust/egui 双进程架构 —— 三栏布局(工作流 / 卡片墙+详情面板 / 知识之树+AI 助手),浅色/深色主题,双击秒开
- **应用内视频播放器**:WebView2 内嵌,时间戳一键定位、视频缓存后直接播放(支持拖动与画中画)
- **系列视频一步到位**:多分P系列一键排队批量总结并合并合集笔记;知识库「⟳ 刷新」即见新笔记,无需重启

![笔记详情](docs/screenshots/detail.png)

## 工作流

从视频到笔记的完整流水线(全部在本地编排):

```
B站/抖音链接 ──▶ 解析(字幕优先/DASH流) ──▶ 下载音视频 ──▶ 抽关键帧(画面)
                                                    │
                    GPU 转录(faster-whisper large-v3)│
                                                    ▼
               说话人分离 ──▶ 规则清洗(专名/标点/口头语)
                                                    │
                    分块 ──▶ 每块:知识要点 + 文本清理 + 块摘要
                                                    │
                主题聚合 ──▶ 总成:精华速览 / 深度问答 / 术语 / 关键词
                                                    │
               全文润色(正文双版 text/polished) ◀── 关键帧画面图注(视觉引擎)
                                                    │
        ┌───────────────────────────────────────────┴───────────────────────────┐
        ▼                               ▼                 ▼                    ▼
   Markdown(+机器可读层)              SRT                PDF                 飞书
   └─ YAML front-matter         └─ 时间轴字幕     └─ 图形化思维导图   └─ XML 原生文档
      + 文末机器可读层                                             + mermaid 思维导图画板
        └─▶ kb-rag 入库(kind=machine 结构化块)
```

三个值得注意的设计:

1. **分块 map-reduce 清洗**:长视频字幕按语义切块,每块独立做「知识提炼 + 文本清理 + 摘要」,再由主题层聚合去重、总成结构化卡片。避免整篇一次性总结丢信息、跑题。
2. **机器可读层**:笔记正文给「人」读;文末机器可读层给「机器」读 —— 结构化 YAML 完整描述章节/要点/问答/术语/时间轴,`kb-rag/ingest.py` 会自动剥离并按 `kind=machine` 分块入库,无需二次解析。
3. **一套图片分析 + 一套文本分析**:文本走 LLM API,画面理解走同 API 的多模态模型(DeepSeek 官方自动用 `deepseek-v4-flash-vision-exp`,与文本模型解耦),关键帧图注与正文互不干扰。

## 架构

双进程桌面应用,壳与后端通过本地 HTTP + 随机令牌通信:

```
shiyu.exe (Rust / egui / eframe)          backend.exe (Python / FastAPI / PyInstaller)
│  原生窗口 · 标题栏 · 导航 · 渲染       │  下载 → 转录 → 清洗 → 总结 → 导出/发布
│  spawn + 健康轮询 + 进程树清理         │  faster-whisper GPU · yt-dlp · 飞书 lark-cli
└───────────── http://127.0.0.1:<动态端口> ─────────────┘
                          ▲ 每请求携带随机 Bearer token
```

- 壳:`desktop-app-native/`(eframe 0.36,内置 Inter + MiSans + JetBrains Mono 字体,深色/浅色主题)
- 后端:`backend/`(FastAPI,map-reduce 清洗流水线、飞书发布、PDF 导出、视觉图注)
- 打包:`packaging/backend.spec`(PyInstaller onedir,含 CUDA DLL 收集)

## 快速开始(开发模式)

```bash
# 1. 依赖(Python 3.10+)
pip install -r backend/requirements.txt

# 2. Whisper 模型(faster-whisper large-v3,约 3GB;可用 MODEL_DIR 指定位置)
#    首次运行时 faster-whisper 也会自动下载

# 3. 启动后端(Windows 可双击 启动服务.bat)
python run.py            # http://localhost:8000

# 4. 桌面壳(可选;需要 Rust 工具链)
cd desktop-app-native && cargo run --release
```

**AI 整理配置**:在应用设置页填入任意 OpenAI 兼容接口的 `base_url` + `api_key` + `model`
(DeepSeek / Kimi / GLM / OpenAI 等均可)。密钥只写入本机用户数据目录的
`config.json`(`Windows` 默认 `D:\VideoLens\config.json`,可经 `VIDEOLENS_DATA_DIR` 覆盖),
**仓库代码不含任何密钥**,请勿把该文件提交到任何公开位置。

**视觉图注**:画面理解走所配 API 的多模态模型——DeepSeek 官方接口自动使用
`deepseek-v4-flash-vision-exp` 分析关键帧(与文本模型解耦,无需额外配置);
其他 OpenAI 兼容接口自动探测图片能力,不支持时跳过图注。

## 依赖速览(拿到本项目需要装什么)

**只要「拾语」本体 + 一个 AI 接口 key 就能跑,不需要自建 LLM、不需要思源、不需要向量库。**

| 组件 | 必需? | 说明 |
|---|---|---|
| `shiyu.exe`(Rust 壳) | ✅ 必需 | 双击即用,无浏览器依赖 |
| `backend/`(Python 打包) | ✅ 必需 | 与壳同目录放置,启动时壳会自动拉起 |
| 转录引擎 | ✅ 内置 | faster-whisper large-v3(约 3GB,首次运行自动下载) |
| AI 总结 | ✅ 需要 key | 任意 OpenAI 兼容接口(DeepSeek/Kimi/GLM/OpenAI…),在设置页填入 |
| **Ollama** | ❌ **不需要** | 拾语不依赖本地 LLM;若想本地跑模型,配本地 `base_url` 也可接入 |
| **思源笔记** | ❌ **不需要** | 仅「知识库同步汇总」插件(kb-rag sync)导入思源时使用,不装不影响主流程 |
| kb-rag / ChromaDB | ❌ 可选 | 独立项目(`kb-rag/`),做向量知识库检索与网页入库 |
| 飞书 | ❌ 可选 | 云文档发布 / [shiyu-bot](https://github.com/YuMu247/shiyu-bot) 机器人需要;需自建飞书开放平台应用 |
| NVIDIA GPU | ⚠️ 推荐 | 转录快 5~10 倍;无显卡用 CPU 也能跑,只是慢 |

> 一句话:下载 `拾语.exe + backend/` 两个文件,填一个 DeepSeek key,即可完成「视频 → 智能笔记」全流程。

## 打包发布

```bash
# 后端(onedir,含 Python 运行时与全部依赖)
cd packaging && pyinstaller backend.spec --noconfirm

# 壳(需 VS Build Tools + Rust)
cd desktop-app-native && cargo build --release

# 组装:拾语.exe + backend/ 同目录放置,双击运行
```

## 知识库接入(kb-rag)

> `kb-rag` 已作为独立项目开源:**https://github.com/YuMu247/kb-rag**
> (网页爬取 + 视频笔记同步 + 书籍转技能 + ChromaDB/Ollama RAG,四层知识存储)。

本仓库 `kb-rag/` 目录提供一组独立工具,把网络文章与拾语笔记沉淀为可检索知识:

- `crawl.py urls.txt` —— 批量抓取网页为干净 Markdown
- `ingest.py` —— 入库 Chroma 向量库;对拾语笔记自动剥离 front-matter 与机器可读层,
  机器层解析为结构化 metadata + `kind=machine` 分块
- `query.py` / `related.py` —— 检索与关联推荐

## 目录结构

```
shiyu/
├── backend/                 # FastAPI 后端:下载/转录/清洗/总结/导出/发布
│   ├── cleaner.py           #   分块 map-reduce 清洗流水线与提示词(含关键帧图注 API)
│   ├── markdown_builder.py  #   双文本层(人读 + 机器可读层)构建
│   ├── pdf_export.py        #   PDF 导出(图形化思维导图)
│   └── ...
├── desktop-app-native/      # Rust/egui 原生壳
├── packaging/               # PyInstaller 打包配置
├── kb-rag/                  # 知识库抓取/入库/检索工具
├── docs/                    # 规划文档与截图
├── run.py                   # 开发模式后端入口
└── 启动服务.bat              # Windows 一键启动
```

## 许可

[MIT](LICENSE)。本项目仅用于个人学习与本地整理公开视频内容,请遵守视频平台条款并尊重版权。
