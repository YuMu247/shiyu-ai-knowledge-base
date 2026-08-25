"""Assemble the final Markdown note.

两层结构：
- 人读层：🎬 标题/元信息 → 定位 → 结论 → 对比 → 详细总结 → 精华速览 →
  深度问答 → 术语解释 → 受众/关键词 → 思维导图 → 章节时间轴 → 完整正文(AI 润色) → 一句话总结
- 机器可读层：文首 YAML front-matter（元信息）+ 文末 📦 机器可读层（结构化全文,
  fenced YAML）。知识库/Agent 解析机器层即可,与人读正文互不干扰。
"""
import re
import time

from .cleaner import fmt_mmss

try:
    import yaml as _yaml

    def _dump(obj):
        return _yaml.safe_dump(obj, allow_unicode=True, sort_keys=False,
                               default_flow_style=False)
except ImportError:  # 兜底:无 PyYAML 时退 JSON(仍是合法结构)
    import json as _json

    def _dump(obj):
        return _json.dumps(obj, ensure_ascii=False, indent=2)


_TYPE_EMOJI = {
    "concept": "🧠", "method": "🛠️", "step": "➡️", "data": "📊",
    "conclusion": "✅", "question": "❓", "theme": "📁",
}


def _node_icon(node):
    return _TYPE_EMOJI.get(node.get("type") or "", "•")


def _tlink(url: str, mmss: str) -> str:
    """把 mm:ss 时间点转成可点击的「来源 mm:ss」B站跳转链接。

    形如 [来源 12:34](https://www.bilibili.com/video/BVxxx?t=754);
    分P链接保留 p 参数(p=2&t=…)。非 B站平台/非法时间原样返回文本。
    """
    if not url or not mmss:
        return (mmss or "").strip()
    m = re.match(r"^(\d{1,2}):(\d{2})(?::(\d{2}))?$", mmss.strip())
    if not m:
        return (mmss or "").strip()
    if m.group(3) is not None:
        sec = int(m.group(1)) * 3600 + int(m.group(2)) * 60 + int(m.group(3))
    else:
        # mm:ss(两段=分:秒,三段才为时:分:秒,避免 12:34 被当作 12小时34分)
        sec = int(m.group(1)) * 60 + int(m.group(2))
    base, _, query = url.partition("?")
    if "bilibili.com/video/" not in base:
        return (mmss or "").strip()
    qs = "&".join(q for q in query.split("&") if q and not q.startswith("t="))
    sep = "?" if not qs else "&"
    return f"[来源 {mmss}]({base}{('?' + qs) if qs else ''}{sep}t={sec})"


def _mindmap_lines(node, depth, url=""):
    """把富思维导图树转成 Markdown 嵌套列表行。"""
    lines = []
    pad = "  " * depth
    icon = _node_icon(node)
    title = (node.get("title") or "").strip()
    detail = (node.get("detail") or "").strip()
    time_s = (node.get("time") or "").strip()
    label = title
    if detail:
        label += f" — {detail}"
    if time_s:
        label += f"（{_tlink(url, time_s)}）"
    if node.get("children"):
        lines.append(f"{pad}- {icon} **{title}**")
        for c in node["children"]:
            lines.extend(_mindmap_lines(c, depth + 1, url))
    elif label:
        lines.append(f"{pad}- {icon} {label}")
    return lines


def _sanitize(obj):
    """把结构里的 numpy 标量(numpy.float64/int64/bool_ 等)转成纯 Python 类型,
    供 yaml/json 安全序列化(实时任务里时间戳/时长来自 numpy)。"""
    if isinstance(obj, dict):
        return {k: _sanitize(v) for k, v in obj.items()}
    if isinstance(obj, (list, tuple)):
        return [_sanitize(v) for v in obj]
    if hasattr(obj, "item") and callable(getattr(obj, "item")):  # numpy 标量
        return _sanitize(obj.item())
    if isinstance(obj, (str, bool)) or obj is None:
        return obj
    if isinstance(obj, (int, float)):
        return obj
    return str(obj)


def _machine_layer(title, url, platform, result):
    """文末机器可读层:紧凑结构化全文(不含章节全文,正文在人读区)。"""
    mm = result.get("mindmap") or {}
    return _sanitize({
        "title": title,
        "source": (url or "").strip() or None,
        "platform": platform,
        "duration_sec": result.get("duration_sec"),
        "generated_at": time.strftime("%Y-%m-%dT%H:%M:%S"),
        "vision": result.get("vision"),
        "position": result.get("position") or "",
        "summary": result.get("summary") or "",
        "highlights": result.get("highlights") or [],
        "comparison": result.get("comparison"),
        "keywords": result.get("keywords") or [],
        "audience": result.get("audience") or [],
        "qa": result.get("qa") or [],
        "glossary": result.get("glossary") or [],
        "essence": result.get("essence") or [],
        "mindmap": mm,
        "timeline": result.get("timeline") or [],
        "chapters": [
            {"start": c.get("start"), "end": c.get("end"), "title": c.get("title") or ""}
            for c in (result.get("chapters") or [])
        ],
    })


def _front_matter(title, url, platform, result, series=None):
    mm = result.get("mindmap") or {}
    themes = [c.get("title", "") for c in (mm.get("children") or []) if c.get("title")]
    fm = _sanitize({
        "title": title,
        "source": (url or "").strip() or None,
        "platform": platform,
        "duration_sec": result.get("duration_sec"),
        "generated_at": time.strftime("%Y-%m-%dT%H:%M:%S"),
        "keywords": result.get("keywords") or [],
        "themes": themes,
        "summary": result.get("summary") or "",
    })
    # 分P系列信息:知识库据此把同系列笔记合并为合集(sync_videolens.py)
    if isinstance(series, dict):
        for k in ("series_id", "series_title", "series_page",
                  "series_page_title", "series_total"):
            v = series.get(k)
            if v is not None and v != "":
                v = str(v).strip()
                # 归一化历史污染（旧值可能被多层引号包裹，' 或 "）
                while len(v) >= 2 and v[0] in ("'", '"') and v[-1] == v[0]:
                    v = v[1:-1].strip()
                if v != "":
                    fm[k] = v
    return "---\n" + _dump(fm) + "---\n"


def build_md(title: str, url: str, result: dict, series: dict | None = None) -> str:
    platform = "Bilibili" if (url or "").lower().find("bilibili") >= 0 else "视频"
    dur = result.get("duration_sec")
    meta = platform
    if dur:
        m, s = int(dur) // 60, int(dur) % 60
        meta += f" · {m}分{s:02d}秒"
    meta += " · 智能笔记"

    body = []
    # 机器层 1:front-matter
    body.append(_front_matter(title, url, platform, result, series).rstrip())
    body.append("")
    body.append(f"🎬 {title}")
    body.append("")
    body.append(meta)
    if (url or "").strip():
        body.append("")
        body.append(f"📎 来源：{(url or '').strip()}")
    body.append("")
    body.append("---")
    body.append("")

    # 本期定位
    body.append("✦ 本期定位")
    body.append("")
    body.append(result.get("position") or "（无）")
    body.append("")
    body.append("---")
    body.append("")

    # 核心结论
    body.append("🔥 核心结论")
    body.append("")
    hl = result.get("highlights") or []
    if hl:
        for h in hl:
            body.append(f"- {h}")
    else:
        body.append("（未生成）")
    body.append("")
    body.append("---")
    body.append("")

    # 对比（可选）
    cmp_ = result.get("comparison")
    if isinstance(cmp_, dict) and cmp_.get("left_label"):
        body.append(f"⚡ {cmp_.get('title') or '对比'}")
        body.append("")
        body.append(f"**{cmp_['left_label']}**")
        for p in cmp_.get("left_points", []) or []:
            body.append(f"- {p}")
        body.append("")
        body.append(f"**{cmp_['right_label']}**")
        for p in cmp_.get("right_points", []) or []:
            body.append(f"- {p}")
        body.append("")
        body.append("---")
        body.append("")

    # 详细总结（蒸馏后的结构化总结，非流水账）
    summary_md = (result.get("summary_md") or "").strip()
    if summary_md:
        body.append("✦ 详细总结")
        body.append("")
        body.append(summary_md)
        body.append("")
        body.append("---")
        body.append("")

    # 精华速览（主题分节 + 要点/引述/时间点）
    essence = result.get("essence") or []
    if essence:
        body.append("🧭 精华速览")
        body.append("")
        for i, sec in enumerate(essence, 1):
            if not isinstance(sec, dict):
                continue
            body.append(f"{i}. {sec.get('title') or '要点'}")
            for p in (sec.get("points") or []):
                line = f"  - {p.get('title') or ''}"
                if p.get("quote"):
                    line += f"：{p['quote']}"
                if p.get("time"):
                    line += f"（{_tlink(url, p['time'])}）"
                body.append(line)
            body.append("")
        body.append("---")
        body.append("")

    # 深度问答
    qa = result.get("qa") or []
    if qa:
        body.append("💬 深度问答")
        body.append("")
        for item in qa:
            if not isinstance(item, dict):
                continue
            body.append(f"**Q：{item.get('q', '')}**")
            body.append("")
            body.append(f"A：{item.get('a', '')}")
            body.append("")
        body.append("---")
        body.append("")

    # 术语解释 + 受众 + 关键词
    glossary = result.get("glossary") or []
    if glossary:
        body.append("📖 术语解释")
        body.append("")
        for g in glossary:
            if isinstance(g, dict) and g.get("term"):
                body.append(f"- **{g['term']}**：{g.get('def', '')}")
        body.append("")
        body.append("---")
        body.append("")

    audience = result.get("audience") or []
    keywords = result.get("keywords") or []
    if audience or keywords:
        if audience:
            body.append("👥 目标受众")
            body.append("")
            for a in audience:
                body.append(f"- {a}")
            body.append("")
        if keywords:
            body.append("🏷 关键词")
            body.append("")
            body.append("  ".join(f"`{k}`" for k in keywords))
            body.append("")
        body.append("---")
        body.append("")

    # 思维导图（富节点树：图标 + 标题 + 说明 + 时间点）
    mm = result.get("mindmap") or {}
    children = mm.get("children") or []
    if children:
        body.append("🗺 思维导图")
        body.append("")
        for c in children:
            body.extend(_mindmap_lines(c, 0, url))
        body.append("")
        body.append("---")
        body.append("")

    # 章节时间轴（含画面说明）
    body.append("✧ 章节时间轴")
    body.append("")
    tl = result.get("timeline") or []
    if tl:
        for t in tl:
            line = f"{_tlink(url, t.get('time', ''))} {t.get('title', '')}"
            if t.get("desc"):
                line += f" — {t['desc']}"
            body.append(line)
            cap = (t.get("caption") or "").strip()
            if cap:
                body.append(f"  📷 {cap}")
    else:
        body.append("（未生成）")
    body.append("")
    body.append("---")
    body.append("")

    # 完整正文（AI 清洗润色版，含时间戳；段标题用 [来源 mm:ss] 短格式，链接只在文末源信息）
    body.append("◈ 完整正文（AI 清洗润色，含时间戳）")
    body.append("")
    for c in (result.get("chapters") or []):
        start_mmss = fmt_mmss(c.get("start", 0)) if c.get("start") is not None else ""
        end_mmss = fmt_mmss(c.get("end", 0)) if c.get("end") is not None else ""
        body.append(f"**[{start_mmss} - {end_mmss}] {c.get('title', '')}**")
        body.append("")
        body.append((c.get("polished") or c.get("text") or "").strip())
        body.append("")
    body.append("---")
    body.append("")

    body.append("一句话总结")
    body.append("")
    body.append(result.get("summary") or "（无）")
    body.append("")
    body.append("---")
    body.append("")
    body.append("*本笔记由视频转录整理生成，正文保留完整内容与时间戳。*")
    body.append("")

    # 机器层 2:文末结构化块（供知识库/Agent 解析,人读可跳过）
    body.append("## 📦 机器可读层（供知识库 / Agent 解析）")
    body.append("")
    body.append("```yaml")
    body.append(_dump(_machine_layer(title, url, platform, result)).rstrip())
    body.append("```")
    return "\n".join(body)
