"""PDF 导出：用 fpdf2 把结构化结果渲染成卡片式 PDF（按主题配色）。

主题：cute(可爱) / cool(酷炫暗色霓虹) / fresh(清新) / warm(温暖) / minimal(极简)。
中文用系统字体（simhei 优先，msyh 兜底）。emoji 与装饰符号会从文本中剔除
（fpdf2 不支持彩色 emoji），卡片视觉由配色 + 圆角 + 圆点承担。
"""
import re

from fpdf import FPDF

# 主题配色：bg(页底) card(卡片底) accent(主色) accent2(描边) text muted
THEMES = {
    "cute": {
        "bg": (255, 246, 250), "card": (255, 255, 255),
        "accent": (236, 72, 153), "accent2": (251, 182, 206),
        "text": (60, 50, 70), "muted": (150, 130, 150),
    },
    "cool": {
        "bg": (13, 17, 28), "card": (22, 27, 40),
        "accent": (0, 229, 255), "accent2": (124, 58, 237),
        "text": (230, 240, 255), "muted": (140, 150, 175),
    },
    "fresh": {
        "bg": (240, 253, 247), "card": (255, 255, 255),
        "accent": (16, 163, 74), "accent2": (52, 199, 123),
        "text": (40, 50, 45), "muted": (120, 140, 130),
    },
    "warm": {
        "bg": (253, 247, 238), "card": (255, 255, 255),
        "accent": (217, 119, 6), "accent2": (245, 158, 11),
        "text": (60, 50, 40), "muted": (150, 130, 110),
    },
    "minimal": {
        "bg": (248, 249, 251), "card": (255, 255, 255),
        "accent": (71, 85, 105), "accent2": (148, 163, 184),
        "text": (40, 45, 55), "muted": (130, 140, 155),
    },
}

# 允许保留的字符：ASCII、Latin-1、通用标点、箭头、几何图形、
# CJK 标点、CJK 基本区/扩展A、CJK 兼容表意文字、全角。
# （箭头/几何图形用于对比卡片的 ■ 前缀与正文里的 →，不能误删。）
_ALLOWED = re.compile(
    r"[^\x20-\x7E\xA0-\xFF\u2000-\u206F\u2190-\u21FF\u25A0-\u25FF"
    r"\u3000-\u303F\u3400-\u4DBF\u4E00-\u9FFF\uF900-\uFAFF\uFF00-\uFFEF]"
)


def _clean(t):
    return _ALLOWED.sub("", (t or "").replace("\u200b", " ")).strip()


def _register_font(pdf):
    for path in (
        r"C:\Windows\Fonts\simhei.ttf",
        r"C:\Windows\Fonts\msyh.ttc",
        r"C:\Windows\Fonts\Deng.ttf",
    ):
        try:
            pdf.add_font("cjk", "", path, uni=True)
            pdf.set_font("cjk", size=11)
            return
        except Exception:
            continue
    pdf.set_font("helvetica", size=11)


class _Pdf(FPDF):
    def __init__(self, theme):
        super().__init__(format="A4")
        self.theme = theme

    def header(self):
        # 每页铺底色（暗色主题也是整页着色）
        self.set_fill_color(*self.theme["bg"])
        self.rect(0, 0, 210, 297, "F")

    def footer(self):
        self.set_y(-12)
        self.set_font("cjk", size=8)
        self.set_text_color(*self.theme["muted"])
        self.cell(0, 8, f"拾语 · 智能笔记 · 第 {self.page_no()} 页", align="C")


def _content_width(pdf):
    return pdf.w - pdf.l_margin - pdf.r_margin


# 单页卡片内最多渲染的正文行数（5.5 行高 + 0.4 行距，35 行 ≈ 206，留足内边距与上下留白）。
_MAX_LINES_PER_PAGE = 35


def _card(pdf, theme, title, lines):
    title = _clean(title)
    lines = [_clean(l) for l in lines if _clean(l)]
    if not title and not lines:
        return
    w = _content_width(pdf)
    lh = 5.5
    text_w = w - 24

    # 按正文字号(10.5)把每行折成「单行」（每个子行不再换行），再按每页行数上限分片渲染，
    # 避免超长卡片（章节正文很长）背景溢出页面、正文跑到下一页却没有卡片底。
    pdf.set_font("cjk", size=10.5)
    flat = []
    for l in lines:
        wrapped = pdf.multi_cell(text_w, lh, l, dry_run=True, output="LINES")
        flat.extend(wrapped or [l])
    groups = [flat[i:i + _MAX_LINES_PER_PAGE] for i in range(0, len(flat), _MAX_LINES_PER_PAGE)]
    if not groups:
        groups = [[]]  # 仅标题

    for gi, chunk in enumerate(groups):
        _draw_card(pdf, theme, title if gi == 0 else "", chunk)


def _draw_card(pdf, theme, title, lines):
    """在单页内渲染一张完整卡片（可选标题 + 已折好、不会超宽的若干单行）。"""
    w = _content_width(pdf)
    lh = 5.5
    pad = 10.0  # 卡片上下内边距
    cx = pdf.l_margin + 8
    text_w = w - 24
    title_h = (lh + 3.0) if title else 0.0
    inner_h = title_h + len(lines) * (lh + 0.4)
    card_h = inner_h + pad

    if pdf.get_y() + card_h + 4 > pdf.page_break_trigger:
        pdf.add_page()

    y0 = pdf.get_y() + 1.5
    # 卡片底 + 描边
    pdf.set_fill_color(*theme["card"])
    pdf.set_draw_color(*theme["accent2"])
    pdf.rect(pdf.l_margin, y0, w, card_h, style="DF", round_corners=True, corner_radius=3)
    pdf.set_y(y0 + 5)

    if title:
        pdf.set_font("cjk", size=12.5)
        pdf.set_text_color(*theme["accent"])
        pdf.set_fill_color(*theme["accent"])
        pdf.ellipse(cx, pdf.get_y() + 2.2, 2.6, 2.6, "F")
        pdf.set_x(cx + 5)
        pdf.cell(0, lh, title)
        pdf.ln(lh + 2)

    if lines:
        pdf.set_font("cjk", size=10.5)
        pdf.set_text_color(*theme["text"])
        for l in lines:
            pdf.set_x(cx + 5)
            pdf.multi_cell(text_w, lh, l)
            pdf.ln(0.4)

    pdf.set_y(y0 + card_h + 4)


def _cover(pdf, theme, title):
    title = _clean(title) or "视频笔记"
    w = _content_width(pdf)
    lh = 7.0
    # 先按渲染字号(16)折行测量，避免测 11pt、画 16pt 导致标题溢出卡片。
    pdf.set_font("cjk", size=16)
    # 标题最多折两行
    lines = pdf.multi_cell(w - 16, lh, title, dry_run=True, output="LINES")
    lines = lines[:2] if len(lines) > 2 else lines
    h = len(lines) * lh + 16
    pdf.set_fill_color(*theme["accent"])
    pdf.rect(pdf.l_margin, pdf.get_y() + 2, w, h, style="F", round_corners=True, corner_radius=4)
    pdf.set_text_color(255, 255, 255)
    pdf.set_x(pdf.l_margin + 8)
    pdf.set_y(pdf.get_y() + 2 + 8)
    pdf.multi_cell(w - 16, lh, "\n".join(lines))
    pdf.set_y(pdf.get_y() + 6)


def _frame_seconds(t):
    """把 'MM:SS' / 'H:MM:SS' / 秒数解析成秒；无法解析返回 None。"""
    t = (t or "").strip()
    if not t:
        return None
    m = re.match(r"^(?:(\d+):)?(\d{1,2}):(\d{1,2}(?:[.,]\d+)?)$", t)
    if m:
        h = int(m.group(1)) if m.group(1) else 0
        return h * 3600 + int(m.group(2)) * 60 + float(m.group(3).replace(",", "."))
    try:
        return float(t)
    except ValueError:
        return None


def _assign_frames(chapters, frames):
    """把关键帧挂到对应章节：有时间戳的按时间落到覆盖区间，无时间戳的按顺序均摊。

    返回 {chapter_index: [frame, ...]}，实现「图文相呼应」而非独立画廊。
    """
    valid = [f for f in (frames or []) if isinstance(f, dict) and f.get("data")]
    assigned = {i: [] for i in range(len(chapters))}
    if not valid or not chapters:
        return assigned
    # 1) 有时间戳的帧：落到覆盖该时间点的章节（无覆盖则就近）
    for f in valid:
        sec = _frame_seconds(f.get("time"))
        if sec is None:
            continue
        idx = None
        for i, c in enumerate(chapters):
            st, en = c.get("start"), c.get("end")
            # 半开区间 [st, en)：帧时间恰等于章节起点（timeline[i].time == chapter[i].start）
            # 时归入本段，而不是上一段（上一段的 end 正是本段 start）。
            if isinstance(st, (int, float)) and isinstance(en, (int, float)) and st <= sec < en:
                idx = i
                break
        if idx is None:
            idx = min(
                range(len(chapters)),
                key=lambda i: abs((chapters[i].get("start") or 0) - sec),
            )
        assigned[idx].append(f)
    # 2) 无时间戳的帧（历史里的「关键帧 N」）按顺序均摊到各章节
    remaining = [f for f in valid if _frame_seconds(f.get("time")) is None]
    if remaining:
        n = len(chapters)
        for j, f in enumerate(remaining):
            idx = int(round(j * (n - 1) / max(1, len(remaining) - 1))) if len(remaining) > 1 else 0
            assigned[idx].append(f)
    return assigned


def _frame_grid(pdf, theme, frames):
    """在当前光标处渲染一个 2 列关键帧网格（带时间标签），并推进光标。"""
    import base64
    import io

    w = _content_width(pdf)
    gap = 6.0
    col_w = (w - gap) / 2.0
    img_h = col_w * 9.0 / 16.0
    row_h = img_h + 7.0

    row_y = None
    for i, f in enumerate(frames):
        col = i % 2
        if col == 0:
            if pdf.get_y() + row_h > pdf.page_break_trigger:
                pdf.add_page()
            row_y = pdf.get_y()
        x = pdf.l_margin + col * (col_w + gap)
        # 用 row_y（而非 get_y）定位，避免第一列的说明文字推动光标导致第二列错位。
        try:
            raw = base64.b64decode(f["data"])
            pdf.image(io.BytesIO(raw), x=x, y=row_y, w=col_w, h=img_h)
        except Exception:
            pdf.set_draw_color(*theme["accent2"])
            pdf.rect(x, row_y, col_w, img_h)
        cap = _clean(f.get("caption") or f.get("time") or "")[:28]
        if cap:
            pdf.set_font("cjk", size=8)
            pdf.set_text_color(*theme["muted"])
            pdf.set_xy(x, row_y + img_h + 1.5)
            pdf.cell(col_w, 5, cap, align="C")
        if col == 1:
            pdf.set_y(row_y + row_h)
    if len(frames) % 2 == 1:
        pdf.set_y(row_y + row_h)
    pdf.ln(2)


def _md_lines(md):
    """把 Markdown 文本拆成卡片行：标题保留为行、列表项转圆点、空行过滤。"""
    out = []
    for ln in (md or "").split("\n"):
        t = ln.strip()
        if not t:
            continue
        if t.startswith("## ") or t.startswith("# "):
            out.append(t.lstrip("#").strip())
        elif t.startswith("- ") or t.startswith("* "):
            out.append("· " + t[2:].strip())
        elif re.match(r"^\d+[.、]\s", t):
            out.append(t)
        else:
            out.append(t)
    return out


def _list_lines(items):
    return ["· " + x for x in items if _clean(x)]


def _comparison_card(pdf, theme, cmp_):
    lines = []
    head = _clean(cmp_.get("title")) or "对比"
    lines.append(head)
    lines.append("■ " + _clean(cmp_.get("left_label")))
    lines += ["  - " + _clean(p) for p in (cmp_.get("left_points") or []) if _clean(p)]
    lines.append("■ " + _clean(cmp_.get("right_label")))
    lines += ["  - " + _clean(p) for p in (cmp_.get("right_points") or []) if _clean(p)]
    _card(pdf, theme, "对比", lines)


def _timeline_card(pdf, theme, timeline):
    lines = []
    for t in timeline:
        tm = _clean(t.get("time")) if isinstance(t, dict) else ""
        body = ""
        if isinstance(t, dict):
            body = _clean(t.get("title")) or _clean(t.get("event")) or _clean(t.get("desc"))
        if body:
            lines.append((f"{tm}  {body}" if tm else body))
    _card(pdf, theme, "章节时间轴", lines)


def _mindmap_card(pdf, theme, mindmap):
    """思维导图:图形化水平树(节点框 + 阶梯连接线),对齐飞书 mermaid 导图形态。

    布局:根节点居左,主题分支向右展开,叶子为末级卡片;超页宽自动等比缩放,
    超页高逐节点翻页。
    """
    mm = mindmap if isinstance(mindmap, dict) else {}
    root = _clean(mm.get("root") or "视频总结") or "视频总结"
    children = [c for c in (mm.get("children") or [])
                if isinstance(c, dict) and c.get("title")]
    if not children:
        return

    box_w, box_h, gap_x, gap_y = 52.0, 7.5, 12.0, 3.0
    pdf.set_font("cjk", size=7.5)

    def depth(n):
        if not n.get("children"):
            return 0
        return 1 + max(depth(c) for c in n["children"])

    max_d = max(depth(c) for c in children) + 1
    total_w = box_w + (max_d + 1) * (box_w + gap_x)
    avail_w = _content_width(pdf)
    if total_w > avail_w:
        scale = avail_w / total_w
        box_w *= scale
        gap_x *= scale
        box_h *= scale
        gap_y *= scale
    x0 = pdf.l_margin + max(0.0, (avail_w - (box_w + (max_d + 1) * (box_w + gap_x))) / 2)

    def label_fit(text, max_w):
        t = _clean(text)
        if pdf.get_string_width(t) <= max_w:
            return t
        s = t
        while s and pdf.get_string_width(s + "…") > max_w:
            s = s[:-1]
        return (s + "…") if s else ""

    def draw(node, x, y, anchor, is_root):
        if y + box_h > 297 - 18:
            pdf.add_page()
            y = pdf.get_y() + 2
        if anchor:
            pdf.set_draw_color(*theme["accent2"])
            pdf.set_line_width(0.35)
            mid_x = anchor[0] + (x - anchor[0]) / 2
            pdf.line(anchor[0], anchor[1], mid_x, anchor[1])
            pdf.line(mid_x, anchor[1], mid_x, y + box_h / 2)
            pdf.line(mid_x, y + box_h / 2, x, y + box_h / 2)
        if is_root:
            pdf.set_fill_color(*theme["accent"])
            pdf.rect(x, y, box_w, box_h, "F", round_corners=True, corner_radius=1.5)
            pdf.set_text_color(255, 255, 255)
        else:
            pdf.set_fill_color(*theme["card"])
            pdf.set_draw_color(*theme["accent2"])
            pdf.rect(x, y, box_w, box_h, "DF", round_corners=True, corner_radius=1.5)
            pdf.set_text_color(*theme["text"])
        title = label_fit(node.get("title") or "", box_w - 4)
        pdf.set_xy(x + 2, y + box_h / 2 - 2.5)
        pdf.cell(box_w - 4, 5, title, align="C")
        anchor2 = (x + box_w, y + box_h / 2)
        kids = [k for k in (node.get("children") or []) if isinstance(k, dict)]
        if not kids:
            return y + box_h + gap_y
        cy = y + box_h + gap_y
        for c in kids:
            cy = draw(c, x + box_w + gap_x, cy, anchor2, False)
        return cy

    y = pdf.get_y() + 2
    y_end = draw({"title": root, "children": children}, x0, y, None, True)
    pdf.set_y(y_end + 2)


def _chapters(pdf, theme, chapters, chapter_frames=None):
    for i, c in enumerate(chapters or []):
        if not isinstance(c, dict):
            continue
        title = _clean(c.get("title")) or "正文"
        # 正文优先用 AI 润色版（与飞书笔记一致），缺省回退原文标点版
        text = c.get("polished") or c.get("text") or ""
        start = c.get("start")
        end = c.get("end")
        stamp = ""
        if isinstance(start, (int, float)) and isinstance(end, (int, float)):
            stamp = f"{_mmss(start)} - {_mmss(end)}"
        # 正文按段落拆行（保留换行），_card 内部逐行清洗
        paras = [p for p in (text.split("\n") if text else [])]
        _card(pdf, theme, f"{title}  {stamp}".strip(), paras)
        # 章节内联关键帧：图文相呼应
        frames = (chapter_frames or {}).get(i)
        if frames:
            _frame_grid(pdf, theme, frames)


def _mmss(sec):
    sec = max(0, int(sec))
    return f"{sec // 60:02d}:{sec % 60:02d}"


def build_pdf(title, structured, theme_id="cute", frames=None) -> bytes:
    s = structured or {}
    theme = THEMES.get(theme_id, THEMES["cute"])

    pdf = _Pdf(theme)
    _register_font(pdf)
    pdf.set_left_margin(15)
    pdf.set_right_margin(15)
    pdf.set_auto_page_break(auto=True, margin=20)
    pdf.add_page()

    _cover(pdf, theme, title or s.get("title") or "")

    chapters = s.get("chapters") or []
    chapter_frames = _assign_frames(chapters, frames)
    valid_frames = [f for f in (frames or []) if isinstance(f, dict) and f.get("data")]

    _card(pdf, theme, "本期定位", [s.get("position") or ""])
    _card(pdf, theme, "核心结论", _list_lines(s.get("highlights") or []))

    cmp_ = s.get("comparison")
    if isinstance(cmp_, dict) and cmp_.get("left_label"):
        _comparison_card(pdf, theme, cmp_)

    # 详细总结（蒸馏后的结构化总结，按 Markdown 行渲染，保留小节与列表）
    summary_lines = _md_lines(s.get("summary_md") or "")
    if summary_lines:
        _card(pdf, theme, "详细总结", summary_lines)

    # 精华速览（编号大纲 + 要点引述，与飞书笔记同步）
    essence = s.get("essence") or []
    if essence:
        lines = []
        for i, sec in enumerate(essence, 1):
            if not isinstance(sec, dict):
                continue
            lines.append(f"{i}. {_clean(sec.get('title') or '要点')}")
            for p in (sec.get("points") or []):
                if not isinstance(p, dict):
                    continue
                line = "  · " + _clean(p.get("title") or "")
                if p.get("quote"):
                    line += "：" + _clean(p.get("quote") or "")
                if p.get("time"):
                    line += "（" + _clean(p.get("time") or "") + "）"
                lines.append(line)
        if lines:
            _card(pdf, theme, "精华速览", lines)

    # 深度问答
    qa = [q for q in (s.get("qa") or []) if isinstance(q, dict) and q.get("q")]
    if qa:
        lines = []
        for q in qa:
            lines.append("Q：" + _clean(q.get("q") or ""))
            lines.append("A：" + _clean(q.get("a") or ""))
        _card(pdf, theme, "深度问答", lines)

    # 术语解释 + 目标受众 + 关键词
    glossary = [g for g in (s.get("glossary") or []) if isinstance(g, dict) and g.get("term")]
    audience = [a for a in (s.get("audience") or []) if _clean(a)]
    keywords = [k for k in (s.get("keywords") or []) if _clean(k)]
    if glossary or audience or keywords:
        lines = []
        for g in glossary:
            lines.append(_clean(g.get("term") or "") + "：" + _clean(g.get("def") or ""))
        if audience:
            lines.append("")
            lines.append("适合人群：" + "、".join(_clean(a) for a in audience))
        if keywords:
            lines.append("")
            lines.append("关键词：" + " · ".join(_clean(k) for k in keywords))
        _card(pdf, theme, "术语与受众", lines)

    # 思维导图（图形化水平树）
    _mindmap_card(pdf, theme, s.get("mindmap"))

    _timeline_card(pdf, theme, s.get("timeline") or [])

    _chapters(pdf, theme, chapters, chapter_frames)

    # 兜底：无章节时仍展示关键帧（结构化视图等无章节场景）
    if not chapters and valid_frames:
        _frame_grid(pdf, theme, valid_frames)

    summary = _clean(s.get("summary") or "")
    if summary:
        _card(pdf, theme, "一句话总结", [summary])

    out = pdf.output()
    return out if isinstance(out, bytes) else bytes(out)
