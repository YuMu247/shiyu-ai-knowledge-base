"""rebuild_notes.py — 用历史字幕重跑 AI 清洗（结构化飞书文档风总结）。

对 D:\\VideoLens\\history 下每条笔记：
  <history>/<id>/result.srt 缺 → 从工作区 workspace/<id>/transcript_raw.srt 或 cleaned.srt 读字幕
  → cleaner.ai_clean() 重新生成结构化结果（新 prompt：## 小标题+要点+引用+时间戳）
  → markdown_builder.build_md() 重写 result.md；机器层写回 structured.json
跳过：无字幕匹配的 id；失败：单条失败不中断，汇总报告。

用法：D:\\python123\\tools\\python.exe -m backend.rebuild_notes [--only id1,id2] [--dry-run]
"""
import json
import os
import re
import sys
import time
import traceback


def data_dir() -> str:
    override = os.environ.get("VIDEOLENS_DATA_DIR")
    if override and override.strip():
        return override.strip()
    if os.path.isdir("D:\\"):
        return os.path.join("D:\\", "VideoLens")
    base = os.environ.get("LOCALAPPDATA") or os.environ.get("APPDATA") or os.path.expanduser("~")
    return os.path.join(base, "VideoLens")


def history_root() -> str:
    return os.path.join(data_dir(), "history")


def workspace_candidates() -> list[str]:
    cands = [os.path.join(data_dir(), "workspace")]
    from . import config
    cands.append(config.WORKSPACE)
    return cands


def parse_srt(path: str) -> list[dict]:
    """标准 SRT → segs [{text,start,end,speaker}]（[说话人N] 前缀剥离为 speaker）。"""
    segs = []
    with open(path, "r", encoding="utf-8", errors="replace") as f:
        raw = f.read().splitlines()
    i = 0
    while i < len(raw):
        line = raw[i].strip()
        if re.match(r"^\d+$", line):
            i += 1
        while i < len(raw) and not raw[i].strip():
            i += 1
        tm = re.match(r"^(\d{1,2}):(\d{2}):(\d{2}),(\d{3})\s*-->\s*(\d{1,2}):(\d{2}):(\d{2}),(\d{3})", raw[i])
        if not tm:
            i += 1
            continue
        def to_s(g):
            h, m, s, ms = g[0], g[1], g[2], g[3]
            return int(h) * 3600 + int(m) * 60 + int(s) + int(ms) / 1000
        start = to_s(tm.groups()[:4])
        end = to_s(tm.groups()[4:])
        i += 1
        texts = []
        while i < len(raw) and raw[i].strip():
            texts.append(raw[i].strip())
            i += 1
        text = " ".join(texts)
        speaker = ""
        m = re.match(r"^\[(说话人\d+)\]\s*(.*)$", text)
        if m:
            speaker = m.group(1)
            text = m.group(2)
        if text:
            segs.append({"text": text, "start": start, "end": end, "speaker": speaker})
    return segs


def find_srt(entry_id: str) -> str | None:
    for ws in workspace_candidates():
        d = os.path.join(ws, entry_id)
        for name in ("transcript_raw.srt", "cleaned.srt"):
            p = os.path.join(d, name)
            if os.path.isfile(p) and os.path.getsize(p) > 0:
                return p
    return None


def frontmatter_series(md: str) -> dict | None:
    """旧 result.md frontmatter → build_md 需要的系列键（series_id/series_title/…）。"""
    if not md.startswith("---"):
        return None
    rest = md[3:]
    m = re.search(r"\n---[ \t]*\n", rest)
    if not m:
        return None
    series = {}
    for line in rest[: m.start()].splitlines():
        mm = re.match(r"^series_([a-z_]+):[ \t]*(.*)$", line.strip())
        if mm:
            val = mm.group(2).strip()
            while len(val) >= 2 and val[0] in ("'", '"') and val[-1] == val[0]:
                val = val[1:-1].strip()
            series[f"series_{mm.group(1)}"] = val  # 键名与 build_md/_front_matter 一致
    return series or None


def note_source(meta: dict, md_old: str, structured_old: dict | None) -> str:
    """来源提取优先级：meta.source → 旧机器层 source → 旧 frontmatter source。"""
    for v in (
        (meta.get("source") or "").strip(),
        str(structured_old.get("source") or "").strip() if structured_old else "",
    ):
        if v and v != "null":
            return v
    m = re.search(r"^source:\s*(.+)$", md_old, re.M)
    if m:
        v = m.group(1).strip().strip('"')
        if v and v != "null":
            return v
    return ""


def load_config() -> dict:
    try:
        with open(os.path.join(data_dir(), "config.json"), "r", encoding="utf-8") as f:
            cfg = json.load(f)
    except Exception:
        cfg = {}
    return {
        "api_key": cfg.get("api_key") or "",
        "base_url": cfg.get("base_url") or "https://api.deepseek.com/v1",
        "model": cfg.get("api_model") or "deepseek-v4-flash",
        "style_prompt": cfg.get("style_prompt") or "",
        "temperature": cfg.get("temperature"),
        "max_tokens": cfg.get("max_tokens"),
        "vision": False,
        "vision_provider": cfg.get("vision_provider"),
    }


def main():
    from . import cleaner
    from . import markdown_builder

    only = None
    dry = False
    for a in sys.argv[1:]:
        if a.startswith("--only="):
            only = set(a.split("=", 1)[1].split(","))
        elif a == "--dry-run":
            dry = True

    cfg = load_config()
    if not cfg["api_key"]:
        print("✗ 未找到 AI key（D:\\VideoLens\\config.json api_key）")
        sys.exit(1)

    root = history_root()
    ok_ids, skip, fail = [], [], []
    t0 = time.time()
    for name in sorted(os.listdir(root)):
        d = os.path.join(root, name)
        meta_p = os.path.join(d, "meta.json")
        if not os.path.isdir(d) or not os.path.isfile(meta_p):
            continue
        with open(meta_p, "r", encoding="utf-8") as f:
            meta = json.load(f)
        eid = meta.get("id") or name
        if only and eid not in only:
            continue
        srt_p = find_srt(eid)
        if not srt_p:
            skip.append(eid)
            print(f"skip {eid} · 无字幕")
            continue
        if dry:
            print(f"dry {eid} · srt={os.path.basename(srt_p)}")
            continue
        try:
            segs = parse_srt(srt_p)
            if not segs:
                skip.append(eid)
                print(f"skip {eid} · srt 无内容")
                continue
            title = meta.get("title") or ""
            md_old = open(os.path.join(d, "result.md"), "r", encoding="utf-8", errors="replace").read()
            structured_old = None
            sd_p = os.path.join(d, "structured.json")
            if os.path.isfile(sd_p):
                try:
                    with open(sd_p, "r", encoding="utf-8") as f:
                        structured_old = json.load(f)
                except Exception:
                    structured_old = None
            url = note_source(meta, md_old, structured_old)
            series = frontmatter_series(md_old)
            print(f"run  {eid} · {title[:24]} · {len(segs)} 段 …", flush=True)
            result = cleaner.ai_clean(segs, cfg, progress=lambda msg, p: None)
            md = markdown_builder.build_md(title, url, result, series)
            platform = "Bilibili" if "bilibili" in url.lower() else "视频"
            ml = markdown_builder._machine_layer(title, url, platform, result)
            ml["summary_md"] = (result.get("summary_md") or "").strip()
            with open(os.path.join(d, "result.md"), "w", encoding="utf-8") as f:
                f.write(md)
            with open(os.path.join(d, "structured.json"), "w", encoding="utf-8") as f:
                json.dump(ml, f, ensure_ascii=False, indent=2)
            ok_ids.append(eid)
            print(f"ok   {eid} · summary_md {len(result.get('summary_md') or '')} 字", flush=True)
        except Exception:
            fail.append(eid)
            print(f"FAIL {eid}", flush=True)
            traceback.print_exc()
    print(f"\n完成: ok={len(ok_ids)} skip={len(skip)} fail={len(fail)} 用时 {time.time() - t0:.0f}s")
    if fail:
        print("失败列表:", fail)


if __name__ == "__main__":
    main()
