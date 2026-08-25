"""notes.py — 知识库工作台 API（M1）

数据源：与 Rust 壳 data_dir() 一致的 D:\\VideoLens\\history（已部署机器同路径，
可用 VIDEOLENS_DATA_DIR 覆盖）。每任务一目录 history/<id>/：
  meta.json        HistoryEntry {id,title,source,platform,created_at,pinned}
  structured.json  机器可读层（Structured，见 http.rs）
  result.md        人读层笔记（文首 front-matter 含 series_* 分P元数据）
  result.srt / frames/*.jpg

端点：
  GET  /api/notes                      卡片墙索引
  GET  /api/notes/{id}                 详情（机器层 + 文档流块 + 系列）
  POST /api/notes/{id}/ask             围绕笔记/系列问答（DeepSeek，带来源）
  GET  /api/series/{sid}/overview      系列概览（分P状态 + 转化进度）
  GET  /api/notes/{id}/frames/{name}   关键帧图片（FileResponse）
"""
import hashlib
import json
import os
import re
import subprocess
import threading
import time
import uuid

import httpx
from fastapi import APIRouter, HTTPException, Request
from fastapi.responses import FileResponse, HTMLResponse, JSONResponse, Response, StreamingResponse
from pydantic import BaseModel

from . import config, cost_est

router = APIRouter(prefix="/api")


# ---------------- 路径与通用读取 ----------------

def _data_dir() -> str:
    override = os.environ.get("VIDEOLENS_DATA_DIR")
    if override and override.strip():
        return override.strip()
    if os.path.isdir("D:\\"):
        return os.path.join("D:\\", "VideoLens")
    base = os.environ.get("LOCALAPPDATA") or os.environ.get("APPDATA") or os.path.expanduser("~")
    return os.path.join(base, "VideoLens")


def _history_root() -> str:
    return os.path.join(_data_dir(), "history")


def _read_json(path: str):
    try:
        with open(path, "r", encoding="utf-8") as f:
            return json.load(f)
    except Exception:
        return None


def _read_text(path: str) -> str:
    try:
        with open(path, "r", encoding="utf-8") as f:
            return f.read()
    except Exception:
        return ""


def _entries() -> list[dict]:
    """历史索引：优先 index.json，缺失/损坏时扫描目录兜底。"""
    root = _history_root()
    index = _read_json(os.path.join(root, "index.json"))
    if isinstance(index, list):
        out = []
        for e in index:
            if isinstance(e, dict) and e.get("id"):
                out.append(e)
        if out:
            return out
    out = []
    if os.path.isdir(root):
        for name in os.listdir(root):
            d = os.path.join(root, name)
            meta = os.path.join(d, "meta.json")
            if os.path.isdir(d) and os.path.isfile(meta):
                e = _read_json(meta)
                if isinstance(e, dict) and e.get("id"):
                    out.append(e)
    # 排序：置顶优先，再按创建时间倒序
    out.sort(key=lambda e: (not bool(e.get("pinned")), -int(e.get("created_at") or 0)))
    return out


def _frontmatter(md: str, root_dir: str) -> dict:
    """读文首 --- --- 间的元信息。series_* 为扁平标量，正则兜底即可（免 pyyaml 依赖）。"""
    fm = {}
    if not md.startswith("---"):
        return fm
    rest = md[3:]
    m = re.search(r"\n---[ \t]*\n", rest)
    if not m:
        return fm
    head = rest[: m.start()]
    for line in head.splitlines():
        mm = re.match(r"^([A-Za-z_][A-Za-z0-9_]*):[ \t]*(.*)$", line.strip())
        if not mm:
            continue
        key, val = mm.group(1), mm.group(2).strip()
        if val.startswith(('"', "'")) and val.endswith(('"', "'")):
            val = val[1:-1]
        fm[key] = val
    return fm


def _entry_dir(eid: str) -> str:
    d = os.path.join(_history_root(), eid)
    if not os.path.isdir(d):
        raise HTTPException(404, "笔记不存在")
    return d


# ---------------- 卡片墙 ----------------

_CATEGORY_RULES = [
    (("金融", "经济", "投资", "指数", "历史", "财经"), "gold"),
    (("AI", "人工智能", "技术", "编程", "科技", "智能"), "blue"),
    (("营销", "商业", "管理", "品牌"), "purple"),
    (("书", "阅读", "课程", "讲"), "orange"),
]


def _category_of(text: str) -> str:
    for keys, cat in _CATEGORY_RULES:
        for k in keys:
            if k in text:
                return cat
    return "indigo"


_MMSS = re.compile(r"\[来源[ \t]*(\d{1,2}:\d{2}(?::\d{2})?)\]")


def _to_sec(mmss: str) -> int:
    parts = mmss.split(":")
    parts = [int(p) for p in parts]
    sec = parts[-1] + parts[-2] * 60
    if len(parts) > 2:
        sec += parts[-3] * 3600
    return sec


def _card(e: dict, root: str) -> dict:
    d = os.path.join(root, e["id"])
    md = _read_text(os.path.join(d, "result.md"))
    fm = _frontmatter(md, root)
    st = _read_json(os.path.join(d, "structured.json")) or {}
    keywords = st.get("keywords") or (fm.get("keywords") or [])
    if isinstance(keywords, str):
        keywords = re.findall(r"[^\]\[]+", keywords.strip("[]"))
    keywords = [str(k).strip() for k in keywords if k and str(k).strip()][:4]
    series = None
    if fm.get("series_id"):
        series = {
            "id": fm.get("series_id"),
            "title": fm.get("series_title") or e.get("title", ""),
            "page": fm.get("series_page"),
            "page_title": fm.get("series_page_title") or "",
            "total": fm.get("series_total"),
        }
    mm = st.get("mindmap") or {}
    bvid = None
    src = e.get("source") or fm.get("source") or ""
    m = re.search(r"(BV[0-9A-Za-z]{10})", src)
    if m:
        bvid = m.group(1)
    cover = f"/covers/{bvid}.jpg" if bvid else None
    text = (e.get("title") or "") + " " + (series or {}).get("title", "") + " " + " ".join(keywords)
    return {
        "id": e["id"],
        "title": e.get("title", ""),
        "source": src,
        "platform": e.get("platform", ""),
        "created_at": int(e.get("created_at") or 0),
        "date": time.strftime("%Y-%m-%d", time.localtime(int(e.get("created_at") or time.time()))),
        "pinned": bool(e.get("pinned")),
        "kind": "series" if series else "single",
        "series": series,
        "tags": keywords,
        "category": _category_of(text),
        "status": "ok" if md else "pending",
        "cover": cover,
        "duration_sec": st.get("duration_sec") or fm.get("duration_sec"),
        "summary": str(st.get("summary") or fm.get("summary") or "")[:160],
        "counts": {
            "mindmap": len(mm.get("children") or []),
            "timeline": len(st.get("timeline") or []),
            "qa": len(st.get("qa") or []),
            "glossary": len(st.get("glossary") or []),
        },
    }


@router.get("/notes")
def list_notes():
    root = _history_root()
    notes = [_card(e, root) for e in _entries()]
    # 卡片墙去重：同一系列同一分P（或同 title+platform）存在多条重复笔记（历史重跑）时，
    # 只保留最新一条（_entries 已按 created_at 倒序）；非系列按 id 天然唯一。
    dedup: dict[str, dict] = {}
    for n in notes:
        s = n.get("series") or {}
        if s.get("id"):
            key = f"s:{s['id']}:{s.get('page') or ''}"
        else:
            dur = n.get("duration_sec") or 0
            key = f"n:{n.get('title','')}:{n.get('platform','')}:{dur}"
        if key not in dedup:
            dedup[key] = n
    notes = list(dedup.values())
    return {"ok": True, "notes": notes}


# ---------------- 背景视频（设置 → 循环帧背景） ----------------

class BgVideoReq(BaseModel):
    path: str


@router.post("/bgvideo/import")
def bgvideo_import(payload: BgVideoReq):
    """本地视频 → 抽帧为循环背景帧序列（fps=12, 最长 15s, 宽 960）。

    帧目录 data_dir()/bgvideo/<md5(path)>/frame_%03d.jpg；已存在直接返回（幂等）。
    返回 {ok, count, fps, frames_dir}（frames_dir 为本地绝对路径，壳直接读文件）。
    """
    p = (payload.path or "").strip()
    if not p or not os.path.isfile(p):
        raise HTTPException(400, "视频文件不存在")
    ext = os.path.splitext(p)[1].lower()
    if ext not in (".mp4", ".webm", ".mov", ".mkv", ".avi"):
        raise HTTPException(400, "不支持的视频格式")
    h = hashlib.md5(p.encode("utf-8")).hexdigest()[:12]
    frames_dir = os.path.join(_data_dir(), "bgvideo", h)
    if not os.path.isdir(frames_dir):
        try:
            imageio_ffmpeg = import_imageio_ffmpeg()
            ffmpeg = imageio_ffmpeg.get_ffmpeg_exe()
        except Exception:
            ffmpeg = "ffmpeg"
        os.makedirs(frames_dir, exist_ok=True)
        out = os.path.join(frames_dir, "frame_%03d.jpg")
        cmd = [ffmpeg, "-y", "-hide_banner", "-loglevel", "error",
               "-i", p, "-t", "15", "-vf", "fps=12,scale=960:-2",
               "-q:v", "4", out]
        proc = subprocess.Popen(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
        try:
            _, err = proc.communicate(timeout=180)
        except subprocess.TimeoutExpired:
            proc.kill()
            raise HTTPException(500, "抽帧超时")
        if proc.returncode != 0:
            raise HTTPException(500, f"抽帧失败：{err.decode(errors='replace')[:200]}")
    frames = sorted(f for f in os.listdir(frames_dir) if f.startswith("frame_"))
    return {"ok": True, "count": len(frames), "fps": 12.0, "frames_dir": frames_dir}


def import_imageio_ffmpeg():
    import imageio_ffmpeg  # noqa: PLC0415
    return imageio_ffmpeg

_SPAN = re.compile(r"\[(\d{1,2}:\d{2})\s*-\s*(\d{1,2}:\d{2})\]")


def _doc_flow(md: str) -> list[dict]:
    """人读层 markdown → 文档流块（type: heading/para/bullet/code；time 可跳转视频）。

    只保留「完整正文」区间（从 ◈ 完整正文 起到「一句话总结」前）——E 卡已展示
    定位/结论/详细总结等高阶总结，正文区只提供清洗后的正文段落，避免内容重复。
    """
    blocks = []
    in_code = False
    lines = md.splitlines()
    start = 0
    if lines and lines[0].strip() == "---":
        for i, l in enumerate(lines[1:], 1):
            if l.strip() == "---":
                start = i + 1
                break
    body = lines[start:]
    # 定位正文区间
    b0, b1 = None, len(body)
    for i, l in enumerate(body):
        if "完整正文" in l and b0 is None:
            b0 = i
        if "一句话总结" in l and b0 is not None:
            b1 = i
            break
    if b0 is None:
        b0 = 0
    for raw in body[b0:b1]:
        s = raw.strip()
        if not s:
            continue
        if "完整正文" in s and len(s) < 40:
            # 章节标题行不渲染（段标题已各自带时间信息）
            continue
        if s.startswith("```"):
            if not in_code:
                in_code = True
                blocks.append({"type": "code", "text": ""})
            else:
                in_code = False
            continue
        if in_code:
            blocks[-1]["text"] += (("\n" if blocks[-1]["text"] else "") + raw)
            continue
        if s == "---":
            continue
        # 段标题 **[00:00 - 03:15] 标题** → heading + 可点击时间
        span_m = _SPAN.search(s)
        if s.startswith("**[") and span_m:
            title_clean = re.sub(r"\*\*|\[[0-9:]{5}\s*-\s*[0-9:]{5}\]", "", s).strip()
            blocks.append({
                "type": "heading", "text": title_clean,
                "time": {"mmss": span_m.group(1), "sec": _to_sec(span_m.group(1))},
            })
            continue
        if s.startswith("#"):
            t = re.sub(r"^#+\s*", "", s)
            blocks.append({"type": "heading", "text": t})
            continue
        if re.match(r"^[\u2600-\u27BF\u2B00-\u2BFF\uFE0F\u2B50\uD83C-\uD83E][\s\S]*", s) and len(s) < 40:
            blocks.append({"type": "heading", "text": re.sub(r"^[\u2600-\u27BF\u2B00-\u2BFF\uFE0F\u2B50\uD83C-\uD83E]+[ \t]*", "", s)})
            continue
        time_m = _MMSS.search(s) or _SPAN.search(s)
        time_info = None
        if time_m:
            mmss = time_m.group(1)
            time_info = {"mmss": mmss, "sec": _to_sec(mmss)}
        if s.startswith(("- ", "* ")):
            blocks.append({"type": "bullet", "text": s[2:], **({"time": time_info} if time_info else {})})
        else:
            blocks.append({"type": "para", "text": s, **({"time": time_info} if time_info else {})})
    # 去掉空的 code 块
    blocks = [b for b in blocks if not (b["type"] == "code" and not b["text"])]
    return blocks


@router.get("/notes/{note_id}")
def note_detail(note_id: str):
    d = _entry_dir(note_id)
    e = None
    for x in _entries():
        if x.get("id") == note_id:
            e = x
            break
    if not e:
        e = _read_json(os.path.join(d, "meta.json")) or {"id": note_id}
    md = _read_text(os.path.join(d, "result.md"))
    st = _read_json(os.path.join(d, "structured.json")) or {}
    fm = _frontmatter(md, d)
    frames = []
    fdir = os.path.join(d, "frames")
    if os.path.isdir(fdir):
        frames = [f for f in sorted(os.listdir(fdir)) if f.lower().endswith((".jpg", ".jpeg", ".png"))]
    card = _card(e, _history_root())
    return {
        "ok": True,
        "entry": card,
        "frontmatter": fm,
        "structured": st,
        "doc": _doc_flow(md),
        "frames": frames,
    }


@router.get("/notes/{note_id}/frames/{filename}")
def note_frame(note_id: str, filename: str):
    d = _entry_dir(note_id)
    p = os.path.join(d, "frames", filename)
    if not os.path.isfile(p):
        raise HTTPException(404, "frame not found")
    return FileResponse(p)


# ---------------- 系列概览 ----------------

@router.get("/series/{sid}/overview")
def series_overview(sid: str):
    root = _history_root()
    cards = [_card(e, root) for e in _entries()]
    members = [c for c in cards if (c.get("series") or {}).get("id") == sid]
    if not members:
        raise HTTPException(404, "系列不存在")
    # 分P去重：同系列同分P存在多条重复笔记（历史重跑）时按 page 只取最新一条
    seen_pages: set[str] = set()
    unique_members = []
    for c in members:
        key = str(c["series"].get("page") or c["id"])
        if key in seen_pages:
            continue
        seen_pages.add(key)
        unique_members.append(c)
    members = unique_members

    def _int_safe(v, default=0):
        try:
            return int(str(v).strip().strip("'\""))
        except (TypeError, ValueError):
            return default

    total = max(_int_safe((members[0]["series"] or {}).get("total"), len(members)), len(members))
    pages = []
    for c in sorted(members, key=lambda x: _int_safe(x["series"].get("page"))):
        pages.append({
            "page": c["series"].get("page"),
            "page_title": c["series"].get("page_title") or c["title"],
            "note_id": c["id"],
            "status": c["status"],
            "date": c["date"],
            "duration_sec": c["duration_sec"],
            "summary": c["summary"],
        })
    return {
        "ok": True,
        "series_id": sid,
        "series_title": members[0]["series"]["title"],
        "total": total,
        "done": sum(1 for p in pages if p["status"] == "ok"),
        "pages": pages,
    }


# ---------------- 问答 ----------------

class AskReq(BaseModel):
    question: str
    api_key: str | None = None
    base_url: str | None = None
    api_model: str | None = None


def _ai_config(body: AskReq) -> dict:
    """请求参数优先，其次 data_dir()/config.json（Rust 壳已保存的 AI 设置）。"""
    cfg = _read_json(os.path.join(_data_dir(), "config.json")) or {}
    return {
        "api_key": body.api_key or cfg.get("api_key") or "",
        "base_url": body.base_url or cfg.get("base_url") or "https://api.deepseek.com/v1",
        "model": body.api_model or cfg.get("api_model") or "deepseek-v4-flash",
    }


def _compact_note(st: dict, n: int = 60) -> str:
    """把机器层压缩成接入上下文的文本。"""
    out = {"title": st.get("title") or "", "position": st.get("position") or "",
           "summary": st.get("summary") or ""}
    hl = st.get("highlights") or []
    if hl:
        out["highlights"] = hl[:6]
    qa = st.get("qa") or []
    if qa:
        out["qa"] = [{"q": q.get("q"), "a": q.get("a")} for q in qa[:4]]
    tl = st.get("timeline") or []
    if tl:
        out["timeline"] = [{"time": t.get("time"), "title": t.get("title")} for t in tl[:12]]
    s = json.dumps(out, ensure_ascii=False)
    return s[:n * 20] if n else s


@router.post("/notes/{note_id}/ask")
def ask_note(note_id: str, body: AskReq):
    if not (body.question or "").strip():
        raise HTTPException(400, "请输入问题")
    d = _entry_dir(note_id)
    md = _read_text(os.path.join(d, "result.md"))
    st = _read_json(os.path.join(d, "structured.json")) or {}
    fm = _frontmatter(md, d)

    context = []
    root = _history_root()
    ctx_note = _compact_note(st)
    context.append(f"【当前笔记】{ctx_note}")
    sid = fm.get("series_id")
    if sid:
        siblings = []
        for e in _entries():
            dd = os.path.join(root, e["id"])
            f2 = _frontmatter(_read_text(os.path.join(dd, "result.md")), dd)
            if f2.get("series_id") != sid:
                continue
            s2 = _read_json(os.path.join(dd, "structured.json")) or {}
            siblings.append(f"P{f2.get('series_page')}《{f2.get('series_page_title') or e.get('title')}》: {str(s2.get('summary') or '')[:120]}")
        if siblings:
            context.append(f"【系列上下文 · {fm.get('series_title') or sid}】\n" + "\n".join(siblings[:8]))

    sys = ("你是「拾语」知识库助手。请仅基于下面给出的笔记上下文回答问题；"
           "回答时用中文、要点化；涉及视频具体内容处，尽量标注 [来源 mm:ss]（参考上下文里的时间点）；"
           "上下文未提及的内容明确说「笔记里没有」，不要编造。")
    user = f"{body.question}\n\n----\n上下文：\n" + "\n\n".join(context)

    cfg = _ai_config(body)
    if not cfg["api_key"]:
        raise HTTPException(400, "未配置 AI API Key（可请求体携带，或在拾语设置中填写）")

    # 复用 cleaner 的请求形态：DeepSeek 关 thinking；纯文本回答（as_json=False 风格）
    url = cfg["base_url"].rstrip("/") + "/chat/completions"
    req = {
        "model": cfg["model"],
        "messages": [
            {"role": "system", "content": sys},
            {"role": "user", "content": user},
        ],
        "temperature": 0.3,
        "max_tokens": 2000,
    }
    if "deepseek" in cfg["base_url"].lower():
        req["thinking"] = {"type": "disabled"}
    try:
        r = httpx.post(url, json=req,
                       headers={"Authorization": f"Bearer {cfg['api_key']}"},
                       timeout=180)
        r.raise_for_status()
        data = r.json()
        answer = data["choices"][0]["message"]["content"].strip()
        usage = data.get("usage") or {}
    except httpx.HTTPStatusError as e:
        raise HTTPException(502, f"AI 调用失败：HTTP {e.response.status_code} {e.response.text[:200]}")
    except Exception as e:
        raise HTTPException(502, f"AI 调用失败：{e}")

    # 成本（DeepSeek 峰谷定价，实时用量）
    in_tok = int(usage.get("prompt_tokens") or len(user) / 1.5)
    out_tok = int(usage.get("completion_tokens") or len(answer) / 1.5)
    peak = cost_est.is_peak_time()
    tbl = cost_est.price_table(cfg["model"])
    cny = (in_tok / 1e6) * tbl["miss"][1 if peak else 0] + (out_tok / 1e6) * tbl["out"][1 if peak else 0]

    sources = [{"mmss": m.group(1), "sec": _to_sec(m.group(1))} for m in _MMSS.finditer(answer)]
    return {
        "ok": True,
        "answer": answer,
        "sources": sources,
        "cost": {"cny": round(cny, 4), "tokens": {"input": in_tok, "output": out_tok}, "peak": peak},
    }


# ---------------- 应用内视频播放器：下载 + 播放端点 ----------------
# 数据流：壳内嵌 WebView2 加载 /api/notes/{id}/player（同源），其 JS 轮询 /api/notes/{id}/video。
#   - 缓存命中 → 直接返回 mp4（支持 HTTP Range，供 <video> 拖动）；
#   - 未命中 → 后台线程用 yt_dlp 下载到 config.WORKSPACE/videos/<id>.mp4，返回 {status:downloading,progress}。

_video_lock = threading.Lock()
_video_downloading: dict[str, bool] = {}   # note_id -> 是否正在下载
_video_progress: dict[str, float] = {}      # note_id -> 0..100（-1 = 失败）


def _videos_dir() -> str:
    d = os.path.join(config.WORKSPACE, "videos")
    os.makedirs(d, exist_ok=True)
    return d


def _video_path(note_id: str) -> str:
    return os.path.join(_videos_dir(), f"{note_id}.mp4")


_URL_SRC_RE = re.compile(r"https?://[^\s<>\"'）】)]+")


def _canonical_source(note_dir: str) -> str | None:
    """提取可下载的源 URL：B 站整理成标准 ?p=N 链接，其余原样。

    兼容「【标题】https://…」这类分享文本（source 不以 http 开头、带标题前缀，
    桌面壳/分享复制常见）：不要求整串以 http 开头，而是提取串内首个链接。
    """
    meta = _read_json(os.path.join(note_dir, "meta.json")) or {}
    md = _read_text(os.path.join(note_dir, "result.md"))
    fm = _frontmatter(md, note_dir)
    cands = []
    for src in [meta.get("source"), fm.get("source"), fm.get("url"),
                fm.get("video_url"), fm.get("link")]:
        if not src:
            continue
        m = _URL_SRC_RE.search(str(src))
        if m:
            cands.append(m.group(0).rstrip("),.;:!?]}】"))
    if not cands:
        return None
    src = cands[0]
    m = re.search(r"(BV[0-9A-Za-z]{10})", src)
    if m:
        bv = m.group(1)
        page = str(fm.get("series_page")) if fm.get("series_page") else None
        if not page:
            pm = re.search(r"[?&]p=(\d+)", src)
            page = pm.group(1) if pm else None
        page = page or "1"
        return f"https://www.bilibili.com/video/{bv}?p={page}"
    return src


def _download_video_bg(note_id: str, quality: int):
    """后台线程：yt_dlp 下载 note 的源视频为 <id>.mp4。失败置 -1。"""
    from yt_dlp import YoutubeDL
    try:
        d = _entry_dir(note_id)
        url = _canonical_source(d)
        if not url:
            raise RuntimeError("未找到可下载的视频源地址")
        dest = _video_path(note_id)
        tmp_base = os.path.join(_videos_dir(), f"dl_{note_id}")

        def hook(s):
            st = s.get("status")
            if st == "downloading":
                total = s.get("total_bytes") or s.get("total_bytes_estimate") or 0
                got = s.get("downloaded_bytes") or 0
                pct = (got / total * 100) if total else 0.0
                with _video_lock:
                    _video_progress[note_id] = pct
            elif st == "finished":
                with _video_lock:
                    _video_progress[note_id] = 100.0

        opts = {
            "format": f"bv*[height<={quality}]+ba/b[height<={quality}]",
            "merge_output_format": "mp4",
            "outtmpl": tmp_base + ".%(ext)s",
            "noplaylist": True,
            "quiet": True,
            "no_warnings": True,
            "ffmpeg_location": config.FFMPEG,
            "retries": 3,
            "fragment_retries": 3,
            "socket_timeout": 30,
            "file_access_retries": 3,
            "extractor_retries": 3,
            "progress_hooks": [hook],
            "http_headers": {
                "User-Agent": "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0 Safari/537.36",
                "Referer": "https://www.bilibili.com",
            },
        }
        with YoutubeDL(opts) as ydl:
            ydl.extract_info(url, download=True)
        produced = None
        for f in os.listdir(_videos_dir()):
            if f.startswith(f"dl_{note_id}") and not f.endswith((".part", ".ytdl")):
                produced = os.path.join(_videos_dir(), f)
                break
        if not produced or not os.path.isfile(produced):
            raise RuntimeError("下载产物未找到")
        os.replace(produced, dest)
        with _video_lock:
            _video_progress[note_id] = 100.0
    except Exception as e:
        print(f"[video] 下载 {note_id} 失败: {e}")
        with _video_lock:
            _video_progress[note_id] = -1
    finally:
        with _video_lock:
            _video_downloading.pop(note_id, None)


def _start_download(note_id: str, quality: int):
    with _video_lock:
        if _video_downloading.get(note_id):
            return
        _video_downloading[note_id] = True
        _video_progress[note_id] = 0.0
    threading.Thread(target=_download_video_bg, args=(note_id, quality), daemon=True).start()


def _serve_video_file(path: str, request: Request):
    """支持 HTTP Range 的 mp4 转发（<video> 拖动需要）。"""
    file_size = os.path.getsize(path)
    media = "video/mp4"
    rh = request.headers.get("range")
    if rh:
        m = re.match(r"bytes=(\d*)-(\d*)", rh)
        if m:
            try:
                start_s, end_s = m.group(1), m.group(2)
                if start_s:
                    start = int(start_s)
                    end = int(end_s) if end_s else file_size - 1
                else:
                    suffix = int(end_s)                     # -N 后缀
                    start = max(0, file_size - suffix)
                    end = file_size - 1
            except ValueError:
                start, end = 0, file_size - 1
            start = max(0, min(start, file_size - 1))
            end = max(start, min(end, file_size - 1))
            if start > end or start >= file_size:
                return Response(status_code=416, content="",
                                headers={"Content-Range": f"bytes */{file_size}"})
            length = end - start + 1

            def iter_range():
                with open(path, "rb") as f:
                    f.seek(start)
                    remaining = length
                    while remaining > 0:
                        chunk = f.read(min(1 << 20, remaining))
                        if not chunk:
                            break
                        remaining -= len(chunk)
                        yield chunk

            return StreamingResponse(
                iter_range(), status_code=206, media_type=media,
                headers={
                    "Content-Range": f"bytes {start}-{end}/{file_size}",
                    "Accept-Ranges": "bytes",
                    "Content-Length": str(length),
                },
            )
    return FileResponse(path, media_type=media, headers={"Accept-Ranges": "bytes"})


@router.get("/notes/{note_id}/video")
def note_video(note_id: str, request: Request, quality: int = 720):
    """返回视频文件（就绪）或 {status:downloading,progress}（下载中）。"""
    _entry_dir(note_id)  # 404 if 笔记不存在
    # ① 任务缓存优先：job 处理时的 video.mp4 已被 clean 转移进 videos 缓存（秒开）
    path = _video_path(note_id)
    if os.path.isfile(path):
        return _serve_video_file(path, request)
    # ② 任务目录残存文件（清理前后时序）
    job_video = os.path.join(config.WORKSPACE, note_id, "video.mp4")
    if os.path.isfile(job_video):
        vdir = _videos_dir()
        os.makedirs(vdir, exist_ok=True)
        try:
            os.replace(job_video, path)
            return _serve_video_file(path, request)
        except OSError:
            pass
    _start_download(note_id, quality)
    with _video_lock:
        dl = _video_downloading.get(note_id, False)
        pct = _video_progress.get(note_id, 0.0)
    if not dl and pct < 0:
        return JSONResponse({"ok": False, "status": "error", "message": "视频下载失败，请稍后重试"})
    return JSONResponse({"ok": False, "status": "downloading", "progress": round(pct, 1)})


_PLAYER_HTML = """<!doctype html>
<html><head><meta charset="utf-8"><style>
html,body{margin:0;height:100%;background:#0B101F;overflow:hidden;font-family:system-ui,"Microsoft YaHei",sans-serif}
video{width:100%;height:100%;display:block;background:#000;object-fit:contain}
#status{position:absolute;inset:0;display:flex;align-items:center;justify-content:center;font-size:13px;
  color:#9CA3AF;background:#111827;pointer-events:none}
#status.hidden{display:none}
#status.err{color:#F87171}
/* 自定义紧凑控制条：统一小按钮尺寸，避免原生控件在小窗口尺寸不符 */
#bar{position:absolute;left:0;right:0;bottom:0;height:26px;display:flex;align-items:center;gap:5px;
  padding:0 7px;box-sizing:border-box;background:linear-gradient(transparent,rgba(0,0,0,.75));color:#E5E7EB}
#bar.hidden{display:none}
#sp{flex:1 1 auto}
#pp,#pip{width:20px;height:20px;flex:0 0 auto;background:rgba(255,255,255,.16);border:none;border-radius:5px;
  color:#fff;font-size:11px;line-height:1;cursor:pointer;display:flex;align-items:center;justify-content:center;padding:0;margin:0}
#pp:hover,#pip:hover{background:rgba(255,255,255,.3)}
</style></head><body>
<video id="v" playsinline></video>
<div id="status">加载中…</div>
<div id="bar" class="hidden">
<button id="pp" title="播放/暂停">▶</button>
<span id="sp"></span>
<button id="pip" title="画中画">⧉</button>
</div>
<script>
const VID=document.getElementById('v'), ST=document.getElementById('status'), BAR=document.getElementById('bar'),
PP=document.getElementById('pp'), PIP=document.getElementById('pip');
const U="/api/notes/__NOTE_ID__/video";
let pendingSeek=null;
function setStatus(t,err){ST.style.display='flex';ST.textContent=t;ST.classList.toggle('err',!!err);}
function hideStatus(){ST.style.display='none';}
function upd(){PP.textContent=VID.paused?'▶':'❚❚';}
async function load(){
  for(let i=0;i<600;i++){
    try{
      const r=await fetch(U,{headers:{Range:'bytes=0-1'}});
      const ct=(r.headers.get('content-type')||'');
      if(r.status>=200&&r.status<300){
        if(/video|octet|mpeg|mp4/i.test(ct)){
          VID.src=U; hideStatus(); VID.load();
          return;
        }
        const j=await r.json().catch(()=>null);
        if(j&&j.status==='error'){ setStatus('视频下载失败 · 重试',true); return; }
        if(j&&j.status==='downloading'){ setStatus('下载中 '+Math.round(j.progress||0)+'%'); await new Promise(s=>setTimeout(s,2000)); continue; }
        if(j&&j.status==='ready'){ VID.src=U; hideStatus(); VID.load(); return; }
      }
    }catch(e){}
    await new Promise(s=>setTimeout(s,2000));
  }
  setStatus('加载超时',true);
}
VID.addEventListener('loadedmetadata',()=>{ BAR.classList.remove('hidden'); upd();
  if(pendingSeek!=null&&VID.duration){ VID.currentTime=Math.max(0,Math.min(pendingSeek,VID.duration)); pendingSeek=null; } });
VID.addEventListener('play',upd);VID.addEventListener('pause',upd);VID.addEventListener('ended',upd);
PP.addEventListener('click',()=>{ if(VID.paused){VID.play().catch(()=>{});}else{VID.pause();} });
PIP.addEventListener('click',()=>{ if(document.pictureInPictureElement){document.exitPictureInPicture();}else if(VID.requestPictureInPicture){VID.requestPictureInPicture().catch(()=>{});} });
window.seekTo=function(sec){ if(!isFinite(sec))return; if(VID.duration){ VID.currentTime=Math.max(0,Math.min(sec,VID.duration)); } else { pendingSeek=sec; } };
window.getTime=function(){ return VID.currentTime; };
load();
</script></body></html>"""


@router.get("/notes/{note_id}/video-status")
def note_video_status(note_id: str):
    """视频缓存状态（轻量，不触发下载）：cached=可直接播放，msg 说明来源。"""
    _entry_dir(note_id)  # 404 if 笔记不存在
    path = _video_path(note_id)
    job_video = os.path.join(config.WORKSPACE, note_id, "video.mp4")
    if os.path.isfile(path):
        return {"ok": True, "cached": True, "source": "cache"}
    if os.path.isfile(job_video):
        return {"ok": True, "cached": True, "source": "job", "moving": True}
    return {"ok": True, "cached": False, "source": "none"}


@router.get("/notes/{note_id}/player")
def note_player(note_id: str):
    """应用内播放器页面（同源，供 WebView2 加载用）。"""
    _entry_dir(note_id)
    return HTMLResponse(_PLAYER_HTML.replace("__NOTE_ID__", note_id))


# ---------------- 主题综述 ----------------

class OverviewReq(BaseModel):
    topic: str
    api_key: str | None = None
    base_url: str | None = None
    api_model: str | None = None


def _video_key(m: dict, st: dict) -> str:
    """视频唯一键：source 有 BV → BV；否则用标题归一（同标题视为同一视频）。"""
    src = str(m.get("source") or "") + str(st.get("source") or "")
    bv = re.search(r"BV[0-9A-Za-z]{10}", src)
    if bv:
        return "bv:" + bv.group(0)
    title = (st.get("title") or m.get("title") or "").strip()
    return "title:" + title[:24]


def _scan_structured(entries: list[dict]) -> list[tuple[dict, dict]]:
    """扫描历史，返回 [(meta, structured)]，按视频去重（同一视频只保留 1 份，取最新）。"""
    root = _history_root()
    by_key: dict[str, tuple[dict, dict]] = {}
    for m in entries:
        if not m:
            continue
        # kind 以目录 meta.json 为准（index.json 由壳维护，不含 kind）
        meta_file = _read_json(os.path.join(root, m["id"], "meta.json")) or m
        if meta_file.get("kind") == "summary":
            continue
        st = _read_json(os.path.join(root, m["id"], "structured.json")) or {}
        md = _read_text(os.path.join(root, m["id"], "result.md"))
        if not st and not md:
            continue
        key = _video_key(meta_file, st)
        cur = by_key.get(key)
        # 同视频冲突时保留创建时间更新的（重跑结果覆盖旧版）
        if cur is None or (meta_file.get("created_at") or 0) >= (cur[0].get("created_at") or 0):
            by_key[key] = (meta_file, st)
    return list(by_key.values())


def _match_topic(items: list[tuple[dict, dict]], topic: str, top: int = 6) -> list:
    """按主题匹配（不同视频去重后）：命中优先；不足 3 个时补最近的不同视频。"""
    scored = []
    for m, st in items:
        hay = " ".join([
            str(m.get("title") or ""), str(st.get("title") or ""),
            str(st.get("position") or ""), str(st.get("summary") or ""),
            " ".join(str(k) for k in (st.get("keywords") or [])),
            " ".join(str(k) for k in (m.get("tags") or [])),
        ]).lower()
        hit = topic.lower() in hay
        scored.append((hit, -(m.get("created_at") or 0), m, st))
    scored.sort()
    picked = [s for s in scored if s[0]][:top]
    if len(picked) < 3:
        rest = [s for s in scored if not s[0]][: max(0, 3 - len(picked))]
        picked += rest
    return [(m, st) for _, _, m, st in picked]


def _overview_prompt(topic: str, notes: list[tuple[dict, dict]]) -> str:
    """优化版综述 prompt：按主题聚合 + 交叉洞察 + 来源去重（用户 v2 规范）。"""
    blocks = []
    for m, st in notes:
        title = st.get("title") or m.get("title") or "未命名笔记"
        pos = st.get("position") or ""
        hl = st.get("highlights") or []
        tl = st.get("timeline") or []
        block = f"视频《{title}》\n定位：{pos}\n要点：{'; '.join(str(h) for h in hl[:6])}"
        if tl:
            tls = "; ".join(f"{t.get('time') or ''} {t.get('title') or ''}" for t in tl[:6])
            block += f"\n时间线：{tls}"
        blocks.append(block)
    return (
        "你是一个知识综述专家。任务：将多篇视频笔记整合成一篇有洞察的主题综述。\n"
        "以下笔记已按视频去重（同一视频只保留一份），每个《视频》块来自不同视频：\n\n"
        + "\n\n".join(blocks)
        + f"\n\n主题：{topic}\n"
        "## 硬性规则\n"
        "1. 按主题聚合，不按篇罗列：把所有视频的打散观点按知识点重新分组，每主题写综合后的观点，禁逐篇复述。主题 3-6 个。\n"
        "2. 必须有交叉洞察：分析观点间的关系（因果/递进/对比/矛盾）；无分歧则明说\"本组视频高度共识\"。\n"
        "3. 时间戳分工（重要）：核心观点正文内**禁止每句都带 [mm:ss]**——行内只保留极少数关键引用；每个主题段**末尾**集中标注 1-2 个主要来源，格式 `> 主要来源：[视频简称 mm:ss / mm:ss]`，同一视频同一时间点不重复。时间轴模块负责\"找得到\"，正文负责\"讲清楚\"。\n"
        "4. 全文 500-800 字；导言 1-2 句给核心共识，不说废话。\n"
        "## 输出结构\n"
        "## 导言\n## 核心观点（### 主题N：标题 + 综合观点 + 段末『主要来源』行）\n## 交叉洞察\n## 关键时间轴（精选 4-6 条：`- [视频简称 mm:ss] 摘要`，与正文不重复堆砌）\n## 来源（视频标题列表，同一视频一次）\n"
        "只输出 Markdown。"
    )


@router.post("/overview")
def create_overview(req: OverviewReq):
    """主题综述：不同视频的笔记 → LLM 按主题聚合整合成综述文档，存入知识库。

    同视频多版本先去重；全部来自同一视频时提示（不生成伪综述）。
    """
    topic = (req.topic or "").strip()
    if not topic:
        raise HTTPException(400, "主题不能为空")
    from .cleaner import _chat_text

    cfg = _ai_config(req)
    if not cfg.get("api_key"):
        raise HTTPException(400, "未配置 AI Key，请先到设置填写")

    entries = _entries()
    items = _scan_structured(entries)
    notes = _match_topic(items, topic)

    # 跨视频判定：去重后仍只有 1 个来源 → 提示（不硬生成）
    srcs = set(_video_key(m, st) for m, st in notes)
    if len(srcs) <= 1:
        one = notes[0][1].get("title") or notes[0][0].get("title") or "该视频"
        raise HTTPException(
            400,
            f"匹配到的笔记均来自同一视频《{one}》——"
            "建议先在知识库积累多个不同视频，或换个更宽的主题。",
        )

    try:
        md = _chat_text(
            cfg,
            "你是严谨的知识综述专家，用中文输出结构清晰的 Markdown。",
            _overview_prompt(topic, notes),
            temperature=0.5, max_tokens=2600, timeout=300,
        )
    except Exception as e:
        raise HTTPException(500, f"综述生成失败：{e}")

    # 结构化结果：position=导言，highlights=各篇观点首句（供 E 卡顶部）
    md_lines = [ln.strip() for ln in md.splitlines()]
    position = ""
    for i, ln in enumerate(md_lines):
        if ln.startswith("## 导言"):
            for j in range(i + 1, min(i + 4, len(md_lines))):
                if md_lines[j]:
                    position = md_lines[j].strip(" #*")[:120]
                    break
            break
    hl = []
    for ln in md_lines:
        # 「核心观点」下的 ### 主题标题 → E 卡核心结论预览
        if ln.startswith("### ") and len(hl) < 5:
            hl.append(ln[4:].strip()[:60])
        elif ln.startswith("**《") and "**" in ln[3:] and len(hl) < 5:
            hl.append(ln.strip(" *")[:60])

    note_id = uuid.uuid4().hex[:8]
    d = os.path.join(_history_root(), note_id)
    os.makedirs(d, exist_ok=True)
    ts = int(time.time())
    meta = {
        "id": note_id, "kind": "summary",
        "title": f"《{topic}》主题综述",
        "source": f"{len(notes)} 篇笔记",
        "date": time.strftime("%Y-%m-%d"), "created_at": ts,
        "platform": "other", "category": "indigo",
        "tags": [topic, "综述", f"{len(notes)} 篇"],
        "series": None,
    }
    st = {
        "mode": "structured", "title": meta["title"], "position": position,
        "summary_md": md, "summary": position, "highlights": hl,
        "keywords": [topic, "综述"], "timeline": [], "qa": [], "glossary": [],
        "mindmap": {"root": "", "children": []},
    }
    with open(os.path.join(d, "meta.json"), "w", encoding="utf-8") as f:
        json.dump(meta, f, ensure_ascii=False, indent=1)
    with open(os.path.join(d, "result.md"), "w", encoding="utf-8") as f:
        f.write(f"---\ntitle: {meta['title']}\nkind: summary\nsource: {meta['source']}\ntags: {topic}, 综述\ncreated_at: {ts}\n---\n\n{md}")
    with open(os.path.join(d, "structured.json"), "w", encoding="utf-8") as f:
        json.dump(st, f, ensure_ascii=False, indent=1)

    # 更新索引（结构不一致时静默重建）
    root = _history_root()
    idx = _read_json(os.path.join(root, "index.json"))
    if not isinstance(idx, list):
        idx = [e for e in _entries() if isinstance(e, dict)]
    idx = [e for e in idx if not (isinstance(e, dict) and e.get("id") == note_id)]
    idx.insert(0, meta)
    try:
        with open(os.path.join(root, "index.json"), "w", encoding="utf-8") as f:
            json.dump(idx, f, ensure_ascii=False)
    except OSError:
        pass

    return {"ok": True, "note_id": note_id, "title": meta["title"], "count": len(notes)}
