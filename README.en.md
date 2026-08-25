# Shiyu (拾语)

**A local-first AI note-taking tool for Bilibili videos** — paste a video link and get an
intelligent note with AI summaries, essence highlights, Q&A, a mind map, a keyframe timeline
and polished full text, exportable to Markdown / SRT / PDF or published natively to Feishu.

> Transcription (Whisper) runs on your own GPU; AI summarization works with any
> OpenAI-compatible API and the key stays on your machine only.
> Every note carries a built-in **machine-readable layer**, so it can be ingested directly
> into a knowledge base ([kb-rag](https://github.com/YuMu247/kb-rag)).

[![GitHub stars](https://img.shields.io/github/stars/YuMu247/shiyu-ai-knowledge-base?style=flat-square)](https://github.com/YuMu247/shiyu-ai-knowledge-base/stargazers)
[![License](https://img.shields.io/github/license/YuMu247/shiyu-ai-knowledge-base?style=flat-square)](LICENSE)
[![Top language](https://img.shields.io/github/languages/top/YuMu247/shiyu-ai-knowledge-base?style=flat-square)](https://github.com/YuMu247/shiyu-ai-knowledge-base)
[![Bilibili](https://img.shields.io/badge/platform-Bilibili-00A1D6?style=flat-square)](https://www.bilibili.com)
[![Whisper](https://img.shields.io/badge/transcription-faster--whisper%20large--v3-8A2BE2?style=flat-square)](https://github.com/SYSTRAN/faster-whisper)
[![Feishu](https://img.shields.io/badge/publish-Feishu%20Docs-3370FF?style=flat-square)](https://www.feishu.cn)

> 中文说明见 [README.md](README.md)。

![Main window](docs/screenshots/main.png)

## Features

- **Multiple sources**: Bilibili links (official subtitle API first + DASH streams), Douyin, local video upload
- **GPU transcription**: faster-whisper large-v3 with sentence-level timestamps + MFCC speaker diarization
- **Chunked cleaning pipeline** (see [Workflow](#workflow)): proper-noun correction, filler removal, full-text polish
- **Structured summaries**: essence highlights / Q&A / glossary & audience / keyword cards / mind map
- **Keyframe vision**: sampled frames get picture captions from the AI multimodal engine (runs alongside the text pipeline)
- **Dual text layers**: human-readable body + a trailing "📦 machine-readable layer" (structured YAML) ready for RAG ingestion
- **Multiple exports**: Markdown, SRT, PDF (graphical mind map), Feishu docs (native mermaid mind-map whiteboard)
- **Native desktop workbench**: Rust/egui dual-process app — three-pane layout (workflow / card wall + detail panel / knowledge tree + AI assistant), light & dark themes, instant start
- **In-app video player**: WebView2 overlay with timestamp seek-to and cached playback (seeking & PiP supported)
- **Series in one go**: batch-summarize every part of a multi-P series into a merged collection note; "⟳ Refresh" picks up new notes without restarting the app

![Note detail](docs/screenshots/detail.png)

## Workflow

The full pipeline, orchestrated locally:

```
Bilibili/Douyin link ──▶ resolve (subtitles first / DASH stream) ──▶ download A/V ──▶ keyframes
                                                    │
                    GPU transcription (faster-whisper large-v3)│
                                                    ▼
               speaker diarization ──▶ rule cleaning (names/punctuation/fillers)
                                                    │
                    chunking ──▶ per chunk: knowledge points + text cleanup + chunk summary
                                                    │
                theme aggregation ──▶ final: highlights / Q&A / glossary / keywords
                                                    │
               full-text polish (text + polished) ◀── keyframe captions (vision engine)
                                                    │
        ┌───────────────────────────────────────────┴───────────────────────────┐
        ▼                               ▼                 ▼                    ▼
   Markdown(+machine layer)            SRT              PDF                  Feishu
   └─ YAML front-matter          └─ timed captions   └─ graphical mind map   └─ native XML doc
      + trailing machine layer                                          + mermaid whiteboard
        └─▶ kb-rag ingestion (kind=machine structured chunks)
```

Three designs worth highlighting:

1. **Chunked map-reduce cleaning**: long transcripts are split into semantic chunks, each independently
   processed ("knowledge + text cleanup + summary"), then aggregated by themes into structured cards.
   Avoids the information loss of one-shot whole-document summarization.
2. **Machine-readable layer**: the body is for humans; the trailing machine layer is for machines —
   structured YAML describing chapters/key points/Q&A/glossary/timeline. `kb-rag/ingest.py` strips and
   parses it into structured metadata + `kind=machine` chunks, no second parsing needed.
3. **One vision pipeline + one text pipeline**: text goes to the LLM API, frames go to the same API's
   multimodal model (DeepSeek official automatically uses `deepseek-v4-flash-vision-exp`, decoupled from
   the text model), so picture captions never interfere with the text.

## Architecture

Dual-process desktop app; shell and backend talk over local HTTP with a per-request random token:

```
shiyu.exe (Rust / egui / eframe)          backend.exe (Python / FastAPI / PyInstaller)
│  native window · titlebar · nav       │  download → transcribe → clean → summarize → export
│  spawn + health polling + cleanup     │  faster-whisper GPU · yt-dlp · Feishu lark-cli
└───────────── http://127.0.0.1:<dynamic port> ─────────────┘
```

- Shell: `desktop-app-native/` (eframe 0.36, bundled Inter + MiSans + JetBrains Mono, dark/light themes)
- Backend: `backend/` (FastAPI, map-reduce cleaning pipeline, Feishu publishing, PDF export, vision captions)
- Packaging: `packaging/backend.spec` (PyInstaller onedir with CUDA DLL collection)

## Quick start (development)

```bash
# 1. dependencies (Python 3.10+)
pip install -r backend/requirements.txt

# 2. Whisper model (faster-whisper large-v3, ~3GB; or let faster-whisper download it)

# 3. run the backend (Windows: double-click 启动服务.bat)
python run.py            # http://localhost:8000

# 4. desktop shell (optional; needs Rust toolchain)
cd desktop-app-native && cargo run --release
```

**AI summarization config**: in the settings page, fill in any OpenAI-compatible
`base_url` + `api_key` + `model` (DeepSeek / Kimi / GLM / OpenAI …). The key is written only to
`config.json` in the local user-data directory (`D:\VideoLens\config.json` on Windows by default,
overridable via `VIDEOLENS_DATA_DIR`). **The repository contains no keys** — never commit that file.

**Vision captions**: frames go to the configured API's multimodal model — DeepSeek official endpoints
automatically use `deepseek-v4-flash-vision-exp` (decoupled from the text model, no extra config);
other OpenAI-compatible endpoints are probed for image support and skipped when unavailable.

## Packaging

```bash
# backend (onedir, bundles the Python runtime and all dependencies)
cd packaging && pyinstaller backend.spec --noconfirm

# shell (needs VS Build Tools + Rust)
cd desktop-app-native && cargo build --release

# put shiyu.exe + backend/ side by side, double-click to run
```

## Knowledge-base integration (kb-rag)

> `kb-rag` is published as a standalone project: **https://github.com/YuMu247/kb-rag**
> (web crawling + video-note sync + book-to-skill + ChromaDB/Ollama RAG, four-layer knowledge storage).
> A DSH plugin wrapper is also available: **https://github.com/YuMu247/dsh-kb-rag**
> (`dsh plugin --profile <p> add github:YuMu247/dsh-kb-rag`).

## Directory layout

```
shiyu/
├── backend/                 # FastAPI backend: download/transcribe/clean/summarize/export/publish
│   ├── cleaner.py           #   chunked map-reduce cleaning pipeline & prompts (incl. keyframe captions API)
│   ├── markdown_builder.py  #   dual text layers (human + machine-readable)
│   ├── pdf_export.py        #   PDF export (graphical mind map)
│   └── ...
├── desktop-app-native/      # Rust/egui native shell
├── packaging/               # PyInstaller spec
├── kb-rag/                  # knowledge-base crawl/ingest/query tools
├── docs/                    # planning docs & screenshots
├── run.py                   # dev-mode backend entry
└── 启动服务.bat              # one-click launcher (Windows)
```

## License

[MIT](LICENSE). For personal study and local summarization of public videos; respect platform terms and copyright.
