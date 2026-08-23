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
import json
import os
import re
import time

import httpx
from fastapi import APIRouter, HTTPException
from fastapi.responses import FileResponse
from pydantic import BaseModel

from . import cost_est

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
            key = f"n:{n['id']}"
        if key not in dedup:
            dedup[key] = n
    notes = list(dedup.values())
    return {"ok": True, "notes": notes}


# ---------------- 详情 ----------------

def _doc_flow(md: str) -> list[dict]:
    """人读层 markdown → 文档流块（type: heading/para/bullet/code；time 可跳转视频）。

    跳过文首 YAML front-matter 区域（第一对 --- 之间），避免 title:/source: 等
    元数据行被当成正文段落渲染。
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
    for raw in lines[start:]:
        s = raw.strip()
        if not s:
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
        if s.startswith("#"):
            t = re.sub(r"^#+\s*", "", s)
            blocks.append({"type": "heading", "text": t})
            continue
        if re.match(r"^[\u2600-\u27BF\u2B00-\u2BFF\uFE0F\u2B50\uD83C-\uD83E][\s\S]*", s) and len(s) < 40:
            blocks.append({"type": "heading", "text": re.sub(r"^[\u2600-\u27BF\u2B00-\u2BFF\uFE0F\u2B50\uD83C-\uD83E]+[ \t]*", "", s)})
            continue
        time_m = _MMSS.search(s)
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
    total = max(int((members[0]["series"] or {}).get("total") or len(members)), len(members))
    pages = []
    for c in sorted(members, key=lambda x: int(x["series"].get("page") or 0)):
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
