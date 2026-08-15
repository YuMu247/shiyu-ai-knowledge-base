"""modlens 视觉引擎集成：关键帧画面说明（本地 antigravity-cli / claude-cli，免 API Key）。

modlens = "Plug-in vision for text-only LLMs"：`modlens analyze -i <图> -o <json>`
输出结构化证据（layout/ocr/semantics/summary），我们取 summary 作为帧图注。
与 LLM API 的图片分析互为替代：文本总结走 API，画面理解走 modlens（本机登录态）。
"""
import concurrent.futures
import json
import os
import subprocess

from . import nodetools

# 图注提示词：要实质信息（界面/图表/代码/字幕要点），不要流水账。
_CAPTION_PROMPT = (
    "用一句话（不超过30字）说明画面展示的实质内容：界面、图表、代码、"
    "演示内容或字幕要点均可；若是人物讲话画面，描述场景并概括字幕主题；"
    "没有有效信息则输出『无』"
)

# 每帧超时（ms）：antigravity-cli 单帧实测约 10-15s，留足余量。
_PER_FRAME_TIMEOUT_MS = 150_000
_MAX_WORKERS = 3


def _resolve_modlens_cmd():
    """返回 modlens 命令 argv 前缀（[node, cli.js]）或 None。

    优先全局安装（%APPDATA%\\npm\\node_modules\\@liustack\\modlens\\dist\\main.js），
    其次 npx-cli（node 同目录 node_modules/npm/bin/npx-cli.js）。
    """
    node = nodetools.find_node()
    if not node:
        return None
    npm = nodetools.npm_dir()
    cli = os.path.join(npm, "node_modules", "@liustack", "modlens", "dist", "main.js")
    if os.path.isfile(cli):
        return [node, cli]
    npx = os.path.join(os.path.dirname(node), "node_modules", "npm", "bin", "npx-cli.js")
    if os.path.isfile(npx):
        return [node, npx, "--yes", "@liustack/modlens"]
    return None


def _run_one(args, out_path, timeout):
    r = subprocess.run(
        args + ["-o", out_path],
        capture_output=True, timeout=timeout,
        env=nodetools.shell_env_with_path(),
        creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0) if os.name == "nt" else 0,
    )
    return r.returncode == 0


def caption_frames_modlens(frames, max_workers=_MAX_WORKERS):
    """用 modlens 为关键帧生成画面说明。frames: [(path, mmss)]。

    返回与 frames 等长的 caption 列表；全部为空或 modlens 不可用时返回 None。
    并发 max_workers 帧并行（antigravity-cli 支持多会话，实测稳定）。
    """
    cmd = _resolve_modlens_cmd()
    if not cmd:
        return None
    base = nodetools.shell_env_with_path()
    timeout_s = _PER_FRAME_TIMEOUT_MS / 1000 + 30

    def one(item):
        i, (path, _t) = item
        if not os.path.isfile(path):
            return i, ""
        out_path = path + ".modlens.json"
        args = cmd + ["analyze", "-i", path, "--prompt", _CAPTION_PROMPT,
                      "--timeout", str(_PER_FRAME_TIMEOUT_MS)]
        try:
            r = subprocess.run(
                args + ["-o", out_path],
                capture_output=True, timeout=timeout_s, env=base,
            )
            if r.returncode != 0:
                return i, ""
            with open(out_path, "r", encoding="utf-8") as f:
                data = json.load(f)
            res = data.get("result") if isinstance(data, dict) else {}
            cap = ""
            if isinstance(res, dict):
                cap = (res.get("summary") or "").strip()
                if not cap:
                    sem = res.get("semantics")
                    cap = (sem.get("scene") or "").strip() if isinstance(sem, dict) else ""
            if cap in ("无", "None", "N/A"):
                cap = ""
            cap = cap.strip("。. ")
            # 截断加省略号,避免生成「…的架」这种断尾句
            return i, cap if len(cap) <= 40 else cap[:39] + "…"
        except Exception:
            return i, ""
        finally:
            try:
                os.remove(out_path)
            except OSError:
                pass

    captions = [""] * len(frames)
    try:
        with concurrent.futures.ThreadPoolExecutor(max_workers=max_workers) as ex:
            for i, c in ex.map(one, enumerate(frames)):
                captions[i] = c
    except Exception:
        return None
    return captions if any(captions) else None
