# 视频转文字 · 纯血桌面版 实施计划

> 最终定稿。目标：把现有「Tauri + WebView + localhost 网页」替换为
> 「Rust 原生壳 + 自包含后端」，做到双击秒开、无加载页、原生窗口、
> 目标机器无需装 Python、便于打包。

---

## 0. 目标

1. **打开即用**：双击 `video-lens.exe` 秒开原生界面，无「启动中/无法连接」网页页。
2. **便于打包**：不依赖目标机器的 Python 环境、无 pip 依赖。
3. **纯血观感**：原生窗口 / 控件，非 HTML/WebView。
4. **功能全保留**：解析（B站/抖音）、上传本地视频、转录、说话人分离、
   AI 总结（需 API key）、思维导图、关键帧时间轴、历史、下载 md/srt、飞书发布。

---

## 1. 最终架构（双进程）

```
VideoLens/
├── video-lens.exe    Rust egui 壳（~15–25MB，无运行时依赖）
├── backend.exe       PyInstaller 打包的 FastAPI（~100–200MB，内置 Python+全部依赖）
└── models/           首次运行自动下载 whisper 模型（~3GB，不打进包）

用户只双击 video-lens.exe：
  壳 spawn backend.exe（动态端口 + 随机 token 经环境变量传入）
  → 健康轮询（带超时）→ 调 HTTP API（reqwest blocking + 后台线程 + mpsc 通道）
```

- 后端 100% 复用现有 FastAPI 代码（下载→转录→说话人分离→AI整理→md/srt→飞书），
  仅做「进程级参数 + 安全 + 取消」的小幅增补（见 §3）。
- 壳只做三件事：spawn 后端、渲染界面、调 API。

---

## 2. 技术栈

| 用途 | 选型 |
|---|---|
| 壳 UI | `eframe` + `egui`（即时模式，真 Win32 窗口）|
| HTTP | `reqwest` blocking + `rustls`（multipart/超时友好）|
| JSON | `serde` + `serde_json` |
| 文件对话框 | `rfd`（系统原生打开/保存）|
| 图片 | `image`（封面/关键帧解码）|
| 进程管理 | `std::process` + `windows-sys`（`CREATE_NO_WINDOW` / `taskkill /T`）|
| 单实例 | `windows-sys` 命名互斥体 + 唤起已有窗口 |
| 数据目录 | `dirs`（`%APPDATA%/VideoLens/`）|
| 图标 | `winres`（build.rs 嵌入 .ico）|
| 后端打包 | PyInstaller（含 CUDA DLL 显式收集）|

---

## 3. 后端小改清单（明确允许改）

1. 环境变量：`PORT` / `TOKEN` / `WORKSPACE` / `MODEL_DIR`（均有默认值）。
2. 中间件：校验 `Authorization: Bearer <token>`（`/api/*` 全部校验）。
3. `POST /api/jobs/{id}/cancel`：协作式取消（阶段间检查标志，下载可秒停，转录等当前 chunk 结束）。
4. `POST /api/feishu/publish`：无状态，接收 markdown 文本 → 解除 job_id 依赖（历史旧任务可重发）。
5. `GET /api/health` 返回 `model_ready`，壳据此显示「模型加载中/就绪」。
6. `MODEL_DIR` 指向 `%LOCALAPPDATA%/VideoLens/models/`，首次运行由 faster-whisper 自动下载。

> 说明：API key / base_url / model / style_prompt 已按 per-request 传递（`NewJob` 请求体），
> 无需改；「改设置即生效」天然成立。

---

## 4. 壳设计

```
desktop-app-native/
├── Cargo.toml / build.rs / assets/icon.ico
└── src/
    ├── main.rs          # eframe 入口：窗口尺寸/标题/图标
    ├── app.rs           # 顶层 App：视图切换 + 状态栏 + toast
    ├── backend.rs       # spawn backend.exe / 健康轮询 / 退出杀进程树
    ├── http.rs          # reqwest 封装 + 后台线程 + mpsc 通道 + 超时 + token
    ├── state.rs         # 设置(config.json) + 历史(index.json) serde 持久化
    ├── views/           # parse / history / download / settings
    ├── components/      # video_card / structured / mindmap / timeline / toast
    └── util.rs
```

- **后端生命周期**：spawn `backend.exe`（动态端口+token 经 env 传入）→ 后台线程 500ms 轮询
  health（30s 超时则报错并给日志路径）→ 退出 `taskkill /T /F`。
- **网络**：UI 线程永不阻塞；所有请求走后台线程 + `mpsc`，每帧 `try_recv` 后 `request_repaint`；
  连接超时 10s / 读取超时 30s。
- **结构化渲染**：不吃 Markdown，直接渲染后端 `structured` JSON（hero/要点卡片/标签/章节时间轴/
  思维导图树/关键帧时间轴）。`.md`/`.srt` 仅在下载时写盘。

---

## 5. 关键设计决策（吸收评审全部 10 点）

1. **动态端口 + token**：壳 `bind 127.0.0.1:0` 取空闲端口传入；随机 token 每请求携带。
2. **取消/超时/错误**：cancel 接口 + 全请求超时 + 后端崩溃检测（child 退出 → 报错给日志路径）。
3. **历史持久化**：每任务一目录 `history/<job_id>/{meta,structured,result.md,result.srt,frames/}`
   + 轻量 `index.json`；关键帧复制进历史目录（自包含，清理缓存不裂图）。
4. **数据迁移**：不读 localStorage；启动扫描现有 `WORKSPACE` 的 `transcript.md` 重建历史索引。
5. **单实例**：第二个实例唤起已有窗口（`FindWindow` + `SetForegroundWindow`）。
6. **图片**：关键帧缩略图 LRU 纹理缓存。
7. **未完成任务恢复**：启动扫描工作区，恢复/提示「上次有未完成任务」。
8. **绝对路径**：壳与后端共享 `WORKSPACE`（env 传递，不用相对路径）。

---

## 6. 分阶段计划（每阶段可编译运行、用真后端验证）

| 阶段 | 内容 | 验收 |
|---|---|---|
| **P0** | **决策门**：A) egui 中文字体+IME 实测；B) PyInstaller 打包后端实测（含 CUDA DLL）| 两关通过才铺开 |
| **P1** | 原生窗口 + 三视图导航 + 解析主流程（解析→卡片→提交→进度）| 一条真实链路跑到「完成」|
| **P2** | 结构化渲染：hero/要点/标签/时间轴/思维导图/关键帧 + 上传本地视频 | 结果视图完整 |
| **P3** | 历史（持久化+对账）+ 下载 md/srt（原生对话框）+ 飞书发布 | 重启后历史可看可下载 |
| **P4** | 设置抽屉 + 数据迁移（扫描 WORKSPACE 重建历史）| 现有数据不丢 |
| **P5** | release 打包 + 图标 + 单实例 + 逐项对照现有功能 | 与原版功能一致 |

---

## 7. 风险与决策点

- **egui 中文输入（IME）**：最大变量。P0-A 不达标 → 换 Avalonia（需装 .NET）或 Flutter Desktop。
- **PyInstaller + CUDA**：cublas/cudnn DLL 需显式收集。卡壳 → 先出 CPU 版；彻底失败 → 换 Nuitka。
- **模型分发**：whisper 模型 ~3GB，首次运行自动下载，进度实时反馈。
- **路径选择**：默认 **路径 A（backend.exe）**；若要求「内部二进制也不含 Python」，走
  **路径 B（后端也 Rust 化：ct2 转写 + yt-dlp.exe + ffmpeg.exe）**，工作量约翻倍。

---

## 8. 待确认

- [ ] **路径 A / B**：A = PyInstaller 打包后端（推荐）；B = 后端全 Rust 化。
- [ ] 确认后即启动 **P0**（决策门两关验证）。
