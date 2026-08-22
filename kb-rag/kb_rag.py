"""本地 RAG 核心模块:Ollama bge-m3 向量化 + ChromaDB 持久化。

相对 segmentfault 那篇《本地 RAG 知识库搭建完全指南》的两点务实简化:
1. 不依赖 langchain —— 直接用 chromadb + Ollama REST API,依赖更少、更稳;
2. 不做 LLM 生成环节 —— 检索出的片段交给 DSH agent 自己综合回答,
   省掉 DeepSeek API 调用,私有文档全程不出本机。
"""
import hashlib
import json
import os
import shutil
from pathlib import Path

import requests

OLLAMA_URL = os.environ.get("OLLAMA_URL", "http://127.0.0.1:11434")
EMBED_MODEL = os.environ.get("KB_EMBED_MODEL", "bge-m3")

# ── 版本化向量库 ──────────────────────────────────────────────────────────
# 布局: chroma/current.txt(内容=生效版本目录名,v1/v2…) + chroma/v1/ chroma/v2/
# ingest 采用「复制当前库→新版本目录→应用变更→验证→原子切换」,失败自动回滚;
# 读取方(query/related/ingest 只读路径)一律走 chroma_dir(),永不直接写当前库。
CHROMA_ROOT = Path(__file__).parent / "chroma"
CURRENT_LINK = CHROMA_ROOT / "current.txt"
MANIFEST = Path(__file__).parent / "manifest.json"


def _version_of(name: str) -> int:
    try:
        return int(name.lstrip("v"))
    except ValueError:
        return 0


def _migrate_legacy() -> Path:
    """一次性迁移旧布局(chroma/ 下直接是库文件)到 v1 + current.txt。幂等。"""
    v1 = CHROMA_ROOT / "v1"
    if v1.is_dir() and (v1 / "chroma.sqlite3").exists():
        CURRENT_LINK.write_text("v1", "utf-8")
        return v1
    v1.mkdir(parents=True, exist_ok=True)
    for entry in list(CHROMA_ROOT.iterdir()):
        if entry.name in {"v1", "current.txt"} or entry.name.startswith("v"):
            continue
        target = v1 / entry.name
        if entry.is_dir():
            os.replace(entry, target)
        else:
            os.replace(entry, target)
    CURRENT_LINK.write_text("v1", "utf-8")
    return v1


def chroma_dir() -> Path:
    """返回当前生效的向量库版本目录(读取方入口)。"""
    if CURRENT_LINK.exists():
        name = (CURRENT_LINK.read_text("utf-8").strip() or "v1")
        return CHROMA_ROOT / name
    if (CHROMA_ROOT / "chroma.sqlite3").exists():
        return _migrate_legacy()
    return CHROMA_ROOT / "v1"


def chroma_next() -> Path:
    """返回下一个待写入的版本目录(已清空/不存在)。"""
    cur = chroma_dir()
    n = _version_of(cur.name) + 1
    return CHROMA_ROOT / f"v{n}"


def chroma_switch(new_dir: Path) -> None:
    """原子切换生效版本:先写 tmp 再 os.replace。"""
    tmp = CURRENT_LINK.with_suffix(".txt.tmp")
    tmp.write_text(new_dir.name, "utf-8")
    os.replace(tmp, CURRENT_LINK)


def chroma_retire(keep: int = 2) -> None:
    """清理过旧版本目录:保留当前生效版 + 最近 keep-1 代,删除更老的。"""
    cur = chroma_dir().resolve()
    versions = sorted(
        (p for p in CHROMA_ROOT.iterdir() if p.is_dir() and p.name.startswith("v")),
        key=lambda p: _version_of(p.name),
        reverse=True,
    )
    recent = [p for p in versions if p.resolve() != cur][:max(0, keep - 1)]
    keep_names = {cur.name, *[p.name for p in recent]}
    for old in versions:
        if old.name in keep_names or old.resolve() == cur:
            continue
        shutil.rmtree(old, ignore_errors=True)


def chroma_copy_to(new_dir: Path) -> None:
    """复制当前库到新版本目录(基础数据不动,变更只发生在副本上)。"""
    if new_dir.exists():
        shutil.rmtree(new_dir, ignore_errors=True)
    chroma_dir().mkdir(parents=True, exist_ok=True)
    shutil.copytree(chroma_dir(), new_dir)

# 中文友好分隔符,优先按段落/句子切,最后按字符硬切
SEPARATORS = ["\n\n", "\n", "。", "!", "?", ".", " ", ""]


def ollama_ready() -> bool:
    try:
        requests.get(OLLAMA_URL.rstrip("/") + "/api/tags", timeout=3)
        return True
    except requests.RequestException:
        return False


def embed_batch(texts: list) -> list:
    """Ollama 批量向量化。兼容新接口 /api/embed,旧接口 /api/embeddings 兜底。"""
    url = OLLAMA_URL.rstrip("/") + "/api/embed"
    resp = requests.post(url, json={"model": EMBED_MODEL, "input": texts}, timeout=900)
    if resp.status_code == 404:
        out = []
        for t in texts:
            r = requests.post(
                OLLAMA_URL.rstrip("/") + "/api/embeddings",
                json={"model": EMBED_MODEL, "prompt": t},
                timeout=900,
            )
            r.raise_for_status()
            out.append(r.json()["embedding"])
        return out
    resp.raise_for_status()
    return resp.json()["embeddings"]


def split_text(text: str, chunk_size: int = 512, overlap: int = 64) -> list:
    """按分隔符递归切分;最后一级按字符硬切并保留 overlap。"""
    if overlap >= chunk_size:
        raise ValueError("overlap must be < chunk_size")

    def rec(t: str, seps: list) -> list:
        if len(t) <= chunk_size:
            return [t] if t.strip() else []
        if not seps:
            out, start, step = [], 0, chunk_size - overlap
            while start < len(t):
                out.append(t[start:start + chunk_size])
                if start + chunk_size >= len(t):
                    break
                start += step
            return out
        sep = seps[0]
        parts = t.split(sep)
        result, buf = [], ""
        for p in parts:
            piece = p + sep
            if len(buf) + len(piece) > chunk_size:
                result.extend(rec(buf, seps[1:]))
                buf = piece
                while len(buf) > chunk_size:  # 单段超长,保留 overlap 尾巴继续推进
                    result.extend(rec(buf[:chunk_size], seps[1:]))
                    buf = buf[chunk_size - overlap:]
            else:
                buf += piece
        if buf:
            result.extend(rec(buf, seps[1:]))
        return [c for c in result if c.strip()]

    return rec(text.strip(), SEPARATORS)


def file_hash(path: Path) -> str:
    st = path.stat()
    return hashlib.md5(f"{st.st_size}-{st.st_mtime_ns}".encode()).hexdigest()
