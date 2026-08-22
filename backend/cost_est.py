"""cost_est.py — 拾语 AI 总结成本估算（DeepSeek 峰谷定价，人民币）。

估算模型与 cleaner.py 的实际 LLM 调用结构对齐（阶段 × 次数 × 输入/输出规模）:
  map 抽取(n_blocks 次) → 主题聚合(1) → 终稿生成(1) → 章节润色(n_blocks 次)
  → (可选) 关键帧图注(1 次, 每图≈384 tok)。
定价表与 dsh-whale-widget 保持一致: 每百万 token 人民币, [空闲时段, 高峰时段];
高峰 = 每日 9:00–12:00 与 14:00–18:00（北京时间）。DeepSeek 调价时同步改这里。
"""
import math
import time

# 高峰时段（北京时间小时）
PEAK_HOURS = [(9, 12), (14, 18)]
# 每百万 token 人民币 [空闲, 高峰]
BASE_PRICE = {"hit": [0.05, 0.10], "miss": [1.5, 3.0], "out": [4.5, 9.0]}
PRO_PRICE = {"hit": [0.15, 0.30], "miss": [4.5, 9.0], "out": [13.5, 27.0]}
# 模型名包含匹配 → 定价档（vision-exp 与 flash 同价）
_MODEL_PRICE = {
    "deepseek-v4-pro": PRO_PRICE,
    "deepseek-v4-flash": BASE_PRICE,
    "deepseek-v4-flash-vision-exp": BASE_PRICE,
}

# 中文字符 → token 近似系数（中文约 1.5 字符/token）
CHARS_PER_TOKEN = 1.5
# 中文演讲语速估计（字/秒），未转录时按时长粗估
CHARS_PER_SEC = 4.0

# cleaner 各阶段系统提示词长度（字符，按实际模板近似）
_SYS_CHARS = {
    "extract": 640,
    "aggregate": 175,
    "generate": 1250,
    "polish": 130,
    "caption": 135,
}
_CAPTION_IMG_TOKENS = 384  # 单图 token 上限（DeepSeek 视觉文档）
_BLOCK_TARGET_CHARS = 1200
_MAX_BLOCKS = 28


def is_peak_time(now: float | None = None) -> bool:
    """当前是否高峰时段（北京时间）。"""
    ts = time.time() if now is None else now
    hour = (time.gmtime(ts + 8 * 3600).tm_hour)
    return any(a <= hour < b for a, b in PEAK_HOURS)


def price_table(model: str) -> dict:
    """按模型名选择定价档（pro 3 倍价，其余默认 flash 价）。"""
    m = (model or "").lower()
    for key, tbl in _MODEL_PRICE.items():
        if key in m:
            return tbl
    return BASE_PRICE


def estimate_clean_cost(model: str, text_chars: int | None = None,
                        duration_sec: float | None = None,
                        vision: bool | None = None, n_frames: int = 8,
                        now: float | None = None) -> dict:
    """估算一次完整 AI 清洗的成本。

    text_chars: 真实字幕字符数（转录后更准）；None 时按 duration_sec 估算。
    vision: None/True 按 8 帧图注估算，False 不计。
    返回 {cny, tokens: {input, output}, peak, duration_sec, n_blocks, model}
    """
    if text_chars and text_chars > 0:
        chars = text_chars
        dur = duration_sec or 0
    else:
        dur = duration_sec or 0
        chars = dur * CHARS_PER_SEC

    chars = max(chars, 200)
    n_blocks = max(1, min(math.ceil(chars / _BLOCK_TARGET_CHARS), _MAX_BLOCKS))
    block_chars = chars / n_blocks

    if n_frames > 8:
        n_frames = 8

    def tok(c: float) -> int:
        return int(round(c / CHARS_PER_TOKEN))

    in_tokens = 0
    out_tokens = 0

    # 1) map 抽取：n_blocks 次；输出含整理后正文(≈块正文量)+知识点+brief
    sys_t = tok(_SYS_CHARS["extract"])
    block_t = tok(block_chars)
    in_tokens += n_blocks * (sys_t + block_t + 12)
    out_tokens += n_blocks * (int(block_t * 1.15) + 150)

    # 2) 主题聚合 1 次：输入=系统+知识点列表(估算 16 字/点, 每块约 4 点)
    n_points = n_blocks * 4
    in_tokens += tok(_SYS_CHARS["aggregate"]) + n_points * 12
    out_tokens += 400

    # 3) 终稿生成 1 次：输入=系统+主题树+知识点+段概述(≈浓缩注入), 输出=summary_md+其余结构
    in_tokens += tok(_SYS_CHARS["generate"]) + n_points * 15 + n_blocks * 28 + 60
    out_tokens += 2800

    # 4) 章节润色：n_chapters 章节(与块数相当), 输出与章正文等量
    in_tokens += n_blocks * (tok(_SYS_CHARS["polish"]) + block_t)
    out_tokens += n_blocks * int(block_t * 1.0)

    # 5) 关键帧图注(可选)：1 次, 8 图
    if vision:
        in_tokens += tok(_SYS_CHARS["caption"]) + max(0, min(n_frames, 8)) * _CAPTION_IMG_TOKENS + 80
        out_tokens += 220

    peak = is_peak_time(now)
    tbl = price_table(model)
    miss_price = tbl["miss"][1 if peak else 0]
    out_price = tbl["out"][1 if peak else 0]
    cny = (in_tokens / 1e6) * miss_price + (out_tokens / 1e6) * out_price

    return {
        "cny": round(cny, 3),
        "tokens": {"input": in_tokens, "output": out_tokens},
        "peak": peak,
        "peak_text": "高峰时段(9-12/14-18)" if peak else "空闲时段",
        "duration_sec": round(dur),
        "n_blocks": n_blocks,
        "model": model,
    }


def estimate_jobs_cost(model: str, durations: list[float], vision: bool | None,
                       now: float | None = None) -> dict:
    """多分P/多任务汇总估算。durations: 每个分P时长(秒)。"""
    total_dur = sum(durations or [])
    dur_text = None
    # 多分P合成一个等效时长估算(若时长缺失用 0)
    est = estimate_clean_cost(model, text_chars=None, duration_sec=total_dur,
                              vision=vision, now=now)
    est["jobs"] = len(durations or [])
    est["total_duration_sec"] = round(total_dur)
    return est
