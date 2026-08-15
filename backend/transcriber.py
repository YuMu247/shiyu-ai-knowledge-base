"""GPU transcription (faster-whisper) + MFCC speaker diarization."""
import os

from . import config
config.add_dll_dirs()

import numpy as np
import librosa


def load_model(model_size="large-v3", device="cuda"):
    from faster_whisper import WhisperModel
    if model_size in ("large-v3", "large"):
        model_dir = config.resolve_model_dir()
        print(f"loading model from {model_dir}")
        return WhisperModel(model_dir, device=device, compute_type="float16")
    return WhisperModel(model_size, device=device, compute_type="float16")


def transcribe(model, audio_path: str, language: str, progress, pre_transcript=None, on_segment=None) -> list:
    """Return list of segments: {id, text, start, end, words}

    progress(msg, frac) — frac 是「转录阶段内」的相对进度 0..1，由调用方映射到总进度。

    on_segment(text) — 每识别出一段就回调一次（传该段文本），供前端做实时滚动字幕。

    If pre_transcript (from Bilibili official subtitles) is provided, use it
    directly — no GPU transcription needed.
    """
    if pre_transcript:
        progress("使用视频官方字幕…", 0.5)
        segs = [{"text": s["text"].strip(), "start": s.get("start", 0), "end": s.get("end", 0),
                 "words": [], "source": "subtitle"} for s in pre_transcript]
        if on_segment:
            for s in segs:
                on_segment(s["text"])
        return segs

    progress("正在转录（GPU）…", 0.0)
    segments, info = model.transcribe(
        audio_path,
        language=language or None,
        beam_size=5,
        vad_filter=True,
        word_timestamps=True,
        condition_on_previous_text=False,
    )
    # 用 VAD 后的总时长作分母，按段逐步推进（长视频也能看到进度条动）
    total = getattr(info, "duration_after_vad", 0) or getattr(info, "duration", 0) or 0
    segs = []
    for s in segments:
        segs.append({
            "text": s.text.strip(),
            "start": s.start,
            "end": s.end,
            "words": [{"w": w.word, "s": w.start, "e": w.end} for w in (s.words or [])],
            "source": "whisper",
        })
        if on_segment:
            on_segment(s.text.strip())
        if total:
            frac = min(s.end / total, 1.0)
            progress(f"正在转录… {int(frac * 100)}%", frac)
    return segs


def diarize(segs: list, audio_path: str, progress=None) -> list:
    """Assign speaker labels via MFCC + spectral clustering. Single-speaker safe.

    progress(msg, frac) — frac 是「说话人分离阶段内」的相对进度 0..1（可空）。
    """
    if progress:
        progress("正在分离说话人（加载音频）…", 0.0)
    try:
        y, sr = librosa.load(audio_path, sr=16000, mono=True)
    except Exception:
        for s in segs:
            s["speaker"] = "说话人1"
        return segs

    dur = len(y) / sr
    hop = 0.5
    n_win = max(1, int(dur / hop))
    feats, centers = [], []
    for i in range(n_win):
        if progress:
            progress(f"正在分离说话人… {int(i / n_win * 100)}%", i / n_win)
        st = i * hop
        en = min(dur, st + 0.5)
        if en - st < 0.3:
            continue
        seg = y[int(st*sr):int(en*sr)]
        if np.abs(seg).max() < 0.01:
            continue
        mfcc = librosa.feature.mfcc(y=seg, sr=sr, n_mfcc=13).mean(axis=1)
        rms = librosa.feature.rms(y=seg).mean()
        zcr = librosa.feature.zero_crossing_rate(seg).mean()
        f0, _, _ = librosa.pyin(seg, fmin=60, fmax=400, sr=sr)
        f0 = np.nanmean(f0) if np.any(~np.isnan(f0)) else 0.0
        feats.append(np.concatenate([mfcc, [rms, zcr, f0]]))
        centers.append((st + en) / 2)
    if len(feats) < 2:
        for s in segs:
            s["speaker"] = "说话人1"
        return segs

    feats = np.array(feats)
    mu, sd = feats.mean(0), feats.std(0) + 1e-9
    feats_n = (feats - mu) / sd

    from sklearn.cluster import AgglomerativeClustering
    from sklearn.metrics import silhouette_score
    best_k, best_s, labels = 1, 0.0, np.zeros(len(feats), dtype=int)
    for k in range(2, 5):
        if len(feats) <= k + 1:
            continue
        m = AgglomerativeClustering(n_clusters=k).fit(feats_n)
        try:
            s = silhouette_score(feats_n, m.labels_)
        except Exception:
            continue
        # require a reasonably separated clustering; if best silhouette is weak,
        # treat as a single speaker (typical for a single-person tutorial)
        if s > best_s:
            best_s, best_k, labels = s, k, m.labels_

    # Single-speaker heuristic: if the best clustering is only weakly separated
    # (<0.15 silhouette), collapse everything to one speaker.
    if best_s < 0.15:
        best_k, labels = 1, np.zeros(len(feats), dtype=int)

    win_spk = {}
    for i, c in enumerate(centers):
        win_spk[round(c, 2)] = int(labels[i])

    def vote(st, en):
        v = {}
        for wc, spk in win_spk.items():
            if st - 0.25 <= wc <= en + 0.25:
                v[spk] = v.get(spk, 0) + 1
        return max(v.items(), key=lambda x: x[1])[0] if v else 0

    for s in segs:
        s["speaker"] = f"说话人{vote(s['start'], s['end'])+1}"
    if progress:
        progress("正在分离说话人…", 1.0)
    return segs


def make_srt(segs: list) -> str:
    lines = []
    for i, s in enumerate(segs, 1):
        lines.append(str(i))
        lines.append(f"{fmt(s['start'])} --> {fmt(s['end'])}")
        lines.append(f"[{s['speaker']}] {s['text']}")
        lines.append("")
    return "\n".join(lines)


def fmt(sec):
    ms = int(round(sec * 1000))
    h, ms = divmod(ms, 3600000)
    m, ms = divmod(ms, 60000)
    s, ms = divmod(ms, 1000)
    return f"{h:02d}:{m:02d}:{s:02d},{ms:03d}"


def clean_with_ai(segs: list, api_config: dict, progress) -> dict:
    """Build a CuteNote-style structured note.

    With API key -> AI generates position/highlights/timeline/chapters/summary.
    Without      -> rule-based cleaning + mechanical chapter grouping.
    Returns {position, highlights, comparison, timeline, chapters, summary, duration_sec}
    """
    from . import cleaner
    if not api_config.get("api_key"):
        progress("未配置 AI 接口，使用基础清洗…", 0.82)
        return cleaner.rule_clean(segs)
    progress("开始多阶段知识整理（清洗→抽取→归纳→总结）…", 0.82)
    return cleaner.ai_clean(segs, api_config, progress)


def enrich(result: dict, frames: list, api_config: dict, progress=None):
    """章节对齐关键帧 + 画面说明 + 导图挂帧 + 总结融入画面（见 cleaner.enrich_with_frames）。"""
    from . import cleaner
    return cleaner.enrich_with_frames(result, frames, api_config, progress)
