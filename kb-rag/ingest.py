"""ingest.py — 把 docs/ 目录下的文档切片向量化,存入本地 ChromaDB。

增量入库:已入库且未变化的文件自动跳过;--force 强制重新入库;
--reset 清空向量库重建。

拾语(videolens)笔记适配:自动剥离 YAML front-matter 与文末「📦 机器可读层」,
机器层解析为文档级元数据(随每块写入 metadata),并单独作为一条
「结构化总览」chunk 入库(kind=machine),便于语义检索直接命中结构。
"""
import argparse
import json
import re
import sys
from pathlib import Path

import chromadb

from kb_rag import CHROMA_DIR, MANIFEST, embed_batch, file_hash, ollama_ready, split_text

try:
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
except Exception:
    pass

try:
    import yaml as _yaml
except ImportError:
    _yaml = None

DOCS_DIR = Path(__file__).parent / "docs"
COLLECTION = "knowledge_base"
BATCH = 32

_MACHINE_RE = re.compile(
    r"^##\s*📦\s*机器可读层[^\n]*\n\s*```yaml\n(.*?)\n\s*```",
    re.S | re.M,
)


def _load_yaml(text: str):
    if _yaml is None:
        return None
    try:
        return _yaml.safe_load(text)
    except Exception:
        return None


def prepare_shiyu_md(text: str):
    """拾语笔记预处理:返回 (人读正文, 机器层元数据 dict)。

    剥离文首 front-matter 与文末机器可读层;机器层解析为元数据供检索过滤。
    """
    meta = {}
    body = text
    if body.startswith("---"):
        end = body.find("\n---", 3)
        if end > 0:
            fm = _load_yaml(body[3:end])
            if isinstance(fm, dict):
                meta.update(fm)
            body = body[end + 4:].lstrip("\n")
    m = _MACHINE_RE.search(body)
    if m:
        ml = _load_yaml(m.group(1))
        if isinstance(ml, dict):
            meta.update({k: v for k, v in ml.items() if k not in meta or not meta[k]})
        body = body[:m.start()].rstrip() + "\n"
    return body, meta


def load_pdf(path: Path) -> str:
    from pypdf import PdfReader

    reader = PdfReader(str(path))
    return "\n\n".join((page.extract_text() or "") for page in reader.pages)


def load_text(path: Path) -> str:
    for enc in ("utf-8", "gbk"):
        try:
            return path.read_text(encoding=enc)
        except UnicodeDecodeError:
            continue
    return path.read_text(encoding="utf-8", errors="replace")


EXT_HANDLERS = {
    ".pdf": load_pdf,
    ".txt": load_text,
    ".md": load_text,
    ".markdown": load_text,
    ".rst": load_text,
    ".adoc": load_text,
    ".html": load_text,
    ".htm": load_text,
}


def load_manifest() -> dict:
    if MANIFEST.exists():
        return json.loads(MANIFEST.read_text("utf-8"))
    return {}


def save_manifest(m: dict) -> None:
    MANIFEST.write_text(json.dumps(m, ensure_ascii=False, indent=2), "utf-8")


def split_by_headings(text: str, max_len: int = 1200) -> list:
    """按 ## 标题切分(适合诗集/结构化文档):每个标题单元一个片段,超长再硬切。"""
    blocks = []
    cur = []
    for l in text.splitlines():
        if l.startswith("## "):
            if cur:
                blocks.append("\n".join(cur))
            cur = [l]
        elif l.startswith("# "):
            continue  # 跳过一级标题
        else:
            cur.append(l)
    if cur:
        blocks.append("\n".join(cur))
    out = []
    for b in blocks:
        if len(b) <= max_len:
            out.append(b)
        else:
            out.extend(split_text(b, max_len, 64))
    return [b for b in out if b.strip()]


def main():
    ap = argparse.ArgumentParser(description="本地 RAG 入库脚本")
    ap.add_argument("--docs", default=str(DOCS_DIR), help="文档目录(默认 ./docs)")
    ap.add_argument("--chunk-size", type=int, default=512, help="分块大小(字符,中文建议 400-600)")
    ap.add_argument("--overlap", type=int, default=64, help="块间重叠(字符)")
    ap.add_argument("--force", action="store_true", help="强制重新入库所有文件")
    ap.add_argument("--reset", action="store_true", help="清空向量库后重建")
    ap.add_argument("--heading", action="store_true", help="按 ## 标题切分(每标题一块,适合诗集/结构化文档)")
    args = ap.parse_args()

    if not ollama_ready():
        sys.exit("Ollama 未运行。请先启动:ollama serve(或打开 Ollama 桌面端)。")

    docs_dir = Path(args.docs)
    if not docs_dir.is_dir():
        sys.exit(f"docs 目录不存在: {docs_dir}")

    files = [p for p in sorted(docs_dir.rglob("*"))
             if p.is_file() and p.suffix.lower() in EXT_HANDLERS]
    if not files:
        sys.exit(f"{docs_dir} 下没有可入库的文件(支持 {', '.join(sorted(EXT_HANDLERS))})")

    client = chromadb.PersistentClient(path=str(CHROMA_DIR))
    if args.reset:
        try:
            client.delete_collection(COLLECTION)
        except Exception:
            pass
    col = client.get_or_create_collection(COLLECTION, metadata={"hnsw:space": "cosine"})
    manifest = {} if (args.force or args.reset) else load_manifest()

    total_chunks = 0
    for path in files:
        key = str(path.resolve())
        h = file_hash(path)
        if not args.force and manifest.get(key) == h:
            print(f"跳过(未变化): {path.relative_to(docs_dir)}")
            continue
        try:
            text = EXT_HANDLERS[path.suffix.lower()](path)
        except Exception as e:
            print(f"读取失败 {path}: {e}")
            continue
        doc_meta = {}
        if path.suffix.lower() in (".md", ".markdown"):
            text, doc_meta = prepare_shiyu_md(text)
        chunks = split_by_headings(text, 1200) if args.heading else split_text(text, args.chunk_size, args.overlap)
        machine_chunk = None
        if isinstance(doc_meta, dict) and any(
            doc_meta.get(f) for f in ("mindmap", "timeline", "essence", "qa")
        ):
            machine_chunk = json.dumps(doc_meta, ensure_ascii=False, indent=1)
        if not chunks and not machine_chunk:
            print(f"无内容: {path}")
            continue
        base_meta = {
            "source": key,
            "relpath": str(path.relative_to(docs_dir)),
        }
        if isinstance(doc_meta, dict):
            for f, lim in (("title", 300), ("summary", 300), ("position", 200)):
                v = doc_meta.get(f)
                if isinstance(v, str) and v:
                    base_meta[f] = v[:lim]
            for f in ("keywords", "themes", "audience"):
                v = doc_meta.get(f)
                if isinstance(v, list) and v:
                    base_meta[f] = "|".join(str(x) for x in v)[:500]
            dur = doc_meta.get("duration_sec")
            if isinstance(dur, (int, float)):
                base_meta["duration_sec"] = float(dur)
        try:  # 删掉该文件的旧向量再重写
            old = col.get(where={"source": key})
            if old.get("ids"):
                col.delete(ids=old["ids"])
        except Exception:
            pass
        for i in range(0, len(chunks), BATCH):
            batch = chunks[i:i + BATCH]
            embs = embed_batch(batch)
            col.add(
                ids=[f"{key}#{i + j}" for j in range(len(batch))],
                embeddings=embs,
                documents=batch,
                metadatas=[{**base_meta, "chunk": i + j} for j in range(len(batch))],
            )
        if machine_chunk:
            embs = embed_batch([machine_chunk])
            col.add(
                ids=[f"{key}#machine"],
                embeddings=embs,
                documents=[machine_chunk],
                metadatas=[{**base_meta, "chunk": -1, "kind": "machine"}],
            )
        manifest[key] = h
        save_manifest(manifest)
        print(f"入库: {path.relative_to(docs_dir)} ({len(chunks)} 块" +
              (" + 机器层" if machine_chunk else "") + ")")
        total_chunks += len(chunks) + (1 if machine_chunk else 0)

    print(f"完成。本次入库/更新 {total_chunks} 个片段,向量库存于 {CHROMA_DIR}")


if __name__ == "__main__":
    main()
