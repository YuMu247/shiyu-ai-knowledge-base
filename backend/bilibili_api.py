"""Bilibili official API helpers: metadata, subtitle detection, direct download URLs.

Falls back gracefully (returns None) when an API fails, so the pipeline
keeps working via yt-dlp.
"""
import hashlib
import json
import re
import time
import urllib.parse
import urllib.request

UA = {"User-Agent": "Mozilla/5.0 (Windows NT 10.0; Win64; x64)", "Referer": "https://www.bilibili.com"}


def _get_json(url, timeout=15, max_retry=3):
    """Fetch JSON with retry + backoff for transient SSL/network errors."""
    last_err = None
    for attempt in range(max_retry):
        try:
            req = urllib.request.Request(url, headers=UA)
            with urllib.request.urlopen(req, timeout=timeout) as r:
                return json.load(r)
        except Exception as e:
            last_err = e
            if attempt < max_retry - 1:
                time.sleep(1.5 * (attempt + 1))
    raise last_err


def parse_bvid(url):
    m = re.search(r"(BV[0-9A-Za-z]{10})", url)
    return m.group(1) if m else None


def _get_wbi_key():
    """Fetch a fresh wbi signing key from the nav API."""
    try:
        d = _get_json("https://api.bilibili.com/x/web-interface/nav")
        wbi = (d.get("data") or {}).get("wbi_img") or {}
        img = (wbi.get("img_url") or "").rsplit("/", 1)[-1].split(".")[0]
        sub = (wbi.get("sub_url") or "").rsplit("/", 1)[-1].split(".")[0]
        return img + sub
    except Exception:
        return None


def _wbi_sign(params: dict, mixin_key: str):
    """Minimal wbi signature (filter + md5)."""
    mixin_key = (mixin_key + "abcdefghijklmnop")[:32]
    params = {k: v for k, v in params.items() if re.match(r"^[\w.]+$", str(k))}
    params = dict(sorted(params.items()))
    query = urllib.parse.urlencode(params)
    wts = int(time.time())
    query += f"&wts={wts}"
    w_rid = hashlib.md5((query + mixin_key).encode()).hexdigest()
    return f"{query}&w_rid={w_rid}"


def get_video_info(url):
    """Return dict with bvid, title, duration, pic, stat, pages, and selected page cid.

    Supports ?p=N in the URL to select a specific page. Returns None on failure.
    """
    bvid = parse_bvid(url)
    if not bvid:
        return None
    # 解析 URL 里的分P参数：p=1 为第一集
    p = 1
    m = re.search(r"[?&]p=(\d+)", url)
    if m:
        p = max(1, int(m.group(1)))
    try:
        d = _get_json(f"https://api.bilibili.com/x/web-interface/view?bvid={bvid}")
        if d.get("code") != 0:
            return None
        data = d.get("data") or {}
        pages = data.get("pages") or []
        if not pages:
            return None
        # 选中的页（p 越界则用最后一页）
        idx = min(p - 1, len(pages) - 1)
        sel = pages[idx]
        return {
            "bvid": bvid,
            "aid": data.get("aid"),
            "title": data.get("title"),
            "pic": data.get("pic"),            # 封面
            "duration": data.get("duration"),   # 总时长
            "desc": data.get("desc"),           # 简介
            "owner": (data.get("owner") or {}).get("name"),
            "stat": data.get("stat") or {},     # view/danmaku/reply/like/coin/favorite/share
            "page_count": len(pages),
            "page_index": p,
            "page": sel,                        # 选中页 {cid, part, duration}
            "cid": sel.get("cid"),
            "part": sel.get("part"),
            "pages": pages,                     # 全部页（供列表渲染）
        }
    except Exception:
        return None


def get_subtitles(bvid, cid):
    """Return list of subtitle dicts (lang / subtitle_url) or None."""
    if not cid:
        return None
    try:
        d = _get_json(f"https://api.bilibili.com/x/player/v2?bvid={bvid}&cid={cid}")
        subs = (((d.get("data") or {}).get("subtitle") or {}).get("subtitles")) or []
        return subs if subs else None
    except Exception:
        return None


def download_subtitle_json(url):
    """Fetch subtitle JSON from its CDN url; returns list of {from,to,content}."""
    try:
        d = _get_json(url, timeout=20)
        if isinstance(d, dict) and "body" in d:
            d = d["body"]
        if isinstance(d, list):
            return [{"from": x.get("from"), "to": x.get("to"), "content": x.get("content", "").strip()}
                    for x in d if x.get("content")]
    except Exception:
        pass
    return None


def get_playurl(bvid, cid, quality=80):
    """Return best audio stream URL via official API, or None."""
    try:
        key = _get_wbi_key()
        params = {"bvid": bvid, "cid": cid, "qn": quality, "fnval": 16, "fourk": 1}
        if key:
            qs = _wbi_sign(params, key)
            url = f"https://api.bilibili.com/x/player/wbi/playurl?{qs}"
        else:
            url = f"https://api.bilibili.com/x/player/playurl?bvid={bvid}&cid={cid}&qn={quality}&fnval=16&fourk=1"
        d = _get_json(url)
        if d.get("code") != 0:
            return None
        data = d.get("data") or {}
        dash = data.get("dash") or {}
        audio = dash.get("audio") or []
        if audio:
            a = audio[0]
            return a.get("baseUrl") or (a.get("base_url") or "")
        return (data.get("durl") or [{}])[0].get("url")
    except Exception:
        return None


def get_dash(bvid, cid, quality=80):
    """Return DASH video+audio stream URLs via wbi-signed playurl, or None."""
    try:
        key = _get_wbi_key()
        params = {"bvid": bvid, "cid": cid, "qn": quality, "fnval": 16, "fourk": 1}
        if key:
            qs = _wbi_sign(params, key)
            url = f"https://api.bilibili.com/x/player/wbi/playurl?{qs}"
        else:
            url = f"https://api.bilibili.com/x/player/playurl?bvid={bvid}&cid={cid}&qn={quality}&fnval=16&fourk=1"
        d = _get_json(url)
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
        return {
            "video_url": v.get("baseUrl") or v.get("base_url"),
            "audio_url": a.get("baseUrl") or a.get("base_url"),
        }
    except Exception:
        return None
