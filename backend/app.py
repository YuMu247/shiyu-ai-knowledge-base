"""FastAPI app: expose the full pipeline as background jobs with progress polling."""
import os
import queue
import re
import shutil
import threading
import uuid
import json

from fastapi import FastAPI, UploadFile, File, Form, HTTPException
from fastapi.responses import FileResponse, JSONResponse, Response
from fastapi.staticfiles import StaticFiles
from pydantic import BaseModel

from . import config
from .downloader import download_and_prepare
from . import transcriber

config.add_dll_dirs()

app = FastAPI(title="视频转文字", version="1.0")

# 知识库工作台 API（/api/notes、/api/notes/{id}、/api/notes/{id}/ask、/api/series/{sid}/overview）
from .notes import router as notes_router  # noqa: E402

app.include_router(notes_router)

# 封面缓存静态服务（/covers/<bvid>.jpg）
app.mount("/covers", StaticFiles(directory=config.COVERS_DIR), name="covers")

# static: frontend + frames
FRONTEND = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "frontend")


@app.get("/frames/{task_id}/{filename}")
async def serve_frame(task_id: str, filename: str):
    """Serve a keyframe image from a task's frames subdirectory.

    URL shape matches extract_frames() -> /frames/<task_id>/frame_N.jpg
    """
    import os.path
    from fastapi.responses import FileResponse
    candidates = [
        os.path.join(config.WORKSPACE, task_id, "frames", filename),
        os.path.join(config.FRAMES_DIR, task_id, filename),
    ]
    for p in candidates:
        if os.path.isfile(p):
            return FileResponse(p)
    raise HTTPException(404, "frame not found")

# ---------------- job store ----------------
JOBS = {}            # job_id -> dict
JOBS_LOCK = threading.Lock()
MODEL = None
MODEL_LOCK = threading.Lock()

# 全局串行任务队列:所有 URL 任务按提交顺序排队执行(分P批量=依次入队自然排队)。
# 本地 whisper + GPU 不适合并行,串行也保证「一键分P总结」按 P 顺序产出。
JOB_QUEUE = queue.Queue()


def _queue_worker():
    while True:
        job_id = JOB_QUEUE.get()
        try:
            with JOBS_LOCK:
                job = JOBS.get(job_id)
            if not job:
                continue
            run_job(job_id, job["url"], job["language"])
        except Exception:
            import traceback
            traceback.print_exc()
        finally:
            JOB_QUEUE.task_done()


threading.Thread(target=_queue_worker, daemon=True, name="job-queue-worker").start()


def _api_config(api_key, base_url, api_model, style_prompt, temperature, max_tokens, vision, vision_provider):
    """构造任务携带的 AI 配置块(单任务与批量任务共用)。"""
    return {
        "api_key": api_key,
        "base_url": base_url,
        "model": api_model,
        "style_prompt": style_prompt,
        "temperature": temperature,
        "max_tokens": max_tokens,
        "vision": vision,
        "vision_provider": vision_provider,
    }


def _with_page(url: str, index: int) -> str:
    """给链接追加 ?p=N(已有 query 则 &p=N)。"""
    return f"{url}&p={index}" if "?" in url else f"{url}?p={index}"


def _cache_cover(info: dict) -> None:
    """把 B站封面下载到本地缓存（covers/<bvid>.jpg），失败静默（卡片用渐变兜底）。"""
    pic = (info.get("pic") or "").strip()
    bvid = info.get("bvid") or ""
    if not pic or not bvid:
        return
    if pic.startswith("//"):
        pic = "https:" + pic
    elif not pic.startswith("http"):
        pic = "https:" + pic
    dest = os.path.join(config.COVERS_DIR, f"{bvid}.jpg")
    if os.path.isfile(dest):
        return
    try:
        import httpx
        r = httpx.get(pic, timeout=20)
        if r.status_code == 200 and r.content:
            with open(dest, "wb") as f:
                f.write(r.content)
    except Exception:
        pass


def get_model():
    global MODEL
    with MODEL_LOCK:
        if MODEL is None:
            print("loading whisper model…")
            MODEL = transcriber.load_model("large-v3")
            print("model loaded")
        return MODEL


class NewJob(BaseModel):
    url: str | None = None
    language: str = "zh"
    api_key: str | None = None
    base_url: str | None = None
    api_model: str | None = None
    do_ai_clean: bool = True
    style_prompt: str | None = None
    temperature: float | None = None
    max_tokens: int | None = None
    vision: bool | None = None               # True=强制开 / False=强制关 / None=自动探测
    vision_provider: str | None = None       # "api"=LLM 多模态（DeepSeek 原生视觉）


@app.get("/api/health")
def health():
    """Health check used by the frontend to detect backend availability."""
    return {"ok": True, "status": "alive"}


class ResolveReq(BaseModel):
    url: str


@app.post("/api/resolve")
def resolve_video(payload: ResolveReq):
    """解析视频链接：返回封面、标题、数据条、简介、分P列表，供前端渲染信息卡片与剧集列表。

    仅解析元信息，不下载、不转录。
    """
    from . import bilibili_api as bk
    url = payload.url.strip()
    if not url:
        raise HTTPException(400, "请提供视频链接")

    # B 站优先走官方 API
    if bk.parse_bvid(url):
        info = bk.get_video_info(url)
        if info:
            _cache_cover(info)
            pages = []
            for i, pg in enumerate(info.get("pages") or [], start=1):
                pages.append({
                    "index": i,
                    "cid": pg.get("cid"),
                    "part": pg.get("part") or f"第 {i} 集",
                    "duration": pg.get("duration", 0),
                })
            stat = info.get("stat") or {}
            return {
                "platform": "bilibili",
                "bvid": info["bvid"],
                "title": info.get("title", ""),
                "pic": info.get("pic", ""),
                "desc": (info.get("desc") or "")[:200],
                "owner": info.get("owner", ""),
                "duration": info.get("duration", 0),
                "stat": {
                    "view": stat.get("view", 0),
                    "danmaku": stat.get("danmaku", 0),
                    "reply": stat.get("reply", 0),
                    "like": stat.get("like", 0),
                    "coin": stat.get("coin", 0),
                    "favorite": stat.get("favorite", 0),
                    "share": stat.get("share", 0),
                },
                "pages": pages,
            }

    # 非 B 站（抖音等）：尝试用 yt-dlp 解析元信息
    try:
        from yt_dlp import YoutubeDL
        with YoutubeDL({"quiet": True, "no_warnings": True}) as ydl:
            info = ydl.extract_info(url, download=False)
        return {
            "platform": "other",
            "title": info.get("title", "视频"),
            "pic": info.get("thumbnail", ""),
            "desc": (info.get("description") or "")[:200],
            "owner": info.get("uploader", ""),
            "duration": info.get("duration", 0),
            "stat": {},
            "pages": [{"index": 1, "cid": None, "part": info.get("title", "视频"), "duration": info.get("duration", 0)}],
        }
    except Exception as e:
        raise HTTPException(502, f"解析失败：{e}")


class CostEstimateReq(BaseModel):
    durations: list[float] = []
    api_key: str | None = None
    base_url: str | None = None
    api_model: str | None = None
    vision: bool | None = None
    vision_provider: str | None = None


@app.post("/api/jobs/cost-estimate")
def cost_estimate(payload: CostEstimateReq):
    """估算一次/批量 AI 清洗的 token 费用(DeepSeek 峰谷定价,人民币)。

    供前端在开始总结前显示「预计 ¥X」确认;转录后的真实字数会低估,
    这里统一按时长估算(中文语速 4 字/秒)。
    """
    from . import cost_est
    api_cfg = _api_config(payload.api_key, payload.base_url, payload.api_model,
                          None, None, None, payload.vision, payload.vision_provider)
    model = api_cfg.get("model") or "deepseek-v4-flash"
    est = cost_est.estimate_jobs_cost(model, payload.durations or [], payload.vision)
    est["peak_hours"] = "9:00-12:00 / 14:00-18:00"
    est["note"] = "估算基于时长经验系数,实际以用量为准"
    return {"ok": True, "est": est}


@app.post("/api/jobs")
def create_job(payload: NewJob):
    if not payload.url:
        raise HTTPException(400, "请提供视频链接")
    job_id = uuid.uuid4().hex[:12]
    task_dir = os.path.join(config.WORKSPACE, job_id)
    os.makedirs(task_dir, exist_ok=True)
    with JOBS_LOCK:
        JOBS[job_id] = {
            "id": job_id,
            "status": "pending",
            "progress": 0.0,
            "msg": "排队中",
            "title": "",
            "url": payload.url,
            "markdown": None,
            "srt": None,
            "frames": [],
            "dir": task_dir,
            "api_config": _api_config(payload.api_key, payload.base_url, payload.api_model,
                                      payload.style_prompt, payload.temperature,
                                      payload.max_tokens, payload.vision, payload.vision_provider),
            "language": payload.language,
            # 分P系列信息(批量任务预填;单任务由 run_job 按 ?p=N 推导)
            "batch_id": None,
            "series_title": None,
            "bvid": None,
            "page_index": None,
            "part": None,
            "page_count": None,
        }
    JOB_QUEUE.put(job_id)
    return {"job_id": job_id}


class BatchPage(BaseModel):
    index: int
    cid: int | None = None
    part: str = ""


class BatchReq(BaseModel):
    url: str
    title: str | None = None
    bvid: str | None = None
    pages: list[BatchPage]
    language: str = "zh"
    api_key: str | None = None
    base_url: str | None = None
    api_model: str | None = None
    do_ai_clean: bool = True
    style_prompt: str | None = None
    temperature: float | None = None
    max_tokens: int | None = None
    vision: bool | None = None
    vision_provider: str | None = None


@app.post("/api/jobs/batch")
def create_batch(payload: BatchReq):
    """一键分P总结:为所选分P各建一个任务,共享 batch_id,按顺序排队执行。

    返回 batch_id 与 jobs 列表(前端轮询 GET /api/batches/{batch_id} 查看进度)。
    """
    if not payload.url.strip() or not payload.pages:
        raise HTTPException(400, "请提供视频链接与分P列表")
    batch_id = uuid.uuid4().hex[:12]
    base = payload.url.strip()
    api_cfg = _api_config(payload.api_key, payload.base_url, payload.api_model,
                          payload.style_prompt, payload.temperature,
                          payload.max_tokens, payload.vision, payload.vision_provider)
    total = len(payload.pages)
    series_title = (payload.title or "").strip() or None
    bvid = (payload.bvid or "").strip() or None
    jobs = []
    for pg in payload.pages:
        job_id = uuid.uuid4().hex[:12]
        task_dir = os.path.join(config.WORKSPACE, job_id)
        os.makedirs(task_dir, exist_ok=True)
        part = (pg.part or "").strip() or f"第 {pg.index} 集"
        with JOBS_LOCK:
            JOBS[job_id] = {
                "id": job_id,
                "status": "pending",
                "progress": 0.0,
                "msg": "排队中",
                "title": "",
                "url": _with_page(base, pg.index),
                "markdown": None,
                "srt": None,
                "frames": [],
                "dir": task_dir,
                "api_config": api_cfg,
                "language": payload.language,
                "batch_id": batch_id,
                "series_title": series_title,
                "bvid": bvid,
                "page_index": pg.index,
                "part": part,
                "page_count": total,
            }
        JOB_QUEUE.put(job_id)
        jobs.append({"job_id": job_id, "index": pg.index, "part": part})
    return {"batch_id": batch_id, "jobs": jobs}


@app.get("/api/batches/{batch_id}")
def batch_status(batch_id: str):
    """批量任务进度:各分P的状态/进度/标题(按 P 序号排序)。"""
    with JOBS_LOCK:
        items = [j for j in JOBS.values() if j.get("batch_id") == batch_id]
    items.sort(key=lambda j: j.get("page_index") or 0)
    return {
        "batch_id": batch_id,
        "jobs": [{
            "job_id": j["id"],
            "index": j.get("page_index"),
            "part": j.get("part") or "",
            "status": j.get("status"),
            "progress": j.get("progress") or 0,
            "msg": j.get("msg") or "",
            "title": j.get("title") or "",
        } for j in items],
    }


@app.post("/api/jobs/upload")
async def upload_job(
    file: UploadFile = File(...),
    language: str = Form("zh"),
    api_key: str = Form(None),
    base_url: str = Form(None),
    api_model: str = Form(None),
):
    """Create a job from an uploaded video file (skips Bilibili download)."""
    job_id = uuid.uuid4().hex[:12]
    task_dir = os.path.join(config.WORKSPACE, job_id)
    os.makedirs(task_dir, exist_ok=True)

    # save uploaded file as video.mp4 (or its extension)
    ext = os.path.splitext(file.filename or "")[1] or ".mp4"
    video_path = os.path.join(task_dir, f"video{ext}")
    with open(video_path, "wb") as out:
        while True:
            chunk = await file.read(1 << 20)
            if not chunk:
                break
            out.write(chunk)

    with JOBS_LOCK:
        JOBS[job_id] = {
            "id": job_id,
            "status": "pending",
            "progress": 0.0,
            "msg": "排队中",
            "title": file.filename or "本地视频",
            "url": "",
            "markdown": None,
            "srt": None,
            "frames": [],
            "dir": task_dir,
            "api_config": {
                "api_key": api_key,
                "base_url": base_url,
                "model": api_model,
            },
            "language": language,
        }

    t = threading.Thread(target=run_upload_job, args=(job_id, video_path, language), daemon=True)
    t.start()
    return {"job_id": job_id}


def _make_partial_callback(job_id):
    """构造实时字幕回调：累积最近 60 段文本写入 job.partial，供前端滚动显示。"""
    parts = []

    def on_segment(text):
        parts.append(text)
        set_state(job_id, partial="\n".join(parts[-60:]))

    return on_segment


def run_upload_job(job_id, video_path, language):
    """Pipeline for an uploaded local file: extract audio -> transcribe -> diarize -> clean."""
    def progress(msg, pct):
        set_state(job_id, msg=msg, progress=round(pct, 3))

    on_segment = _make_partial_callback(job_id)

    from .downloader import _extract_audio, extract_frames
    try:
        set_state(job_id, status="running", msg="提取音频…")
        task_dir = JOBS[job_id]["dir"]
        audio_path = os.path.join(task_dir, "audio.wav")
        _extract_audio(video_path, audio_path)

        progress("抽取关键帧…", 0.15)
        frames = extract_frames(video_path, task_dir, n=5)
        set_state(job_id, frames=frames)

        progress("正在加载 whisper 模型（首次约 1-2 分钟）…", 0.3)
        model = get_model()
        segs = transcriber.transcribe(model, audio_path, language,
                                      lambda m, f: progress(m, 0.35 + 0.25 * f),
                                      on_segment=on_segment)
        segs = transcriber.diarize(segs, audio_path, lambda m, f: progress(m, 0.6 + 0.12 * f))

        # 持久化 segs，供「重新解析总结」跳过转录直接复用（原子写，避免中断损坏）
        _seg_tmp = os.path.join(task_dir, "segments.json.tmp")
        with open(_seg_tmp, "w", encoding="utf-8") as f:
            json.dump(segs, f, ensure_ascii=False)
        os.replace(_seg_tmp, os.path.join(task_dir, "segments.json"))

        srt = transcriber.make_srt(segs)
        set_state(job_id, srt=srt)
        with open(os.path.join(task_dir, "transcript_raw.srt"), "w", encoding="utf-8") as f:
            f.write(srt)

        result = transcriber.clean_with_ai(segs, JOBS[job_id]["api_config"], progress)
        set_state(job_id, structured=result)

        # 章节对齐关键帧 + 画面增强
        _enrich_and_apply(job_id, task_dir, result, video_path, progress)

        progress("生成 Markdown…", 0.99)
        md = transcriber_md(JOBS[job_id]["title"], "", result)

        with open(os.path.join(task_dir, "transcript.md"), "w", encoding="utf-8") as f:
            f.write(md)
        cleaned_srt = make_srt_from_chapters(result.get("chapters") or [])
        with open(os.path.join(task_dir, "cleaned.srt"), "w", encoding="utf-8") as f:
            f.write(cleaned_srt)

        set_state(job_id, status="done", progress=1.0, msg="完成", markdown=md)
    except Exception as e:
        import traceback
        traceback.print_exc()
        set_state(job_id, status="error", msg=f"出错了：{e}")
    finally:
        try:
            n = clean_task_cache(JOBS[job_id]["dir"])
            if n:
                print(f"[cleanup] job {job_id}: removed {n} intermediate file(s)")
        except Exception:
            pass


def set_state(job_id, **kw):
    with JOBS_LOCK:
        JOBS[job_id].update(kw)


# 中间产物文件名：视频/音频/下载残留（保留 md/srt/frames）
INTERMEDIATE = {"video.mp4", "video.mkv", "video.webm", "audio.wav",
                "video_part.mp4", "audio_part.m4a"}


def clean_task_cache(task_dir):
    """Delete intermediate media files in a task dir (keep md/srt/frames)。
    video.mp4 不删：转移到全局视频缓存 videos/<task_id>.mp4，供应用内播放器秒开。"""
    if not os.path.isdir(task_dir):
        return 0
    removed = 0
    task_id = os.path.basename(task_dir)
    for name in os.listdir(task_dir):
        # yt-dlp 也产出 video.f<id>.mp4 等形式，前缀 video./audio.
        if name in INTERMEDIATE or name.startswith("video.") or name.startswith("audio."):
            p = os.path.join(task_dir, name)
            try:
                if os.path.isfile(p):
                    # 主视频 → 转移缓存（幂等：已存在则跳过）
                    if name in ("video.mp4", "video.mkv", "video.webm"):
                        vdir = os.path.join(config.WORKSPACE, "videos")
                        os.makedirs(vdir, exist_ok=True)
                        dest = os.path.join(vdir, f"{task_id}.mp4")
                        if not os.path.isfile(dest):
                            os.replace(p, dest)
                        else:
                            os.remove(p)
                    else:
                        os.remove(p)
                    removed += 1
            except OSError:
                pass
    return removed


def clean_all_cache():
    """Remove intermediate media from the whole workspace (all finished tasks).

    Scans the workspace dir; a task is considered safe to clean when it's not
    currently running (its folder has a transcript.md) or it's a known done/error
    in-memory job. Returns freed file count.
    """
    total = 0
    workspace = config.WORKSPACE
    if os.path.isdir(workspace):
        for name in os.listdir(workspace):
            d = os.path.join(workspace, name)
            if not os.path.isdir(d):
                continue
            # skip folders without output (still running/downloading)
            if not os.path.isfile(os.path.join(d, "transcript.md")):
                continue
            total += clean_task_cache(d)
    # also clean in-memory done/error jobs not covered above
    with JOBS_LOCK:
        dirs = [j.get("dir") for j in JOBS.values()
                if j.get("status") in ("done", "error") and j.get("dir")]
    for d in dirs:
        total += clean_task_cache(d)
    return total


def _series_meta(job_id, url):
    """分P系列信息:批量任务直接携带;单任务仅在链接带 ?p=N 时从 API 推导。"""
    with JOBS_LOCK:
        job = JOBS.get(job_id) or {}
    if job.get("series_title"):
        return {
            "title": job["series_title"],
            "bvid": job.get("bvid") or "",
            "page": job.get("page_index") or 1,
            "part": job.get("part"),
            "total": job.get("page_count") or 1,
        }
    if not re.search(r"[?&]p=\d+", url or ""):
        return None
    from . import bilibili_api as bk
    try:
        if not bk.parse_bvid(url):
            return None
        info = bk.get_video_info(url)
        if info and (info.get("page_count") or 1) > 1:
            return {
                "title": info.get("title") or "",
                "bvid": info.get("bvid") or "",
                "page": info.get("page_index") or 1,
                "part": info.get("part"),
                "total": info.get("page_count") or 1,
            }
    except Exception:
        pass
    return None


def _series_md(job_id):
    """任务的分P系列信息 → 写入笔记 frontmatter 的 series 字段(无则 None)。"""
    with JOBS_LOCK:
        job = JOBS.get(job_id) or {}
    if not job.get("series_title"):
        return None
    out = {
        "series_id": job.get("bvid") or "",
        "series_title": job.get("series_title") or "",
        "series_page": job.get("page_index") or 1,
        "series_page_title": job.get("part") or "",
        "series_total": job.get("page_count") or 1,
    }
    return {k: v for k, v in out.items() if v is not None and v != ""}


def run_job(job_id, url, language):
    def progress(msg, pct):
        set_state(job_id, msg=msg, progress=round(pct, 3))

    on_segment = _make_partial_callback(job_id)

    try:
        set_state(job_id, status="running", msg="开始下载…")
        task_dir = JOBS[job_id]["dir"]
        media = download_and_prepare(url, task_dir, progress)
        # 分P系列:标题带 P 序号,并记录系列元数据(供笔记 frontmatter 与知识库合并)
        title = media["title"]
        series = _series_meta(job_id, url)
        if series:
            pi = series["page"]
            part = (series.get("part") or f"第 {pi} 集").strip()
            title = f"{series['title']} · P{pi} {part}"
            set_state(job_id, series_title=series["title"], bvid=series["bvid"],
                      page_index=pi, part=part, page_count=series["total"])
        set_state(job_id, title=title, frames=media["frames"])

        pre_transcript = media.get("pre_transcript")
        if pre_transcript:
            # transcribed from official subtitles — no model needed
            segs = transcriber.transcribe(
                None, None, language, lambda m, f: progress(m, 0.6 + 0.15 * f),
                pre_transcript=pre_transcript, on_segment=on_segment)
        else:
            progress("正在加载 whisper 模型（首次约 1-2 分钟）…", 0.55)
            model = get_model()
            segs = transcriber.transcribe(model, media["audio"], language,
                                          lambda m, f: progress(m, 0.6 + 0.15 * f),
                                          on_segment=on_segment)
        segs = transcriber.diarize(segs, media["audio"], lambda m, f: progress(m, 0.75 + 0.07 * f))

        # 持久化 segs，供「重新解析总结」跳过转录直接复用（原子写，避免中断损坏）
        _seg_tmp = os.path.join(task_dir, "segments.json.tmp")
        with open(_seg_tmp, "w", encoding="utf-8") as f:
            json.dump(segs, f, ensure_ascii=False)
        os.replace(_seg_tmp, os.path.join(task_dir, "segments.json"))

        srt = transcriber.make_srt(segs)
        set_state(job_id, srt=srt)
        srt_path = os.path.join(task_dir, "transcript_raw.srt")
        with open(srt_path, "w", encoding="utf-8") as f:
            f.write(srt)

        result = transcriber.clean_with_ai(segs, JOBS[job_id]["api_config"], progress)
        # 保存结构化结果（供前端渲染摘要卡片/思维导图/时间轴）
        set_state(job_id, structured=result)

        # 章节对齐关键帧 + 画面增强（视频尚未被清理，趁现在抽帧）
        _enrich_and_apply(job_id, task_dir, result, media.get("video"), progress)

        progress("生成 Markdown…", 0.99)
        md = transcriber_md(title, url, result, series=_series_md(job_id))

        # cleaned SRT from chapters (one cue per chapter)
        cleaned_srt = make_srt_from_chapters(result.get("chapters") or [])
        with open(os.path.join(task_dir, "cleaned.srt"), "w", encoding="utf-8") as f:
            f.write(cleaned_srt)

        md_path = os.path.join(task_dir, "transcript.md")
        with open(md_path, "w", encoding="utf-8") as f:
            f.write(md)

        set_state(job_id, status="done", progress=1.0, msg="完成", markdown=md)
    except Exception as e:
        import traceback
        traceback.print_exc()
        set_state(job_id, status="error", msg=f"出错了：{e}")
    finally:
        # 自动清理中间缓存（视频/音频），保留 md/srt/frames 成果
        try:
            n = clean_task_cache(JOBS[job_id]["dir"])
            if n:
                print(f"[cleanup] job {job_id}: removed {n} intermediate file(s)")
        except Exception:
            pass


def make_srt_from_chapters(chapters):
    lines = []
    for i, c in enumerate(chapters, 1):
        lines.append(str(i))
        lines.append(f"{transcriber.fmt(c['start'])} --> {transcriber.fmt(c['end'])}")
        lines.append(f"[{c.get('title', '')}] {c['text']}")
        lines.append("")
    return "\n".join(lines)


def _chapter_frames(video_path, task_dir, result):
    """按章节抽关键帧（章节起点 + 30s，最多 12 章），并把帧时间落盘供重新解析复用。

    返回 [(本地路径, mmss)]；video 已不存在时返回 []。
    """
    from .downloader import extract_frames_at
    chapters = result.get("chapters") or []
    if not chapters:
        return []
    times = []
    for c in chapters[:12]:
        st = float(c.get("start") or 0)
        en = float(c.get("end") or st)
        times.append(st + min(30.0, max(0.0, (en - st) * 0.4)))
    frames = extract_frames_at(video_path, task_dir, times)
    if frames:
        try:
            with open(os.path.join(task_dir, "frames_times.json"), "w", encoding="utf-8") as f:
                json.dump([t for _, t in frames], f, ensure_ascii=False)
        except OSError:
            pass
    return frames


def _load_frame_times(task_dir):
    """读取章节帧时间列表（供重新解析总结复用）；帧文件缺失时剔除。"""
    try:
        with open(os.path.join(task_dir, "frames_times.json"), "r", encoding="utf-8") as f:
            times = json.load(f)
    except (OSError, ValueError):
        return []
    frames = []
    for i, t in enumerate(times, 1):
        p = os.path.join(task_dir, "frames", f"frame_c{i}.jpg")
        if os.path.isfile(p):
            frames.append((p, str(t)))
    return frames


def _enrich_and_apply(job_id, task_dir, result, video_path, progress):
    """章节帧抽取 + 画面增强 + 回写 job.frames。返回最终 frames URL 列表。"""
    api_config = JOBS[job_id]["api_config"]
    chapter_frames = _chapter_frames(video_path, task_dir, result) if video_path else []
    if not chapter_frames:
        chapter_frames = _load_frame_times(task_dir)
    if chapter_frames:
        frames, _vision = transcriber.enrich(result, chapter_frames, api_config, progress)
        urls = [f"/frames/{job_id}/{os.path.basename(p)}" for p, _ in frames]
        set_state(job_id, frames=urls)
        return urls
    return JOBS[job_id].get("frames") or []


def transcriber_md(title, url, result, series=None):
    from .markdown_builder import build_md
    return build_md(title, url, result, series=series)


class RecleanReq(BaseModel):
    """重新 AI 清洗的请求：仅携带要覆盖的 API 配置（None 表示沿用旧值）。"""
    api_key: str | None = None
    base_url: str | None = None
    api_model: str | None = None
    style_prompt: str | None = None
    temperature: float | None = None
    max_tokens: int | None = None
    vision: bool | None = None
    vision_provider: str | None = None


def run_reclean(job_id):
    """只重新跑 AI 清洗（跳过下载/转录），复用已持久化的 segments.json。"""
    def progress(msg, pct):
        set_state(job_id, msg=msg, progress=round(pct, 3))

    try:
        # 清掉上次转录的实时字幕，避免「重新解析总结」时前端重复滚动旧字幕。
        set_state(job_id, status="running", msg="重新解析总结…", partial=None)
        with JOBS_LOCK:
            job = JOBS[job_id]
            task_dir = job["dir"]
            api_config = job["api_config"]
            title = job["title"]
            url = job.get("url", "")

        segs_path = os.path.join(task_dir, "segments.json")
        if not os.path.isfile(segs_path):
            raise RuntimeError("未找到已转录文本（segments.json），请重新转录后再试")
        with open(segs_path, "r", encoding="utf-8") as f:
            segs = json.load(f)

        result = transcriber.clean_with_ai(segs, api_config, progress)
        set_state(job_id, structured=result)

        # 画面增强：视频中间文件已被清理，复用已落盘的章节帧（frames_times.json）
        _enrich_and_apply(job_id, task_dir, result, None, progress)

        progress("生成 Markdown…", 0.99)
        md = transcriber_md(title, url, result, series=_series_md(job_id))
        cleaned_srt = make_srt_from_chapters(result.get("chapters") or [])
        with open(os.path.join(task_dir, "cleaned.srt"), "w", encoding="utf-8") as f:
            f.write(cleaned_srt)
        with open(os.path.join(task_dir, "transcript.md"), "w", encoding="utf-8") as f:
            f.write(md)
        set_state(job_id, status="done", progress=1.0, msg="完成", markdown=md)
    except Exception as e:
        import traceback
        traceback.print_exc()
        set_state(job_id, status="error", msg=f"出错了：{e}")


@app.post("/api/jobs/{job_id}/reclean")
def reclean_job(job_id: str, payload: RecleanReq):
    """对已转录完成的 job 重新 AI 清洗：跳过下载/转录，直接复用 segments.json。

    异步执行：立即返回 job_id，前端轮询 /api/jobs/{job_id} 获取新结果。
    """
    with JOBS_LOCK:
        job = JOBS.get(job_id)
    if not job:
        raise HTTPException(404, "任务不存在（后端可能已重启，请重新转录）")
    if not os.path.isfile(os.path.join(job["dir"], "segments.json")):
        raise HTTPException(404, "未找到已转录文本，无法重新解析")
    # 合并新配置：非 None 字段覆盖旧值，None 沿用旧值
    updates = {k: v for k, v in payload.dict().items() if v is not None}
    # 契约字段名 api_model → 内部存储键 model（create_job/upload_job 与 cleaner 均用 "model"）
    if "api_model" in updates:
        updates["model"] = updates.pop("api_model")
    with JOBS_LOCK:
        JOBS[job_id]["api_config"].update(updates)
    t = threading.Thread(target=run_reclean, args=(job_id,), daemon=True)
    t.start()
    return {"job_id": job_id}


@app.get("/api/jobs/{job_id}")
def get_job(job_id: str):
    with JOBS_LOCK:
        job = JOBS.get(job_id)
    if not job:
        raise HTTPException(404, "任务不存在")
    return {
        "id": job["id"],
        "status": job["status"],
        "progress": job["progress"],
        "msg": job["msg"],
        "title": job["title"],
        "frames": job["frames"],
        "markdown": job["markdown"],
        "srt": job["srt"],
        "structured": job.get("structured"),
        "partial": job.get("partial"),
    }


@app.delete("/api/jobs/cleanup")
def cleanup_all():
    """Manually remove intermediate media from all done/error jobs."""
    n = clean_all_cache()
    return {"ok": True, "removed": n}


@app.get("/api/jobs/{job_id}/markdown")
def get_markdown(job_id: str):
    with JOBS_LOCK:
        job = JOBS.get(job_id)
    if not job or not job["markdown"]:
        raise HTTPException(404, "尚未生成")
    return FileResponse(
        os.path.join(job["dir"], "transcript.md"),
        filename="transcript.md",
        media_type="text/markdown; charset=utf-8",
    )


@app.get("/api/jobs/{job_id}/srt")
def get_srt(job_id: str):
    with JOBS_LOCK:
        job = JOBS.get(job_id)
    if not job or not job["srt"]:
        raise HTTPException(404, "尚未生成")
    return FileResponse(
        os.path.join(job["dir"], "transcript_raw.srt"),
        filename="transcript_raw.srt",
        media_type="application/x-subrip; charset=utf-8",
    )


def _resolve_lark_cli():
    """定位 lark-cli 命令（返回可直接放进 shell 的带引号命令字符串）。

    优先「绝对 node + run.js」直跑（不依赖 lark-cli.cmd 内部的 PATH 解析，
    最稳）；其次 npm 全局 lark-cli.cmd；最后 PATH 上的 lark-cli。
    """
    from . import nodetools
    npm = nodetools.npm_dir()
    runjs = os.path.join(npm, "node_modules", "@larksuite", "cli", "scripts", "run.js")
    node = nodetools.find_node()
    if node and os.path.isfile(runjs):
        return f'"{node}" "{runjs}"'
    cmd = os.path.join(npm, "lark-cli.cmd")
    if os.path.isfile(cmd):
        return f'"{cmd}"'
    import shutil
    lark = shutil.which("lark-cli")
    if lark:
        return f'"{lark}"'
    return None


def _safe_doc_name(title: str) -> str:
    """把标题清洗成飞书文档名（去非法字符，≤80 字，兜底「拾语笔记」）。"""
    t = "".join(ch for ch in (title or "").strip()
                if ch not in '\\/:*?"<>|' and ord(ch) >= 32)
    t = t.strip().strip(".")
    if len(t) > 80:
        t = t[:80]
    return (t or "拾语笔记") + ".md"


# ---- 飞书思维导图（真·图形化:docs +create 的 whiteboard mermaid mindmap）----
_MACHINE_LAYER_RE = re.compile(
    r"^##\s*📦\s*机器可读层[^\n]*\n\s*```yaml\n(.*?)\n\s*```", re.S | re.M
)


def _extract_machine_layer(md_text: str):
    """从笔记正文解析机器可读层 YAML,返回 dict(无则 None)。"""
    m = _MACHINE_LAYER_RE.search(md_text or "")
    if not m:
        return None
    try:
        import yaml as _yaml
        return _yaml.safe_load(m.group(1))
    except Exception:
        return None


def _mm_label(s: str) -> str:
    """思维导图节点文本清洗:mermaid 里括号/引号等是语法字符,去掉并压空白。"""
    s = (s or "").replace("(", " ").replace(")", " ").replace("[", " ").replace("]", " ")
    s = s.replace("{", " ").replace("}", " ").replace('"', " ").replace("'", " ")
    s = s.replace("`", " ").replace("|", " ").replace("<", " ").replace(">", " ")
    return " ".join(s.split()).strip()


def _build_mermaid_mindmap(mindmap: dict) -> str:
    """把导图树转成 mermaid mindmap 源码(飞书画板可渲染)。"""
    root = _mm_label((mindmap or {}).get("root") or "视频总结") or "视频总结"
    lines = ["mindmap", f"  root(({root}))"]

    def walk(nodes, depth):
        pad = "  " * (depth + 2)
        for n in nodes:
            if not isinstance(n, dict):
                continue
            label = _mm_label(n.get("title") or "")
            if not label:
                continue
            lines.append(f"{pad}{label}")
            walk(n.get("children") or [], depth + 1)

    walk((mindmap or {}).get("children") or [], 0)
    return "\n".join(lines)


def _xml_escape(s: str) -> str:
    return (s or "").replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;")


def _publish_mindnote(title: str, mermaid: str, node: str, runjs: str, env: dict):
    """建一个只含 mermaid 思维导图画板的飞书文档,返回 (ok, url 或 错误串)。

    用 docs +create --doc-format xml + <whiteboard type="mermaid">,画板由飞书
    渲染成真正的思维导图(非文字树)。失败不抛异常,由调用方决定降级。
    """
    import subprocess
    import tempfile
    cwd = tempfile.mkdtemp(prefix="feishu_mm_")
    try:
        xml = (
            f"<title>{_xml_escape(title)} · 思维导图</title>\n"
            f"<whiteboard type=\"mermaid\">\n{mermaid}\n</whiteboard>\n"
        )
        with open(os.path.join(cwd, "mindmap.xml"), "w", encoding="utf-8") as f:
            f.write(xml)
        r = subprocess.run(
            [node, runjs, "docs", "+create", "--doc-format", "xml",
             "--content", "@mindmap.xml", "--as", "user"],
            cwd=cwd, env=env, timeout=120, capture_output=True,
        )
        out = r.stdout.decode("utf-8", "replace") if isinstance(r.stdout, bytes) else (r.stdout or "")
        if r.returncode != 0:
            return False, (r.stderr.decode("utf-8", "replace") or out)[-300:]
        data = json.loads(out)
        d = data.get("data") if isinstance(data, dict) else None
        if isinstance(d, dict):
            for key in ("url", "document"):
                if isinstance(d.get(key), str) and d[key].startswith("http"):
                    return True, d[key]
                if isinstance(d.get(key), dict) and (d[key].get("url") or "").startswith("http"):
                    return True, d[key]["url"]
        return False, "响应缺少文档链接"
    except Exception as e:
        return False, str(e)
    finally:
        import shutil as _sh
        _sh.rmtree(cwd, ignore_errors=True)


def _strip_for_feishu(md_text: str) -> str:
    """发布用「人读版」:剥离 YAML front-matter 与文末机器可读层。

    机器层是给本地知识库/Agent 解析的,人读的飞书笔记不带它——大段 YAML 在
    飞书长文档里会出现位置漂移(渲染虚拟化),剥掉后彻底消除该问题。
    """
    body = md_text or ""
    if body.startswith("---"):
        end = body.find("\n---", 3)
        if end > 0:
            body = body[end + 4:].lstrip("\n")
    m = _MACHINE_LAYER_RE.search(body)
    if m:
        body = body[:m.start()].rstrip() + "\n"
    return body


# ---- Markdown → DocxXML(拾语笔记专用转换器)----
# 我们自己的 markdown_builder 结构是确定的,逐行映射;异常时抛出让调用方降级。
_SECTION_MARKERS = ("✦ ", "🔥 ", "⚡ ", "🧭 ", "💬 ", "📖 ", "👥 ", "🏷 ",
                    "🗺 ", "✧ ", "◈ ", "一句话总结")


def _md_inline(s: str) -> str:
    """行内转换:**加粗** → <b>,去掉行内代码反引号,其余转义。"""
    out = []
    i = 0
    s = s.replace("`", "")
    while i < len(s):
        if s.startswith("**", i):
            j = s.find("**", i + 2)
            if j > i + 2:
                out.append("<b>" + _xml_escape(s[i + 2:j]) + "</b>")
                i = j + 2
                continue
        out.append(_xml_escape(s[i]))
        i += 1
    return "".join(out)


def _md_to_docx_xml(md_text: str, mermaid: str = "") -> str:
    """拾语笔记 Markdown → DocxXML(飞书 docs +create)。

    结构约定(与 markdown_builder 输出对齐);思维导图节替换为原生
    <whiteboard type="mermaid"> 画板块。转换失败抛 ValueError,调用方降级。
    """
    lines = md_text.split("\n")
    out: list = []
    i = 0
    n = len(lines)

    def flush_list(buf, tag):
        nonlocal out
        if not buf:
            return
        items = "".join(f"<li>{item}</li>" for item in buf)
        out.append(f"<{tag}>{items}</{tag}>")
        buf.clear()

    ul_buf: list = []
    ol_buf: list = []
    pending_nested: list = []  # 挂在最近一个 ol li 内的 ul 条目

    def flush_all():
        if pending_nested:
            nested = "".join(f"<li>{_md_inline(x)}</li>" for x in pending_nested)
            if ol_buf:
                ol_buf[-1] = ol_buf[-1] + f"<ul>{nested}</ul>"
            else:
                out.append(f"<ul>{nested}</ul>")
            pending_nested.clear()
        flush_list(ul_buf, "ul")
        flush_list(ol_buf, "ol")

    while i < n:
        raw = lines[i]
        t = raw.strip()
        i += 1
        if not t or t == "---":
            flush_all()
            continue
        # 标题
        if t.startswith("🎬 "):
            flush_all()
            out.append(f"<h1>{_xml_escape(t[2:])}</h1>")
            continue
        if t.startswith("## "):
            flush_all()
            out.append(f"<h3>{_md_inline(t[3:])}</h3>")
            continue
        if t.startswith("### "):
            flush_all()
            out.append(f"<h4>{_md_inline(t[4:])}</h4>")
            continue
        if t.startswith("# "):
            flush_all()
            out.append(f"<h2>{_md_inline(t[2:])}</h2>")
            continue
        if t.startswith("**【") and "】" in t:  # 完整正文的章节标题(加粗)
            flush_all()
            out.append(f"<h3>{_md_inline(t.replace('**', ''))}</h3>")
            continue
        if any(t.startswith(m) for m in _SECTION_MARKERS):
            flush_all()
            if t.startswith("🗺 "):  # 思维导图:原生画板内嵌
                out.append(f"<h2>{_xml_escape(t[2:])}</h2>")
                if mermaid:
                    out.append(f'<whiteboard type="mermaid">\n{mermaid}\n</whiteboard>')
                # 跳过本节的文字树(画板已表达;无 mermaid 时保留文字树)。
                # 空行与列表行都跳过,遇到下一节标记/标题/分隔线才停。
                skip = bool(mermaid)
                while i < n and skip:
                    nxt = lines[i].strip()
                    if (any(nxt.startswith(m) for m in _SECTION_MARKERS)
                            or nxt.startswith("#") or nxt == "---"):
                        break
                    i += 1
            else:
                out.append(f"<h2>{_xml_escape(t)}</h2>")
            continue
        # 表格
        if t.startswith("|") and t.endswith("|"):
            flush_all()
            rows = [t]
            while i < n and lines[i].strip().startswith("|"):
                rows.append(lines[i].strip())
                i += 1
            cells = lambda r: [c.strip() for c in r.strip("|").split("|")]
            header = cells(rows[0])
            body_rows = []
            for r in rows[1:]:
                cs = cells(r)
                if all(set(c) <= set("-: ") for c in cs):
                    continue
                body_rows.append(cs)
            th = "".join(f"<th><p>{_md_inline(c)}</p></th>" for c in header)
            trs = "".join(
                "<tr>" + "".join(f"<td><p>{_md_inline(c)}</p></td>" for c in cs) + "</tr>"
                for cs in body_rows)
            out.append(f"<table><thead><tr>{th}</tr></thead><tbody>{trs}</tbody></table>")
            continue
        # 引用
        if t.startswith("> "):
            flush_all()
            out.append(f"<blockquote>{_md_inline(t[2:])}</blockquote>")
            continue
        # 无序列表(含精华速览的嵌套要点)
        if t.startswith("  - "):
            body = t[4:].strip()
            if ol_buf:
                pending_nested.append(body)
            else:
                ul_buf.append(_md_inline(body))
            continue
        if t.startswith("- ") or t.startswith("* "):
            ul_buf.append(_md_inline(t[2:].strip()))
            continue
        # 有序列表
        m = re.match(r"^(\d+)[.、]\s+(.*)$", t)
        if m:
            flush_list(ul_buf, "ul")
            ol_buf.append(f"{_md_inline(m.group(2))}")
            continue
        # 普通段落
        flush_all()
        out.append(f"<p>{_md_inline(t)}</p>")
    flush_all()
    return "\n".join(out)


def _publish_note_xml(title: str, xml: str, node: str, runjs: str, env: dict):
    """用 DocxXML 创建飞书笔记(思维导图原生内嵌)。返回 (ok, url 或 错误串)。"""
    import subprocess
    import tempfile
    cwd = tempfile.mkdtemp(prefix="feishu_note_")
    try:
        with open(os.path.join(cwd, "note.xml"), "w", encoding="utf-8") as f:
            f.write(xml)
        r = subprocess.run(
            [node, runjs, "docs", "+create", "--doc-format", "xml",
             "--content", "@note.xml", "--title", title or "视频笔记", "--as", "user"],
            cwd=cwd, env=env, timeout=180, capture_output=True,
        )
        out = r.stdout.decode("utf-8", "replace") if isinstance(r.stdout, bytes) else (r.stdout or "")
        if r.returncode != 0:
            return False, (r.stderr.decode("utf-8", "replace") or out)[-400:]
        data = json.loads(out)
        d = data.get("data") if isinstance(data, dict) else None
        if isinstance(d, dict):
            if isinstance(d.get("url"), str) and d["url"].startswith("http"):
                return True, d["url"]
            doc = d.get("document")
            if isinstance(doc, dict) and (doc.get("url") or "").startswith("http"):
                return True, doc["url"]
            if isinstance(doc, str) and doc.startswith("http"):
                return True, doc
        return False, "响应缺少文档链接"
    except Exception as e:
        return False, str(e)
    finally:
        import shutil as _sh
        _sh.rmtree(cwd, ignore_errors=True)


def _publish_markdown(md_text: str, title: str = ""):
    """把一段 Markdown 文本经 lark-cli 发布到飞书，返回 {ok, url, raw?}。

    与 job_id 解耦：历史旧任务只要拿到 md 文本即可重发。
    每次用独立临时目录，文档名 = 清洗后的标题（中文经 CreateProcessW 列表参数
    无损传递，避开 cmd.exe 的代码页转换——那是此前「中文标题被吞」的根因）。
    """
    import shutil as _shutil
    import subprocess
    import tempfile
    from . import nodetools
    lark = _resolve_lark_cli()
    if not lark:
        return {"ok": False, "error": "未找到 lark-cli，请先安装：npm i -g @larksuite/cli"}
    node = nodetools.find_node()
    runjs = os.path.join(nodetools.npm_dir(), "node_modules", "@larksuite", "cli",
                         "scripts", "run.js")
    # 飞书是国内服务:剥代理直连(本机 Clash 未开时走代理会 connectex 被拒)
    env = nodetools.shell_env_with_path(os.path.dirname(node) if node else "",
                                        strip_proxy=True)
    cwd = tempfile.mkdtemp(prefix="feishu_pub_")
    fname = _safe_doc_name(title)
    staged = os.path.join(cwd, fname)

    # 思维导图:从机器可读层解析导图树 → mermaid 源码。
    # 优先「原生内嵌」:整篇笔记转 DocxXML,mermaid 画板块直接放进文档(不靠链接);
    # 降级:markdown 创建 + 独立画板文档 + 链接嵌入。
    mermaid = ""
    ml = _extract_machine_layer(md_text)
    mindmap = (ml or {}).get("mindmap") if isinstance(ml, dict) else None
    if isinstance(mindmap, dict) and mindmap.get("children"):
        mermaid = _build_mermaid_mindmap(mindmap)

    # 人读版:剥离 front-matter 与机器可读层(知识库/Agent 读本地文件,飞书笔记不带)
    feishu_md = _strip_for_feishu(md_text)

    if node and os.path.isfile(runjs) and mermaid:
        try:
            xml = _md_to_docx_xml(feishu_md, mermaid)
            ok, url = _publish_note_xml(title or "视频笔记", xml, node, runjs, env)
            if ok:
                return {"ok": True, "url": url, "mindnote_url": "", "native_mindmap": True,
                        "raw": {"ok": True, "identity": "user", "data": {"url": url}}}
        except Exception:
            pass

    # 降级路径:markdown 创建(可选独立画板文档 + 链接)
    mindnote_url = ""
    if node and os.path.isfile(runjs) and mermaid:
        ok, mm_url = _publish_mindnote(title or "视频笔记", mermaid, node, runjs, env)
        if ok:
            mindnote_url = mm_url
            link_line = f"\n📊 飞书思维导图：{mm_url}\n"
            if "🗺 思维导图" in feishu_md:
                feishu_md = feishu_md.replace("🗺 思维导图", "🗺 思维导图" + link_line, 1)
            else:
                feishu_md = feishu_md.rstrip() + "\n\n🗺 思维导图\n" + link_line

    try:
        with open(staged, "w", encoding="utf-8") as f:
            f.write(feishu_md)
        if node and os.path.isfile(runjs):
            # 首选：绝对 node 直跑 run.js，列表参数不经 shell → CJK 安全
            r = subprocess.run(
                [node, runjs, "markdown", "+create", "--file", fname, "--as", "user"],
                capture_output=True, timeout=120, cwd=cwd, env=env,
            )
        else:
            # 兜底：仅 lark-cli.cmd（需要 shell）；shell 会吞中文，改用 ASCII 暂存名，
            # 文档名退化为该暂存名（此路径本机不会走到）。
            ascii_name = f"feishu_stage_{uuid.uuid4().hex[:8]}.md"
            _shutil.copyfile(staged, os.path.join(cwd, ascii_name))
            r = subprocess.run(
                f'{lark} markdown +create --file "{ascii_name}" --as user',
                capture_output=True, timeout=120, cwd=cwd, shell=True, env=env,
            )
        out = r.stdout.decode("utf-8", "replace") if isinstance(r.stdout, bytes) else (r.stdout or "")
        err = r.stderr.decode("utf-8", "replace") if isinstance(r.stderr, bytes) else (r.stderr or "")
        if r.returncode != 0:
            blob = (err or out)
            low = blob.lower()
            if "login" in low or "auth" in low or "登录" in blob or "鉴权" in blob:
                return {"ok": False, "error": "lark-cli 尚未登录。请在终端运行一次 `lark-cli auth login` 完成登录后重试；或改用「群机器人 Webhook」发布方式（无需登录）。"}
            return {"ok": False, "error": blob[-500:]}
        if os.environ.get("VIDEOLENS_DEBUG_PUB"):
            try:
                with open(os.path.join(os.environ.get("TEMP", "."), "videolens_pub_dbg.log"),
                          "a", encoding="utf-8") as _f:
                    _f.write(f"node={node!r} runjs_ok={os.path.isfile(runjs)} "
                             f"fname={fname!r} rc={r.returncode} out={out[:300]!r}\n")
            except OSError:
                pass
        data = json.loads(out)
        d = data.get("data") if isinstance(data, dict) else None
        url = d.get("url") if isinstance(d, dict) else None
        return {"ok": bool(data.get("ok")), "url": url,
                "mindnote_url": mindnote_url, "raw": data}
    except Exception as e:
        return {"ok": False, "error": str(e)}
    finally:
        _shutil.rmtree(cwd, ignore_errors=True)


class FeishuReq(BaseModel):
    markdown: str
    title: str = ""
    mode: str = ""       # "" 或 "lark"=lark-cli 文档；"webhook"=群机器人
    webhook: str = ""    # webhook 模式下必填


def _strip_md_inline(t: str) -> str:
    """去掉行内 Markdown 记号，让飞书消息可读：**加粗**、[链接](url)、`代码`、图片语法。"""
    t = re.sub(r"!\[[^\]]*\]\([^)]*\)", "", t)          # 图片
    t = re.sub(r"\[([^\]]+)\]\([^)]*\)", r"\1", t)       # 链接
    t = re.sub(r"`{1,3}([^`]*)`{1,3}", r"\1", t)         # 行内代码
    t = re.sub(r"\*\*([^*]+)\*\*", r"\1", t)             # 加粗
    t = re.sub(r"(?<!\*)\*([^*]+)\*(?!\*)", r"\1", t)    # 斜体
    t = re.sub(r"^#{1,6}\s*", "", t)                     # 去标题 #
    t = re.sub(r"^[-*]\s+", "· ", t)                     # 无序列表 → 圆点
    t = re.sub(r"^---+\s*$", "—", t)                     # 分隔线
    return t.strip()


def _webhook_post(webhook: str, title: str, lines: list) -> str:
    """把若干文本行打包成飞书 post 消息并发送，返回错误串（成功为空串）。"""
    import httpx as _httpx
    content = [[{"tag": "text", "text": t}] for t in lines]
    body = {
        "msg_type": "post",
        "content": {"post": {"zh_cn": {"title": title or "视频笔记", "content": content}}},
    }
    try:
        r = _httpx.post(webhook, json=body, timeout=30)
        data = r.json()
    except Exception as e:
        return f"webhook 请求失败：{e}"
    if not isinstance(data, dict):
        return f"飞书返回异常：{data}"
    code = data.get("code")
    sc = data.get("StatusCode")
    ok = (code == 0) or (sc == 0)
    if ok:
        return ""
    msg = data.get("msg") or data.get("StatusMessage") or "未知错误"
    # 常见配置错误给出直白提示
    if isinstance(msg, str) and ("token" in msg.lower() or "sign" in msg.lower()):
        return f"飞书返回：{msg}（请检查 Webhook 地址是否完整、群机器人是否仍启用）"
    return f"飞书返回：{msg}"


def _publish_webhook(webhook: str, title: str, md: str):
    """把 Markdown 转成飞书「富文本 post」消息，POST 到群机器人 webhook。

    长文自动分片（飞书单条 post 消息有长度限制）：首条带标题，续条带「(续)」。
    返回 {ok, url, error, chunks}。飞书新版返回 {"code":0,...}，旧版返回 {"StatusCode":0,...}。
    """
    lines = []
    for ln in md.splitlines():
        t = _strip_md_inline(ln)
        if not t:
            continue
        # 超长单行截断（webhook 单段文本上限约 4096 字符）
        if len(t) > 3500:
            t = t[:3500] + "…"
        lines.append(t)
    if not lines:
        return {"ok": False, "error": "内容为空"}

    # 分片：每片 ≤ 90 行且 ≤ 4500 字
    chunks, buf, buf_len = [], [], 0
    for t in lines:
        if buf and (len(buf) >= 90 or buf_len + len(t) > 4500):
            chunks.append(buf)
            buf, buf_len = [], 0
        buf.append(t)
        buf_len += len(t)
    if buf:
        chunks.append(buf)

    sent = 0
    for i, ch in enumerate(chunks):
        msg_title = title or "视频笔记"
        if i > 0:
            msg_title = f"{msg_title}（续 {i}）"
        err = _webhook_post(webhook, msg_title, ch)
        if err:
            if sent:
                return {"ok": False, "error": f"已发送 {sent}/{len(chunks)} 条后失败：{err}"}
            return {"ok": False, "error": err}
        sent += 1
    return {"ok": True, "url": "", "chunks": sent}


@app.post("/api/feishu/publish")
def publish_feishu(payload: FeishuReq):
    """无状态飞书发布：接收 markdown 文本（可带标题），不依赖 job_id。

    mode=webhook 时走群机器人 webhook；否则走 lark-cli 文档。
    """
    md = (payload.markdown or "").strip()
    if not md:
        raise HTTPException(400, "内容为空")
    # 笔记正文首行已带 🎬 标题时不再叠加 # 标题,避免文档里标题重复两行
    if payload.title and not (md.startswith("#") or md.startswith("🎬")):
        md = f"# {payload.title}\n\n{md}"
    if payload.mode == "webhook":
        webhook = (payload.webhook or "").strip()
        if not webhook.startswith("http"):
            raise HTTPException(400, "请先在「发布设置」里填写飞书 Webhook 地址")
        return _publish_webhook(webhook, payload.title, md)
    return _publish_markdown(md, payload.title)


@app.post("/api/jobs/{job_id}/copy-to-feishu")
def copy_to_feishu(job_id: str):
    """旧接口：按 job_id 发布（保留兼容），内部复用无状态发布。"""
    with JOBS_LOCK:
        job = JOBS.get(job_id)
    if not job or not job["markdown"]:
        raise HTTPException(404, "尚未生成")
    md_path = os.path.join(job["dir"], "transcript.md")
    try:
        with open(md_path, "r", encoding="utf-8") as f:
            md = f.read()
    except OSError:
        raise HTTPException(404, "文件不存在")
    return _publish_markdown(md, job.get("title") or "")


class PdfReq(BaseModel):
    title: str = ""
    structured: dict | None = None
    theme: str = "cute"
    frames: list | None = None  # [{time, data(base64 jpeg)}]


@app.post("/api/pdf")
def export_pdf(payload: PdfReq):
    """无状态 PDF 导出：接收标题 + 结构化结果 + 主题 + 关键帧，返回卡片式 PDF 字节。

    与 job_id 解耦：历史旧任务只要拿到 structured 即可重新导出。
    懒加载 pdf_export（fpdf2 缺失时不影响后端其它功能）。
    """
    from . import pdf_export
    try:
        data = pdf_export.build_pdf(payload.title or "", payload.structured or {},
                                    payload.theme, payload.frames)
    except Exception as e:
        raise HTTPException(500, f"PDF 生成失败：{e}")
    return Response(
        content=data,
        media_type="application/pdf",
        headers={"Content-Disposition": 'attachment; filename="notes.pdf"'},
    )


# serve frontend
@app.get("/")
def index():
    # 加 no-cache 头：桌面 WebView / 浏览器可能缓存旧版 index.html，导致界面不更新
    return FileResponse(
        os.path.join(FRONTEND, "index.html"),
        headers={"Cache-Control": "no-cache, no-store, must-revalidate", "Pragma": "no-cache"},
    )
