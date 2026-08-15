"""本地 RAG 核心模块:Ollama bge-m3 向量化 + ChromaDB 持久化。

相对 segmentfault 那篇《本地 RAG 知识库搭建完全指南》的两点务实简化:
1. 不依赖 langchain —— 直接用 chromadb + Ollama REST API,依赖更少、更稳;
2. 不做 LLM 生成环节 —— 检索出的片段交给 DSH agent 自己综合回答,
   省掉 DeepSeek API 调用,私有文档全程不出本机。
"""
import hashlib
import json
import os
from pathlib import Path

import requests

OLLAMA_URL = os.environ.get("OLLAMA_URL", "http://127.0.0.1:11434")
EMBED_MODEL = os.environ.get("KB_EMBED_MODEL", "bge-m3")

CHROMA_DIR = Path(__file__).parent / "chroma"
MANIFEST = Path(__file__).parent / "manifest.json"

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
