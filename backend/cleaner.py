"""Transcript cleaning + structured note generation.

Produces a CuteNote-style structured result:
  {position, highlights[], comparison?, timeline[], chapters[], summary, summary_md,
   mindmap, duration_sec}

With an API key -> multi-stage map-reduce pipeline:
  1. rule clean (filler/ad/term fixes)
  2. chunk by char budget (sentence boundaries)
  3. MAP: per chunk -> knowledge points + cleaned text + chunk brief
  4. REDUCE 1: aggregate knowledge points into themes
  5. (optional) VISION: caption keyframes with a vision-capable model
  6. REDUCE 2: final generation from theme tree + knowledge + chunk briefs
     (+ frame captions) -> position / highlights / comparison / summary / summary_md
  7. deterministic enriched mindmap tree (type icons, detail, time, frame refs)

Without a key -> rule-based cleaning + mechanical chapter grouping.

The mindmap is no longer a plain text tree: every knowledge node carries
{type, detail, importance, time, frame} so the frontend can render a rich
mind map with icons, details, timestamps and keyframe thumbnails.
"""
import base64
import json
import os
import re

import httpx


# ---- Rule-based term fixes (no API key fallback) ----
TERM_FIXES = [
    ("SteeptiFusion", "Stable Diffusion"),
    ("Steepti", "Stable"),
    ("Steeped Fusion", "Stable Diffusion"),
    ("Steeped", "Stable"),
    ("Steable", "Stable"),
    ("GreedyCrew", "Gradio"),
    ("Gradit", "Gradio"),
    ("Comfort UI", "ComfyUI"),
    ("ComfortUI", "ComfyUI"),
    ("ConvUI", "ComfyUI"),
    ("康复UI", "ComfyUI"),
    ("康姆UI", "ComfyUI"),
    ("DeepSeq", "DeepSeek"),
    ("Deep Seq", "DeepSeek"),
    ("Deep Seek", "DeepSeek"),
    ("Deep Sea Harness", "DeepSeek Harness"),
    ("迪普西克", "DeepSeek"),
    ("LMM", "LLM"),
    ("LM插件", "LLM插件"),
    ("LM模块", "LLM模块"),
    ("LM上线", "LLM上线"),
    ("LM 上线", "LLM 上线"),
    ("有样输出", "有样学样输出"),
    ("DeepSick Harris", "DeepSeek Harness"),
    ("DeepSeek Harris", "DeepSeek Harness"),
    ("DeepSeek Haris", "DeepSeek Harness"),
    ("DeepSick Haris", "DeepSeek Harness"),
    ("DeepSeg Haris", "DeepSeek Harness"),
    ("DeepSick", "DeepSeek"),
    ("Deep Sick", "DeepSeek"),
    ("DeepSeg", "DeepSeek"),
    ("UI圈", "UI 渲染"),
    ("Engine Loop", "Agent Loop"),
    ("Edit路口", "Agent Loop"),
    ("edit 路口", "Agent Loop"),
    ("edit路口", "Agent Loop"),
]


def _rule_clean_text(t: str) -> str:
    # 注意:不能用 \b——Python re 里 CJK 也属 \w,\bLMM\b 匹配不到「LMM插件」这类
    # 中英交界。改用 ASCII 字母前瞻/后顾:只在「前后都不是英文字母」时替换。
    for bad, good in TERM_FIXES:
        pat = r"(?<![A-Za-z])" + re.escape(bad) + r"(?![A-Za-z])"
        t = re.sub(pat, good, t)
    t = t.replace(",", "，").replace("?", "？")
    return re.sub(r"\s+", " ", t).strip()


# 开头反复出现的口头禅/语气词（反复剥掉，直到稳定）。
_FILLER_LEAD = re.compile(
    r"^(?:然后|那么|所以|就是|就是说|其实|就是呢|那个|这个|呃|额|嗯+|啊+|哦+|哈+|嘿+|呀+|啧|嘶|对吧|你看|我们看|接下来|接下来呢|首先)\s*"
)
# 明显「求三连/广告」话术：整句丢弃。
_AD_PAT = re.compile(r"三连|投币|一键三连|求关注|求点赞|求三连|充电|打赏|加群|扫码")


def _clean_subtitle(t: str) -> str:
    """规则清洗单条字幕：去口头禅、去求三连/广告整句、修正专名。不做 LLM。"""
    t = (t or "").strip()
    if not t:
        return ""
    if _AD_PAT.search(t):
        return ""
    prev = None
    while prev != t:
        prev = t
        t = _FILLER_LEAD.sub("", t, count=1)
    return _rule_clean_text(t)


def fmt_mmss(sec):
    sec = max(0, int(sec))
    return f"{sec // 60:02d}:{sec % 60:02d}"


def fmt_srt(sec):
    ms = int(round(sec * 1000))
    h, ms = divmod(ms, 3600000)
    m, ms = divmod(ms, 60000)
    s, ms = divmod(ms, 1000)
    return f"{h:02d}:{m:02d}:{s:02d},{ms:03d}"


def group_segments(cleaned, n=7):
    """Mechanically group cleaned segments into n contiguous chapters."""
    if not cleaned:
        return []
    total = len(cleaned)
    size = max(1, total // n)
    chapters = []
    i = 0
    while i < total:
        chunk = cleaned[i:i + size]
        i += size
        title = f"第 {len(chapters) + 1} 段"
        text = "".join(f"{c['text']} " for c in chunk).strip()
        chapters.append({
            "start": chunk[0]["start"],
            "end": chunk[-1]["end"],
            "title": title,
            "text": text,
        })
    return chapters


# ---- Rule-based full result (no API key) ----
def rule_clean(segs):
    cleaned = [{
        "text": _clean_subtitle(s["text"]),
        "start": s["start"], "end": s["end"], "speaker": s["speaker"],
    } for s in segs]
    cleaned = [c for c in cleaned if c["text"]]
    chapters = group_segments(cleaned)
    duration = cleaned[-1]["end"] if cleaned else 0
    hint = "（未配置 AI 接口，未生成该部分。请在「设置」处填入 API Key，即可获得视频简介、核心结论、结构化总结与思维导图。）"
    return {
        "position": hint,
        "highlights": [],
        "comparison": None,
        "timeline": [],
        "chapters": chapters,
        "summary": "（未配置 AI 接口，未生成一句话总结。）",
        "summary_md": "",
        "mindmap": {"root": "视频总结", "children": []},
        "duration_sec": duration,
    }


# ---- LLM helpers ----

# 已知视觉模型名/前缀（用于自动探测的初始猜测；拿不准就走探针）
_VISION_HINT = re.compile(r"vision|vl|omni|gpt-4o|gpt-5|claude|gemini|qwen-vl|glm-4v|glm-4.5v|minimax", re.I)
# 模型级「是否支持图片」缓存：探测失败一次即记 False，避免每次任务都撞墙。
_VISION_CACHE = {}


def _model_supports_vision(api_config) -> bool | None:
    """返回 None=未知(需探测), True/False=已知。显式配置优先。"""
    explicit = api_config.get("vision")
    if explicit is True:
        return True
    if explicit is False:
        return False
    if "deepseek" in (api_config.get("base_url") or "").lower():
        return True  # DeepSeek 官方 API 视觉模型固定可用，无需探测
    model = (api_config.get("model") or "").lower()
    if model in _VISION_CACHE:
        return _VISION_CACHE[model]
    if _VISION_HINT.search(model):
        return None  # 名字像视觉模型，但仍以真实探测为准
    return None


def _remember_vision(api_config, ok: bool):
    model = (api_config.get("model") or "").lower()
    if model:
        _VISION_CACHE[model] = ok


def _chat_json(api_config, system, user, temperature, max_tokens,
               images=None, timeout=240):
    """OpenAI-compatible chat -> parsed JSON, one retry with error feedback.

    images: optional list of local JPEG file paths to attach as data-URL
    image parts (vision models only).
    """
    return _chat_impl(api_config, system, user, temperature, max_tokens,
                      images=images, timeout=timeout, as_json=True)


def _chat_text(api_config, system, user, temperature, max_tokens, timeout=240):
    """OpenAI-compatible chat -> 纯文本（润色等非结构化任务,带一次重试）。"""
    return _chat_impl(api_config, system, user, temperature, max_tokens,
                      images=None, timeout=timeout, as_json=False)


def _chat_impl(api_config, system, user, temperature, max_tokens,
               images=None, timeout=240, as_json=True):
    base_url = api_config.get("base_url") or "https://api.openai.com/v1"
    is_deepseek = "deepseek" in base_url.lower()
    # 视觉模型与文本模型解耦：DeepSeek 官方视觉请求固定走视觉模型，
    # 文本模型（如 deepseek-v4-flash）不支持图片，避免误用导致 400。
    model = api_config.get("model") or "gpt-4o-mini"
    if images and is_deepseek:
        model = api_config.get("vision_model") or "deepseek-v4-flash-vision-exp"
    body = {
        "model": model,
        "messages": [
            {"role": "system", "content": system},
            {"role": "user", "content": user},
        ],
        "temperature": temperature,
        "max_tokens": max_tokens,
    }
    if as_json:
        body["response_format"] = {"type": "json_object"}
    if images:
        parts = [{"type": "text", "text": user}]
        for p in images:
            try:
                with open(p, "rb") as f:
                    b64 = base64.b64encode(f.read()).decode()
                parts.append({
                    "type": "image_url",
                    "image_url": {"url": f"data:image/jpeg;base64,{b64}"},
                })
            except OSError:
                continue
        if len(parts) > 1:
            body["messages"][1]["content"] = parts
    # DeepSeek V4 默认思考模式会吃满 max_tokens，结构化 JSON 场景显式关掉。
    if is_deepseek:
        body["thinking"] = {"type": "disabled"}
    headers = {"Authorization": f"Bearer {api_config['api_key']}"}
    url = base_url.rstrip("/") + "/chat/completions"

    last_err = None
    for attempt in range(2):
        try:
            r = httpx.post(url, json=body, headers=headers, timeout=timeout)
            r.raise_for_status()
            content = r.json()["choices"][0]["message"]["content"]
            if not as_json:
                return content.strip()
            try:
                return json.loads(content)
            except Exception:
                m = re.search(r"\{[\s\S]*\}", content)
                if m:
                    return json.loads(m.group(0))
                last_err = "返回内容不是合法 JSON"
        except httpx.HTTPStatusError as e:
            last_err = f"HTTP {e.response.status_code}"
            # 图片不被接受（400/422 且提到图片）时立刻失败，不重试。
            if images:
                detail = (e.response.text or "")[:400].lower()
                if any(k in detail for k in ("image", "multimodal", "content_type", "invalid content", "图片")):
                    raise RuntimeError(f"VISION_UNSUPPORTED:{last_err}")
        except Exception as e:
            last_err = str(e)
        # 重试时把错误反馈给模型
        if as_json:
            user = user + f"\n\n（上一次输出无法解析：{last_err}。请严格只输出 JSON，不要输出任何解释文字。）"
        else:
            user = user + f"\n\n（上一次请求失败：{last_err}。请重新输出结果，不要任何解释文字。）"
    raise RuntimeError(f"AI 调用失败：{last_err}")


def _fmt_segs(segs):
    lines = []
    for i, s in enumerate(segs, 1):
        lines.append(f"{i}\t{fmt_srt(s['start'])}-->{fmt_srt(s['end'])}\t{s['speaker']}\t{s['text']}")
    return "\n".join(lines)


def _cap(s, n):
    s = (s or "").strip()
    return s if len(s) <= n else s[:n] + "…"


def _dedupe_junk(text: str):
    """确定性剔除重复卡死句（N-gram 紧邻重复只留一次，如「货币与薪水之间的货币与薪水之间的货币」）。

    窗口 6~16 字，步进 1；连续两窗口文本一致 → 后续重复窗口删除。
    """
    if not text:
        return text
    parts = list(text)
    i = 0
    windows: dict[str, int] = {}
    out = []
    skip_until = -1
    while i < len(parts):
        if i <= skip_until:
            i += 1
            continue
        found = False
        for w in range(6, min(16, len(parts) - i) + 1):
            cur = "".join(parts[i:i + w])
            nxt = "".join(parts[i + w:i + 2 * w])
            if cur == nxt:
                # 重复两轮以上（如三连）也一并跳过
                k = i + w
                while "".join(parts[k:k + w]) == cur:
                    k += w
                if cur in windows:
                    # 已知重复片段的第二轮：删除本窗口
                    skip_until = k - 1
                    found = True
                    break
                windows[cur] = i
                # 保留第一轮，跳过紧接着的重复
                out.extend(parts[i:i + w])
                skip_until = i + 2 * w - 1
                found = True
                break
        if not found:
            out.append(parts[i])
            i += 1
        else:
            i = skip_until + 1
    return "".join(out)


def _segment(cleaned, target=1200, max_blocks=28):
    """按字符数把清洗后的字幕切成语义块（段边界即句子边界，不切半句）。

    长视频自动放大 target，保证块数不超过 max_blocks，控制 LLM 调用量。
    """
    total_chars = sum(len(x["text"]) for x in cleaned)
    if total_chars > target * max_blocks:
        target = max(target, -(-total_chars // max_blocks))  # ceil
    blocks, buf, buf_start = [], [], None
    for c in cleaned:
        if buf_start is None:
            buf_start = c["start"]
        buf.append(c)
        if sum(len(x["text"]) for x in buf) >= target:
            blocks.append({"start": buf_start, "end": c["end"], "segs": buf})
            buf, buf_start = [], None
    if buf:
        blocks.append({"start": buf_start, "end": buf[-1]["end"], "segs": buf})
    return blocks


# ---- 阶段 1（map）：分段知识抽取 + 正文整理 + 段概述 ----
_EXTRACT_SYS = """你是视频知识整理引擎。对给定的一段视频字幕（可能含同音错别字、缺标点、口语噪音），同时完成三件事：

【任务一：整理正文】
把「字幕原文」整理成通顺可读的正文：补全标点（句号、逗号、问号等）、按语义分段（换行分隔）、修正明显的同音错别字与专名错误（模型/工具/人名，如「康复UI」→「ComfyUI」、「DeepSick Harris」→「DeepSeek Harness」）。注意：
- 这是「标点与分段整理」，不是总结：不许删减、不许缩写、不许概括、不许改写、不许新增原文没有的内容，必须完整保留原意。
- 口语填充词（然后/就是说/嗯/那/呢）可去掉；口语中重复、磕绊的碎句按语义合并成完整句子。
- 一个完整意思只放一段，禁止把一句话拆成两段；段的划分只放在语义边界。
- 中英文之间加一个空格（如「Agent Loop 的」「DSH 是」）；英文单词与术语（Agent Loop、System Prompt、Runtime）保持完整，禁止从单词中间拆行。

【任务二：抽取知识点】
只抽取可复用的有效知识：
- 概念、定义、原理（type=concept）
- 方法、工具、技巧（type=method）
- 操作步骤、流程、加载/卸载顺序等过程性内容（type=step）
- 数据、事实（type=data）；结论、判断标准、常见误区、坑（type=conclusion）
- 值得追问的问题（type=question）
每条：title ≤ 16 字、detail ≤ 45 字，必须具体、信息完整，禁止空洞（如「很重要」「讲了很多」）。importance 取 1~5。
- 同一主题下的相近知识点合并为一条，避免语义重复。
- type 严格按语义选择：过程/顺序归 step，判断/结论归 conclusion，勿混用。
无效内容（丢弃）：寒暄、闲聊、语气词、重复解释、与主题无关的个人感受、求三连、广告。

【任务三：本段概述】
brief：≤ 60 字，概括本段讲了什么，供后续全局总结使用，不评价、不发挥。

严格只输出 JSON：
{"points": [{"type": "concept|method|step|data|conclusion|question", "title": "简短标题≤14字", "detail": "具体说明≤45字", "importance": 1}], "text": "整理后的完整正文（加标点、分段落）", "brief": "本段概述≤60字"}"""


def _extract_knowledge(api_config, blk):
    """返回 (知识点列表, 整理后的正文文本, 本段概述)。正文是标点+分段的原文，不是总结。"""
    text = "".join(s["text"] for s in blk["segs"])
    if not text:
        return [], "", ""
    data = _chat_json(api_config, _EXTRACT_SYS, f"字幕原文：\n{text}", temperature=0.3, max_tokens=4000)
    if not isinstance(data, dict):
        return [], "", ""
    pts = data.get("points")
    out = []
    if isinstance(pts, list):
        for p in pts:
            if not isinstance(p, dict):
                continue
            title = (p.get("title") or "").strip()
            detail = (p.get("detail") or "").strip()
            if not title and not detail:
                continue
            imp = p.get("importance")
            out.append({
                "type": p.get("type") if p.get("type") in
                        ("concept", "method", "step", "data", "conclusion", "question") else "conclusion",
                "title": _cap(title or detail, 22),
                "detail": _cap(detail or title, 48),
                "importance": imp if isinstance(imp, int) and 1 <= imp <= 5 else 3,
            })
    body = (data.get("text") or "").strip()
    brief = (data.get("brief") or "").strip()
    return out, body, brief


# ---- 阶段 2（reduce 1）：主题聚合 ----
_AGGREGATE_SYS = """你是知识整理专家。下面是从一个视频中提取出的知识点列表（带编号）。

请把它们重新组织成 3~8 个逻辑主题，不要按视频出现顺序，而是按知识结构归纳。
每个知识点 id 必须且只能归入一个主题。主题名要贴合内容、具体（禁止「其他」「杂项」这类空泛词，除非知识点确实无法归类）。

严格只输出 JSON：
{"core_topic": "视频核心主题≤12字", "themes": [{"theme": "主题名≤8字", "knowledge_ids": [1,5,7]}]}"""


def _aggregate(api_config, knowledge):
    items = "\n".join(f"{k['id']}. [{k['type']}] {k['title']}：{k['detail']}" for k in knowledge)
    data = _chat_json(api_config, _AGGREGATE_SYS, f"知识点列表：\n{items}", temperature=0.2, max_tokens=3000)
    if not isinstance(data, dict):
        return {"core_topic": "", "themes": []}
    return data


# ---- 阶段 3（可选，vision）：关键帧画面说明 ----
_CAPTION_SYS = """你是画面理解助手。你会收到若干张按时间顺序排列的视频关键帧图片，以及每张图对应的大致时间点。

请对每张图输出一句画面说明：caption ≤ 30 字，描述画面中展示的实质信息（界面、图表、代码、演示内容、人物动作等），供文字总结引用；纯过渡画面/没有有效信息的输出空字符串。

严格只输出 JSON：{"captions": [{"index": 1, "caption": "…"}, …]}，index 与输入图片顺序一一对应。"""


def caption_frames(api_config, frames):
    """为关键帧生成画面说明。frames: [(path, mmss)]，最多取 8 张。

    画面理解统一走所配 API 的多模态模型（DeepSeek 官方为
    deepseek-v4-flash-vision-exp，自动解耦文本模型；其他 OpenAI 兼容
    接口用「文本模型 + 自动探测图片能力」，不支持则静默降级）。
    返回 {caption 列表(与 frames 等长) | None(不可用)}；失败静默降级。
    """
    if not frames:
        return None
    # 旧配置里的 "modlens" 等同 "api"：modlens 本地引擎已移除。
    provider = (api_config.get("vision_provider") or "api").strip().lower()
    if provider != "api":
        provider = "api"
    if _model_supports_vision(api_config) is False:
        return None
    sel = frames[:8]
    paths = [p for p, _ in sel if os.path.isfile(p)]
    if len(paths) < len(sel):
        return None
    user = "关键帧（按时间顺序）：\n" + "\n".join(f"图 {i+1}：约 {t}" for i, (_, t) in enumerate(sel))
    try:
        data = _chat_json(api_config, _CAPTION_SYS, user,
                          temperature=0.2, max_tokens=2000, images=paths, timeout=180)
        _remember_vision(api_config, True)
    except RuntimeError as e:
        if "VISION_UNSUPPORTED" in str(e):
            _remember_vision(api_config, False)
            return None
        raise
    except Exception:
        _remember_vision(api_config, False)
        return None
    if not isinstance(data, dict):
        return None
    caps = data.get("captions")
    if not isinstance(caps, list):
        return None
    out = [""] * len(frames)
    for c in caps:
        if isinstance(c, dict):
            try:
                idx = int(c.get("index", 0)) - 1
                if 0 <= idx < len(out):
                    out[idx] = _cap((c.get("caption") or "").strip(), 30)
            except (TypeError, ValueError):
                continue
    return out


# ---- 阶段 4（reduce 2）：终稿生成 ----
_GENERATE_SYS = """你是资深知识编辑。基于视频的完整知识体系，撰写一篇高质量视频笔记。你要「重构知识」，不是「复述时间线」——内容讲了什么、为什么重要、背后的逻辑与方法是什么，按内在结构重新组织。

【核心原则】
- 语言冷静、准确、有洞察，像资深领域专家在给同行写复盘，而不是填模板。
- 杜绝模板腔与套话：不要反复用「首先/然后/接着/最后」「值得一提的是」「总的来说」；不要出现「视频」「UP主」「本期」等元叙事词；不要用「核心内容/关键方法/重要结论」这类通用标题。
- 小节标题要贴合内容本身；段落有逻辑推进：是什么 → 为什么重要 → 关键机制/方法 → 结论与启示。
- 只写有价值的信息；宁可精炼，不要注水。
- 装饰（emoji/符号）不得挤压实质内容：先保证归纳质量，装饰只是点缀。

【硬性规则（优先级最高）】
1. 时间戳唯一性：全文时间戳只能引用「章节时间表」中出现的时刻；同一内容只标一个时间；禁止编造章节表之外的 mm:ss。无法定位的内容不标时间。
2. 严格基于原文：术语解释只收视频中实际出现的概念；深度问答的答案必须能在知识点明细/正文片段中找到依据；需要延伸时用【延伸】前缀明确标注（如"【延伸】建议分散投资"）；禁止脑补视频未提及的人物/数据/建议。
3. 定位准确：position 必须点明"视频通过什么内容、讲了什么核心问题"（如：通过副业增收与足球运动员暴富案例，引出标普500指数基金的普通人投资法），禁空泛（如"副业与投资理财的实用指南"）。
4. 去重：核心结论与精华速览合并；同一观点不要在多个模块重复表述；引用标注用 [mm:ss] 短格式，链接不出现。
5. 详细总结按章节组织：与「章节时间表」的章节标题/顺序保持一致。
6. 术语格式：glossary 每条 term 必须是 2~8 字的标准术语名（禁止用句子/短语/整句充当、禁止为空）；def 以动词或判断词开头（如「以…」「指…」「是…」「跟踪…」）且不得重复专业词；若某概念无法提炼出标准术语名，则不要作为术语条目输出，直接并入 summary_md，禁止硬造。

【输入说明】
- 核心主题 + 主题树：内容的知识骨架。
- 知识点明细：按主题归纳前的原始抽取，含编号/类型/标题/说明/时间点，是写总结的素材库。
- 各段概述：按时间顺序的段落摘要，帮助你把握全片脉络，避免遗漏。
- 关键帧画面说明（可选）：视频画面的描述。写总结时必须自然融入相关画面信息（如「演示中展示了…界面/图表」），让读者知道视频里发生了什么，而不只是说了什么。
- 章节时间表：实际切片章节的起始时间与标题（mm:ss 标题），是时间戳的唯一合法来源。

【输出结构】
严格只输出 JSON：
{
  "position": "一句话点明这段内容讲什么、对谁有用（≤24字，禁止出现『视频』『本期』字样）",
  "highlights": ["核心结论1", "核心结论2"],  // 3~6 条，每条≤30字，必须是结论或洞察，不是时间线复述
  "comparison": {"title":"对比标题","left_label":"左边对象名","left_points":["..."],"right_label":"右边对象名","right_points":["..."]} 或 null,  // 仅当内容本身是对比评测时才填，否则 null
  "summary": "全篇一句话结论（≤40字）",
  "summary_md": "详细总结（Markdown，飞书文档风 §）：用 2~5 个贴合内容的二级标题（## ）分节；每节：先一句总起（| 自然段，≤2行），再 3~6 条要点列表（- 要点），关键洞察用引用块（> 金句）；涉及视频具体位置处附加 [mm:ss] 时间戳（如 [08:23]）；全篇不要大段连续叙述，总 {target_len} 字。",
  "keywords": ["关键词1", "关键词2"],  // 4~8 个关键词（概念/工具/技术名词）
  "audience": ["受众描述1", "受众描述2"],  // 3~5 类目标受众，具体到人群（如「自动驾驶算法工程师」）
  "qa": [{"q": "问题1", "a": "回答1"}],  // 5~8 组深度问答：问题要具体，答案要有信息量（40~80字），基于原文；延伸建议加【延伸】前缀
  "glossary": [{"term": "专业词(2~8字，标准术语名)", "def": "一句话解释（≤40字，以动词/判断词开头，如『以…』『指…』『是…』『跟踪…』）"}],  // 3~6 个术语解释，仅收录正文实际出现的专名/缩写；term 不得为空/整句，不得重复专业词
}"""


def _generate(api_config, core_topic, themes, knowledge, style_prompt,
              chunk_briefs=None, frame_captions=None, duration_sec=0,
              chapter_map="", chapters=None):
    tree_lines = [f"核心主题：{core_topic or '（待定）'}"]
    for th in themes:
        kids = [k for k in knowledge
                if th.get("knowledge_ids") and k["id"] in th.get("knowledge_ids", [])]
        tree_lines.append(f"- {th.get('theme', '')}（{len(kids)} 条知识点）")
    tree = "\n".join(tree_lines)
    items = "\n".join(
        f"{k['id']}. [{k['type']}] {k['title']}：{k['detail']}（{k.get('time', '')}）"
        for k in knowledge)
    briefs = "\n".join(f"{i+1}. {b}" for i, b in enumerate(chunk_briefs or []) if b) or "（无）"
    # 章节时间表（时间戳唯一合法来源，且助力按章节组织详细总结）
    ch_lines = ""
    if chapters:
        ch_lines = "\n".join(
            f"{fmt_mmss(c.get('start') or 0)} {c.get('title') or ''}"
            for c in chapters)
    # 画面说明直接拼正文，格式「图N(时间)：caption」。frame_captions: [(time_str, caption)]
    caps = ""
    if frame_captions:
        cap_lines = [f"图{i}（{t}）：{c}" for i, (t, c) in enumerate(frame_captions, 1) if c]
        caps = "\n".join(cap_lines)
    mins = int(duration_sec // 60) if duration_sec else 0
    target_len = "250~400" if mins < 10 else ("400~800" if mins < 40 else "800~1500")
    user = (
        f"知识主题树：\n{tree}\n\n"
        f"知识点明细：\n{items}\n\n"
        f"各段概述（按时间顺序）：\n{briefs}\n\n"
        + (f"关键帧画面说明：\n{caps}\n\n" if caps else "")
        + (f"章节时间表（时间戳唯一合法来源）：\n{ch_lines}\n\n" if ch_lines else "")
        + f"视频时长约 {mins} 分钟。"
    )
    sys = _GENERATE_SYS.replace("{target_len}", target_len)
    if style_prompt and "[STRUCTURED_VIEW]" not in style_prompt:
        sys = f"{sys}\n\n【风格修饰（次要，不得违背上述核心原则与篇幅要求）】\n{style_prompt}"
    max_tokens = 6000
    mt = api_config.get("max_tokens")
    if isinstance(mt, int) and mt > 0:
        max_tokens = max(6000, mt)
    return _chat_json(api_config, sys, user, temperature=0.4, max_tokens=max_tokens, timeout=300)


# ---- 阶段 5：确定性构建富思维导图树 ----
def _build_mindmap(core_topic, themes, knowledge, theme_of, block_time, frame_of):
    root = _cap(core_topic, 12) or "视频总结"
    ordered, seen = [], set()
    by_theme = {}
    for k in knowledge:
        th = theme_of.get(k["id"], "其他")
        by_theme.setdefault(th, []).append(k)
        if th not in seen:
            seen.add(th)
            ordered.append(th)
    children = []
    for th in ordered:
        pts = sorted(by_theme[th], key=lambda p: -(p.get("importance") or 3))
        kids = []
        for p in pts:
            kids.append({
                "title": _cap(p["title"], 22),
                "detail": _cap(p["detail"], 48),
                "type": p.get("type") or "conclusion",
                "importance": p.get("importance") or 3,
                "time": block_time.get(p.get("block", -1), ""),
                "frame": frame_of.get(p["id"], -1),
                "children": [],
            })
        # 合并重复标题（相邻同标题去重，保留第一条富节点）
        dedup = []
        for kid in kids:
            if dedup and dedup[-1]["title"] == kid["title"]:
                continue
            dedup.append(kid)
        children.append({"title": _cap(th, 8), "detail": "", "type": "theme",
                         "importance": 0, "time": "", "frame": -1, "children": dedup})
    return {"root": root, "children": children}


def _build_chapters(blocks, knowledge, theme_of, block_text=None):
    """章节构建：按块分章（主题投票），并把「时长 > 3 分钟」的章在内部切分。

    切分规则：在章节 45%~70% 时长处找最近的块/语句边界切断；子章标题沿用
    主题名（若无法细分则标注「（上）/（下）」），保证每章 ≤3 分钟。
    """
    chapters, timeline = [], []
    for bi, blk in enumerate(blocks):
        ks = [k for k in knowledge if k.get("block") == bi]
        if ks:
            votes = {}
            for k in ks:
                th = theme_of.get(k["id"], "其他")
                votes[th] = votes.get(th, 0) + 1
            theme = max(votes.items(), key=lambda x: x[1])[0]
        else:
            theme = ""
        title = theme or f"第 {bi + 1} 段"
        text = (block_text or {}).get(bi) or " ".join(s["text"] for s in blk["segs"])
        start, end = float(blk["start"]), float(blk["end"])
        parts = [(start, end, title, text)]
        if end - start > 180 and len(blk["segs"]) >= 4:
            # 找累计时长接近 55% 的切点（句边界=seg 边界）
            dur = end - start
            target = start + dur * 0.55
            cut = None
            for i, s in enumerate(blk["segs"]):
                if s.get("start", 0) >= target:
                    cut = i
                    break
            if cut is None or cut < 2 or cut > len(blk["segs"]) - 2:
                cut = max(2, len(blk["segs"]) // 2)
            cut_start = blk["segs"][cut]["start"]
            cut_end = blk["segs"][cut - 1]["end"]
            t1 = " ".join(s["text"] for s in blk["segs"][:cut])
            t2 = " ".join(s["text"] for s in blk["segs"][cut:])
            parts = [(start, cut_end, title, t1), (cut_start, end, title, t2)]
        for (st, en, ttl, txt) in parts:
            chapters.append({"start": st, "end": en, "title": ttl, "text": txt})
            timeline.append({"time": fmt_mmss(st), "title": ttl, "desc": "",
                             "event": "", "frame": -1, "caption": ""})
    return chapters, timeline


def _norm_comparison(cmp_):
    if not isinstance(cmp_, dict) or not cmp_.get("left_label"):
        return None
    return cmp_


# ---- 全文润色排版 pass（正文第二版：AI 清洗+润色版）----
_POLISH_SYS = """你是视频正文编辑。下面是一段视频转录正文（可能含大量噪音），请清洗并润色，输出纯文本正文：

【必须处理】
1. 去转录噪音：重复卡死的词句（如「货币与薪水之间的货币与薪水之间的货币」）、语义崩坏的残句、语气词碎片；
2. 过滤与主线无关的插播片段（如纪录片中穿插的其它场景对话）；无法判断是否相关时保留但放在独立段；
3. 修正明显转录错误（结合上下文大胆修正，如「签证」→「合同」、「1.6 亿」→「1.6 亿美元合同金额」）；
4. 去除口语填充词（然后/那/呢/就是说/兄弟们）与无意义重复；
5. 短句按语义合并成完整句子：一个完整意思只放一段，段与段空一行；
6. 中英文之间加空格（「Agent Loop 的」）；英文术语保持完整，禁止单词中间拆行；
7. 保留说话人原意与全部实质信息——不新增原文没有的内容，不删除实质内容；
8. 如正文含明显主题转换，用「—— 主题转换 ——」分隔行标注；
9. 重复卡死的整句（同一短语紧邻出现两次以上）直接删除，只保留一次完整表达。

【禁止】
- 不输出标题、序号、解释、总结；
- 不脑补视频未提及的人物、数据；
- 不把修饰语写成一段、正文拆两段（完整意思只放一段）。

只输出清洗后的正文文本。"""


def _split_text_at(t: str, limit: int):
    """把长文本按接近 limit 的长度在句末/段落边界切开。"""
    if len(t) <= limit:
        return [t]
    out, buf = [], ""
    for ch in t:
        buf += ch
        if len(buf) >= limit and ch in "。！？\n":
            out.append(buf)
            buf = ""
    if buf:
        out.append(buf)
    return out


def polish_chapters(chapters, api_config, progress=None):
    """逐章润色正文（正文双版:chapters[i]['text']=原文标点版,['polished']=润色版）。

    长章按 3500 字分段润色后拼接;失败静默回退原文。返回润色是否全部成功。
    """
    if not api_config.get("api_key"):
        return False
    n = len(chapters)
    ok_all = True
    for i, ch in enumerate(chapters):
        text = (ch.get("text") or "").strip()
        if not text:
            ch["polished"] = ""
            continue
        if progress:
            progress(f"全文润色排版 {i + 1}/{n}…", 0.945 + 0.015 * (i + 1) / max(1, n))
        pieces = []
        for seg in _split_text_at(text, 3500):
            try:
                out = _chat_text(api_config, _POLISH_SYS, seg,
                                 temperature=0.3, max_tokens=6000, timeout=240)
                pieces.append(out.strip())
            except Exception:
                ok_all = False
                pieces.append(seg)
        ch["polished"] = "\n\n".join(p for p in pieces if p)
    return ok_all


def _build_essence(themes, knowledge, theme_of):
    """精华速览:主题分节 + 要点(标题+引述+时间点)。确定性构建,零额外 LLM 成本。"""
    sections = []
    for th in themes:
        kids = [k for k in knowledge if theme_of.get(k["id"]) == th.get("theme")]
        if not kids:
            continue
        kids = sorted(kids, key=lambda x: -(x.get("importance") or 3))
        sections.append({
            "title": th.get("theme") or "其他",
            "points": [
                {"title": k["title"], "quote": k["detail"], "time": k.get("time", "")}
                for k in kids
            ],
        })
    if not sections and knowledge:
        sections = [{
            "title": "要点",
            "points": [{"title": k["title"], "quote": k["detail"], "time": k.get("time", "")}
                       for k in knowledge],
        }]
    return sections


def _to_seconds(v):
    if v is None:
        return None
    if isinstance(v, (int, float)):
        return float(v)
    s = str(v).strip()
    m = re.match(r"^(?:(\d+):)?(\d+):(\d+(?:[.,]\d+)?)$", s)
    if m:
        h = int(m.group(1)) if m.group(1) else 0
        return h * 3600 + int(m.group(2)) * 60 + float(m.group(3).replace(",", "."))
    try:
        return float(s)
    except ValueError:
        return None


# ---- AI structured note (multi-stage, default mode) ----
def ai_clean(segs, api_config, progress=None):
    style_prompt = (api_config.get("style_prompt") or "").strip()
    if "[STRUCTURED_VIEW]" in style_prompt:
        return _ai_clean_structured(segs, api_config, progress)

    # 1. 规则清洗（去语气词/求三连/口头禅，修正专名）
    cleaned = []
    for s in segs:
        t = _clean_subtitle(s["text"])
        if t:
            cleaned.append({"text": t, "start": s["start"], "end": s["end"],
                            "speaker": s.get("speaker", "")})
    if not cleaned:
        return rule_clean(segs)

    # 2. 语义分段（段边界即句子边界；长视频自动放大块预算，控制调用量）
    blocks = _segment(cleaned)
    if not blocks:
        return rule_clean(segs)

    # 3. map：分段知识抽取 + 正文标点整理 + 段概述
    knowledge = []
    block_text = {}
    chunk_briefs = []
    block_time = {}
    n_blocks = len(blocks)
    for bi, blk in enumerate(blocks):
        if progress:
            progress(f"逐段提炼知识 {bi + 1}/{n_blocks}…",
                     0.80 + 0.08 * (bi + 1) / n_blocks)
        try:
            pts, body, brief = _extract_knowledge(api_config, blk)
        except Exception:
            pts, body, brief = [], "", ""
        if brief:
            chunk_briefs.append(brief)
        # 正文：模型整理结果若明显偏短（可能被截断/未返回），回退原文拼接。
        raw = "".join(s["text"] for s in blk["segs"])
        raw = _dedupe_junk(raw)
        block_text[bi] = _dedupe_junk(body) if len(body) >= len(raw) * 0.5 else raw
        for p in pts:
            knowledge.append({**p, "block": bi, "id": len(knowledge) + 1})
        block_time[bi] = fmt_mmss(blk["start"])

    if not knowledge:
        return rule_clean(segs)

    # 4. reduce 1：主题聚合
    if progress:
        progress("归纳知识主题…", 0.9)
    try:
        agg = _aggregate(api_config, knowledge)
    except Exception:
        agg = {"core_topic": "", "themes": []}
    themes = agg.get("themes") if isinstance(agg, dict) else None
    themes = [t for t in (themes or []) if isinstance(t, dict) and t.get("theme")]
    core_topic = (agg.get("core_topic") if isinstance(agg, dict) else "") or ""

    # 主题归属（聚合失败或未覆盖 → 兜底「其他」）
    theme_of = {}
    for th in themes:
        for kid in (th.get("knowledge_ids") or []):
            try:
                theme_of[int(kid)] = (th.get("theme") or "").strip()
            except (TypeError, ValueError):
                continue
    for k in knowledge:
        theme_of.setdefault(k["id"], "其他")

    # 5. reduce 2：终稿生成（主题树 + 知识点 + 段概述 + 章节时间表 全量注入）
    if progress:
        progress("撰写总结与导图…", 0.94)
    duration = segs[-1]["end"] if segs else 0
    # 章节 + 时间轴 先确定性构建（供终稿 prompt 作为时间戳唯一来源；>3min 自动细分）
    chapters, timeline = _build_chapters(blocks, knowledge, theme_of, block_text)
    try:
        gen = _generate(api_config, core_topic, themes, knowledge, style_prompt,
                        chunk_briefs=chunk_briefs, duration_sec=duration,
                        chapters=chapters)
    except Exception:
        gen = {}
    if not isinstance(gen, dict):
        gen = {}
    # 生成失败兜底：用知识点拼一份确定性总结，绝不静默给空结果。
    if not (gen.get("summary_md") or gen.get("summary")):
        gen = _fallback_generate(core_topic, themes, knowledge, theme_of, chunk_briefs)

    # 6. 确定性构建富思维导图树（frame 归属在 enrich_with_frames 阶段回填）
    mindmap = _build_mindmap(core_topic, themes, knowledge, theme_of, block_time, {})

    # 7. 全文润色排版 pass：正文第二版（polished），失败静默回退原文
    polish_chapters(chapters, api_config, progress)

    # 8. 精华速览（确定性构建，主题分节 + 要点/引述/时间点）——独立内容模块，保留展示
    essence = _build_essence(themes, knowledge, theme_of)

    def _norm_list(v, n=None):
        if not isinstance(v, list):
            return []
        return [x.strip() for x in v if isinstance(x, str) and x.strip()][: (n or len(v) or 1)]

    qa = []
    for item in (gen.get("qa") or []):
        if isinstance(item, dict) and (item.get("q") or "").strip() and (item.get("a") or "").strip():
            qa.append({"q": item["q"].strip(), "a": item["a"].strip()})
    glossary = []
    for item in (gen.get("glossary") or []):
        if not isinstance(item, dict):
            continue
        term = (item.get("term") or "").strip()
        gdef = (item.get("def") or "").strip()
        # 容错 1：term 为空 → 从 def 拆分（「术语：解释」式写法的冒号前段）
        if not term and re.match(r"^[^：:]{2,14}[：:]", gdef):
            m2 = re.match(r"^([^：:]{2,14})[：:]\s*(.*)$", gdef)
            if m2:
                term, gdef = m2.group(1).strip(), m2.group(2).strip()
        # 容错 2：def 开头自带术语名（「★★ 指数基金：跟踪…」或「指数基金——跟踪…」）→ 拆分
        if not term:
            m3 = re.match(r"^[\*★\s]*([^：:，。,；]{2,12})[：:——]\s*(.+)$", gdef)
            if m3:
                term, gdef = m3.group(1).strip(), m3.group(2).strip()
        # 容错 3：仍无术语名 → 用解释首句前 6 字兜底（绝不整句当解释裸显）
        if not term:
            seg = re.split(r"[，,。；;]", gdef, 1)[0]
            term = seg.strip()[:8] or "术语"
        if term and gdef:
            glossary.append({"term": term, "def": gdef})

    def _norm_audience(v):
        """受众容错：LLM 可能输出单条长串（含分隔符/空格/句式）→ 拆分成规范小标签。

        拆分两层：① 人群类词（年轻人/人群/新手/用户/投资者…）后的空格；
        ② 超长片段再按语句连接词（关注/对/适合/面向/需要…）前的空格切分。
        最后超长项截断，绝不整句当标签。
        """
        anchor = re.compile(r"(?<=[群人新手用户投资者从业者爱好者])[\s]+")
        joiner = re.compile(r"\s+(?=(关注|对|适合|面向|需要|寻求|希望|想))")
        out = []
        if not isinstance(v, list):
            v = [v]
        for raw in v:
            if not isinstance(raw, str):
                continue
            for piece0 in re.split(r"[，,；;、|\n\t]+", raw):
                piece = piece0.strip().strip('"“”')
                if not piece:
                    continue
                subs = anchor.split(piece)
                queue = list(subs)
                while queue:
                    p = queue.pop(0).strip().strip('"“”')
                    if not p:
                        continue
                    if len(p) > 16:
                        parts = joiner.split(p)
                        if len(parts) > 1:
                            queue = parts[1:] + queue
                            p = parts[0].strip()
                    if len(p) > 14:
                        p = p[:14].rstrip("的")
                    if len(p) >= 4:
                        out.append(p)
        return out[:6]

    return {
        "position": (gen.get("position") or "").strip(),
        "highlights": [h.strip() for h in (gen.get("highlights") or []) if h and h.strip()],
        "comparison": _norm_comparison(gen.get("comparison")),
        "timeline": timeline,
        "chapters": chapters,
        "summary": (gen.get("summary") or "").strip(),
        "summary_md": (gen.get("summary_md") or "").strip(),
        "mindmap": mindmap,
        "essence": essence,
        "keywords": _norm_list(gen.get("keywords"), 8),
        "audience": _norm_audience(gen.get("audience")),
        "qa": qa[:8],
        "glossary": glossary[:8],
        "duration_sec": duration,
        # 内部中间态（enrich_with_frames 用完后清除，不写入最终结果）：
        "_core_topic": core_topic,
        "_themes": themes,
        "_knowledge": knowledge,
        "_blocks": blocks,
        "_theme_of": theme_of,
        "_chunk_briefs": chunk_briefs,
    }


def _fallback_generate(core_topic, themes, knowledge, theme_of, chunk_briefs):
    """AI 终稿失败时的确定性兜底：用已抽取的知识点拼出可用的总结。"""
    tree_lines = []
    for th in themes:
        kids = [k for k in knowledge if theme_of.get(k["id"]) == th.get("theme")]
        if not kids:
            continue
        tree_lines.append(f"## {th.get('theme', '')}")
        for k in kids[:5]:
            tree_lines.append(f"- {k['title']}：{k['detail']}")
    summary_md = "\n".join(tree_lines) if tree_lines else "\n".join(
        f"- {k['title']}：{k['detail']}" for k in knowledge[:10])
    return {
        "position": _cap(core_topic, 24) or "知识点汇总",
        "highlights": [_cap(f"{k['title']}：{k['detail']}", 30) for k in knowledge[:5]],
        "comparison": None,
        "summary": _cap(" / ".join(k["title"] for k in knowledge[:4]), 40),
        "summary_md": summary_md,
    }


def enrich_with_frames(result, frames, api_config, progress=None):
    """结果增强阶段（在章节生成后、写盘前调用）：
    1. 把章节对齐的关键帧与时间轴/导图节点挂接（frame 索引）；
    2. 视觉模型可用时为关键帧生成画面说明（caption），回填时间轴；
    3. 若拿到了画面说明，二次调用终稿生成，把画面信息融入总结正文；
    4. 按 frame 归属重建思维导图（节点带关键帧引用）。

    frames: [(path, mmss)]，与 timeline 顺序对齐（每章一帧）。
    返回 (frames 列表, vision_used)。
    """
    result.setdefault("timeline", [])
    result.setdefault("mindmap", {"root": "", "children": []})

    knowledge = result.pop("_knowledge", [])
    blocks = result.pop("_blocks", [])
    theme_of = result.pop("_theme_of", {})
    chunk_briefs = result.pop("_chunk_briefs", [])
    themes = result.pop("_themes", [])
    core_topic = result.pop("_core_topic", "")

    n = min(len(frames), len(result["timeline"]))
    times = [t for _, t in frames]
    captions = [""] * len(frames)
    vision_used = False

    # 画面说明（视觉模型，自动探测；失败静默降级）
    if api_config.get("api_key") and frames and n > 0:
        if progress:
            progress("结合关键帧画面分析…", 0.96)
        try:
            caps = caption_frames(api_config, frames)
            if caps is not None:
                captions = caps
                vision_used = True
        except Exception:
            pass

    # 时间轴挂帧 + 图注
    for i in range(n):
        result["timeline"][i]["frame"] = i
        result["timeline"][i]["caption"] = captions[i]
    if vision_used:
        result["vision"] = True

    # 知识节点 → 最近关键帧（按块开始时间；帧与块相差 >2 分钟不强挂）
    block_start = {bi: blk["start"] for bi, blk in enumerate(blocks)}
    frame_sec = [_to_seconds(t) for t in times]
    frame_of = {}
    for k in knowledge:
        st = block_start.get(k.get("block"))
        best, best_d = -1, None
        if st is not None:
            for i, v in enumerate(frame_sec):
                if v is None:
                    continue
                d = abs(v - st)
                if best_d is None or d < best_d:
                    best_d, best = d, i
        frame_of[k["id"]] = best if best_d is not None and best_d <= 120 else -1

    # 用 frame 归属重建导图
    block_time = {bi: fmt_mmss(blk["start"]) for bi, blk in enumerate(blocks)}
    result["mindmap"] = _build_mindmap(
        core_topic or result["mindmap"].get("root", ""),
        themes, knowledge, theme_of, block_time, frame_of,
    )

    # 画面信息融入总结正文（有有效图注且非兜底结果时）
    frame_caps = list(zip(times, captions))
    if vision_used and any(c for _, c in frame_caps) and knowledge:
        if progress:
            progress("结合画面修订总结…", 0.97)
        try:
            gen = _generate(api_config, core_topic, themes, knowledge,
                            (api_config.get("style_prompt") or "").strip(),
                            chunk_briefs=chunk_briefs,
                            frame_captions=frame_caps,
                            duration_sec=result.get("duration_sec") or 0)
            if isinstance(gen, dict):
                if (gen.get("position") or "").strip():
                    result["position"] = gen["position"].strip()
                hl = [h.strip() for h in (gen.get("highlights") or []) if h and h.strip()]
                if hl:
                    result["highlights"] = hl
                cmp_ = _norm_comparison(gen.get("comparison"))
                if cmp_:
                    result["comparison"] = cmp_
                if (gen.get("summary") or "").strip():
                    result["summary"] = gen["summary"].strip()
                if (gen.get("summary_md") or "").strip():
                    result["summary_md"] = gen["summary_md"].strip()
        except Exception:
            pass

    return frames, vision_used


# ---- AI structured view (JSON summary schema, legacy) ----
STRUCTURED_PROMPT = """你是一名专业的视频笔记整理助手。用户会给你一段带编号、时间戳和说话人标记的视频转录文本。

请基于转录内容整理成一份【结构化视图】笔记，并修正明显的专有名词错误、语病、错别字、口误。正文要完整，不缩写、不新增内容。

严格按以下 JSON 输出，不要输出任何其他文字：
{
  "title": "视频标题",
  "one_liner": "一句话总结",
  "summary_md": "详细总结（Markdown，可包含 ## 小节、列表）",
  "key_points": ["要点1", "要点2", "要点3"],
  "keywords": ["关键词1", "关键词2"],
  "timeline": [{"time": "00:30", "event": "关键事件"}],
  "sentiment": "整体情感倾向"
}"""


def _ai_clean_structured(segs, api_config, progress=None):
    """结构化视图模式：单次调用（保留兼容），仅在其结果上补一层 mindmap。"""
    if progress:
        progress("生成结构化视图…", 0.82)
    user_content = "视频转录文本（编号 | 时间戳 | 说话人 | 内容）：\n" + _fmt_segs(segs)
    try:
        data = _chat_json(api_config, STRUCTURED_PROMPT, user_content,
                          temperature=0.4, max_tokens=6000)
    except Exception:
        return rule_clean(segs)
    if not isinstance(data, dict):
        return rule_clean(segs)

    chapters = []
    for c in (data.get("chapters") or []):
        start = _to_seconds(c.get("start"))
        end = _to_seconds(c.get("end"))
        text = (c.get("text") or "").strip()
        if not text or start is None:
            continue
        chapters.append({"start": start, "end": end if end is not None else start,
                         "title": c.get("title") or "", "text": text})
    if len(chapters) < 2:
        cleaned = [{"text": _clean_subtitle(s["text"]), "start": s["start"],
                    "end": s["end"], "speaker": s["speaker"]} for s in segs]
        chapters = group_segments(cleaned)

    key_points = [k.strip() for k in (data.get("key_points") or []) if k and k.strip()]
    mindmap = {"root": _cap(data.get("title"), 10) or "视频总结",
               "children": [{"title": _cap(kp, 14), "detail": "", "type": "conclusion",
                             "importance": 3, "time": "", "frame": -1, "children": []}
                            for kp in key_points]}

    return {
        "mode": "structured",
        "title": (data.get("title") or "").strip(),
        "one_liner": (data.get("one_liner") or "").strip(),
        "summary_md": (data.get("summary_md") or "").strip(),
        "key_points": key_points,
        "keywords": [k.strip() for k in (data.get("keywords") or []) if k and k.strip()],
        "timeline": data.get("timeline") or [],
        "sentiment": (data.get("sentiment") or "").strip(),
        "chapters": chapters,
        "mindmap": mindmap,
        "duration_sec": segs[-1]["end"] if segs else 0,
    }
