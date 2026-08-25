"""Download video (Bilibili URL) and extract audio / keyframes via ffmpeg."""
import os
import shutil
import subprocess

from . import config


def _ffmpeg():
    return config.FFMPEG


def download_and_prepare(url: str, task_dir: str, progress) -> dict:
    """Download video, extract audio + frames for a URL.

    For Bilibili: use official API when possible (subtitle check + direct stream).
    Falls back to yt-dlp for anything else.

    progress: callable(msg: str, pct: float)
    Returns dict with media paths + optional pre_transcript (from subtitles).
    """
    from . import bilibili_api as bk

    info = bk.get_video_info(url) if bk.parse_bvid(url) else None
    title = info["title"] if info else None
    video_path = None

    # --- Try official Bilibili API path ---
    if info:
        cid = info.get("cid")
        # 1) subtitle priority: if the video ships CC subtitles, transcribe from them
        subs = bk.get_subtitles(info["bvid"], cid)
        if subs:
            progress("检测到视频官方字幕，尝试直接使用…", 0.2)
            sub_json = bk.download_subtitle_json(subs[0].get("subtitle_url") or "")
            if sub_json:
                # build audio-free transcript from subtitles
                segs = []
                for line in sub_json:
                    if line.get("content"):
                        segs.append({"text": line["content"], "start": line.get("from", 0), "end": line.get("to", line.get("from", 0))})
                # still try to download video for frames, but audio is optional
                progress("字幕获取成功，开始下载视频用于抽帧…", 0.3)
                video_path = _download_via_api(info, task_dir)
                if video_path:
                    progress("正在抽取音频…", 0.4)
                    audio_path = os.path.join(task_dir, "audio.wav")
                    try:
                        _extract_audio(video_path, audio_path)
                    except Exception:
                        audio_path = None
                else:
                    audio_path = None
                progress("抽取关键帧…", 0.5)
                frames = extract_frames(video_path, task_dir, n=5) if video_path else []
                return {"video": video_path, "audio": audio_path, "title": title,
                        "frames": frames, "pre_transcript": segs}

        # 2) no subtitle: download via API stream URL, fall back to yt-dlp
        progress("视频无官方字幕，将使用 Whisper 转录…", 0.1)
        video_path = _download_via_api(info, task_dir)

    # --- Fallback: yt-dlp (any site incl. bilibili) ---
    if not video_path:
        progress("使用备用下载方式…", 0.15)
        try:
            video_path = _download_via_ytdlp(url, task_dir, max_retry=3)
        except Exception:
            # 整体降级路径失败时，再整体重试一次（应对瞬时网络故障）
            progress("下载遇到网络波动，重试中…", 0.12)
            import time as _time
            _time.sleep(3)
            video_path = _download_via_ytdlp(url, task_dir, max_retry=2)
        if not title and video_path:
            from yt_dlp import YoutubeDL
            try:
                with YoutubeDL({"quiet": True}) as ydl:
                    title = ydl.extract_info(url, download=False).get("title", "视频")
            except Exception:
                title = "视频"

    if not video_path:
        raise RuntimeError("下载失败：无法连接视频服务器，请检查网络后重试")

    progress(f"下载完成：{title}，正在抽取音频…", 0.35)
    audio_path = os.path.join(task_dir, "audio.wav")
    try:
        _extract_audio(video_path, audio_path)
    except Exception:
        audio_path = None

    progress("抽取关键帧…", 0.5)
    frames = extract_frames(video_path, task_dir, n=5)

    return {"video": video_path, "audio": audio_path, "title": title, "frames": frames}


def _download_via_api(info, task_dir, max_retry=2):
    """Download via Bilibili official playurl API (DASH streams), return video path or None."""
    import time as _time
    last_err = None
    for attempt in range(max_retry):
        try:
            bvid = info["bvid"]
            cid = info.get("cid")
            url = bilibili_playurl_dash(bvid, cid)
            if not url:
                return None
            video_path = os.path.join(task_dir, "video.mp4")
            _download_with_retry(url, video_path, max_retry=3)
            if os.path.getsize(video_path) > 0:
                return video_path
        except Exception as e:
            last_err = e
            print(f"[bilibili-api] 第 {attempt+1} 次尝试失败: {e}")
            _time.sleep(2)
    if last_err:
        print(f"[bilibili-api] 下载失败：{last_err}")
    return None


def bilibili_playurl_dash(bvid, cid):
    """Get DASH video+audio stream URLs from Bilibili API.

    优先走 wbi 签名接口（新接口要求签名），失败回退老 playurl。
    """
    import urllib.parse
    from . import bilibili_api as bk
    try:
        dash = bk.get_dash(bvid, cid)
        if dash and dash.get("video_url") and dash.get("audio_url"):
            return dash
    except Exception:
        pass
    # 回退：老接口
    try:
        d = bk._get_json(
            f"https://api.bilibili.com/x/player/playurl?bvid={bvid}&cid={cid}&qn=80&fnval=16&fourk=1")
        if d.get("code") != 0:
            return None
        data = d.get("data") or {}
        dash = data.get("dash") or {}
        vids = dash.get("video") or []
        auds = dash.get("audio") or []
        if not vids or not auds:
            return None
        v = vids[0]
        a = auds[0]
        vurl = v.get("baseUrl") or v.get("base_url")
        aurl = a.get("baseUrl") or a.get("base_url")
        return {"video_url": vurl, "audio_url": aurl}
    except Exception:
        return None


def _download_with_retry(url_map, video_path, max_retry=3):
    import urllib.request
    import time as _time
    vurl = url_map["video_url"] if isinstance(url_map, dict) else url_map
    aurl = url_map.get("audio_url") if isinstance(url_map, dict) else None
    headers = {"User-Agent": "Mozilla/5.0", "Referer": "https://www.bilibili.com"}

    def fetch(u, dest):
        for i in range(max_retry):
            try:
                req = urllib.request.Request(u, headers=headers)
                with urllib.request.urlopen(req, timeout=60) as r, open(dest, "wb") as f:
                    while True:
                        chunk = r.read(1 << 20)
                        if not chunk:
                            break
                        f.write(chunk)
                return True
            except Exception:
                _time.sleep(1.5)
        return False

    vpath = os.path.join(os.path.dirname(video_path), "video_part.mp4")
    ok = fetch(vurl, vpath)
    if not ok:
        raise RuntimeError("视频流下载失败")
    if aurl:
        apath = os.path.join(os.path.dirname(video_path), "audio_part.m4a")
        if fetch(aurl, apath):
            # merge
            subprocess.run([_ffmpeg(), "-y", "-i", vpath, "-i", apath, "-c", "copy", video_path],
                           check=True, capture_output=True)
            os.remove(vpath)
            try:
                os.remove(apath)
            except OSError:
                pass
            return
    os.replace(vpath, video_path)


def _download_via_ytdlp(url, task_dir, max_retry=3):
    """yt-dlp download with built-in retries for transient network errors."""
    from yt_dlp import YoutubeDL
    opts = {
        "format": "bv*+ba/b",
        "merge_output_format": "mp4",
        "outtmpl": os.path.join(task_dir, "video.%(ext)s"),
        "noplaylist": True,
        "quiet": True,
        "no_warnings": True,
        "ffmpeg_location": _ffmpeg(),
        # 网络容错：SSL/EOF 等临时错误自动重试
        "retries": max_retry,
        "fragment_retries": max_retry,
        "socket_timeout": 30,
        "file_access_retries": 3,
        "extractor_retries": 3,
        "http_headers": {
            "User-Agent": "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0 Safari/537.36",
            "Referer": "https://www.bilibili.com",
        },
    }
    last_err = None
    for attempt in range(max_retry):
        try:
            with YoutubeDL(opts) as ydl:
                ydl.extract_info(url, download=True)
            for f in os.listdir(task_dir):
                if f.startswith("video.") and not f.endswith(".wav") and not f.endswith(".part"):
                    return os.path.join(task_dir, f)
            return None
        except Exception as e:
            last_err = e
            print(f"[yt-dlp] 第 {attempt+1} 次尝试失败: {e}")
            import time as _time
            _time.sleep(2 * (attempt + 1))  # 递增退避
    raise RuntimeError(f"下载失败（已重试 {max_retry} 次）：{last_err}")


def _extract_audio(video_path, audio_path):
    subprocess.run(
        [_ffmpeg(), "-y", "-i", video_path, "-vn", "-acodec", "pcm_s16le",
         "-ar", "16000", "-ac", "1", audio_path],
        check=True, capture_output=True,
    )


def extract_frames(video_path: str, task_dir: str, n: int = 5):
    """Extract n evenly spaced frames at 0, 25%, 50%, 75%, 90% into the video."""
    probe = subprocess.run(
        [_ffmpeg(), "-i", video_path, "-f", "null", "-"],
        capture_output=True, text=True,
    )
    dur = None
    for line in probe.stderr.splitlines():
        if "Duration:" in line:
            try:
                d = line.split("Duration:")[1].split(",")[0].strip()
                h, m, s = d.split(":")
                dur = int(h) * 3600 + int(m) * 60 + float(s)
            except Exception:
                dur = None
            break
    if not dur:
        return []

    frame_dir = os.path.join(task_dir, "frames")
    os.makedirs(frame_dir, exist_ok=True)
    ts_list = [0.0, 0.25, 0.5, 0.75, 0.85]
    paths = []
    for i, frac in enumerate(ts_list):
        # clamp 到时长内侧（B站合并 mp4 头时长可能略大于实际，seek 超界会被 ffmpeg 拒绝）
        t = max(0.0, min(dur * frac, dur - 2.0))
        out = os.path.join(frame_dir, f"frame_{i+1}.jpg")
        try:
            subprocess.run(
                [_ffmpeg(), "-y", "-ss", str(t), "-i", video_path,
                 "-frames:v", "1", "-q:v", "3", "-vf", "scale=480:-2", out],
                check=True, capture_output=True, timeout=120,
            )
        except Exception:
            # 单帧失败不拖垮整个任务：跳过继续（后续章节帧同理已容错）
            continue
        paths.append(f"/frames/{os.path.basename(task_dir)}/frame_{i+1}.jpg")
    return paths


def extract_frames_at(video_path: str, task_dir: str, times: list, prefix: str = "frame_c"):
    """按给定时间点（秒）抽帧，返回 [(本地路径, mmss)]；供章节对齐关键帧。

    章节起点 + 30 秒处抽帧（画面通常已进入正题）；间隔 < 40s 的时间点去重。
    640px 宽 + q3：供视觉模型读取画面信息，体积可控。
    """
    if not video_path or not os.path.isfile(video_path) or not times:
        return []
    frame_dir = os.path.join(task_dir, "frames")
    os.makedirs(frame_dir, exist_ok=True)
    out = []
    last_t = None
    for t in times:
        t = float(t)
        if last_t is not None and t - last_t < 40:
            continue
        last_t = t
        idx = len(out) + 1
        p = os.path.join(frame_dir, f"{prefix}{idx}.jpg")
        try:
            subprocess.run(
                [_ffmpeg(), "-y", "-ss", str(t), "-i", video_path,
                 "-frames:v", "1", "-q:v", "3", "-vf", "scale=640:-2", p],
                check=True, capture_output=True, timeout=60,
            )
            sec = max(0, int(t))
            out.append((p, f"{sec // 60:02d}:{sec % 60:02d}"))
        except Exception:
            continue
    return out
