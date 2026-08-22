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
import shutil
import sys
from pathlib import Path

import chromadb

from kb_rag import (
    CHROMA_ROOT,
    MANIFEST,
    chroma_copy_to,
    chroma_dir,
    chroma_next,
    chroma_retire,
    chroma_switch,
    embed_batch,
    file_hash,
    ollama_ready,
    split_text,
)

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

# ── 可插拔解析器(网页/PDF 换引擎) ───────────────────────────────────────
# default: pypdf(内置) / 纯文本;markitdown: 网页 PDF DOCX PPTX XLSX 一站式;
# pymupdf4llm: PDF → LLM 友好的 Markdown。缺失依赖时给出安装提示。


def _require(pkg: str, module: str | None = None):
    try:
        return __import__(module or pkg)
    except ImportError:
        sys.exit(f"解析器需要额外依赖: pip install {pkg}")


def load_markitdown(path: Path) -> str:
    _require("markitdown")
    from markitdown import MarkItDown
    return MarkItDown().convert(str(path)).text_content or ""


def load_pymupdf4llm(path: Path) -> str:
    _require("pymupdf4llm")
    import pymupdf4llm
    return pymupdf4llm.to_markdown(str(path))


PARSERS = {
    "default": None,  # 使用 EXT_HANDLERS(原有行为)
    "markitdown": {
        ".pdf": load_markitdown, ".html": load_markitdown, ".htm": load_markitdown,
        ".docx": load_markitdown, ".pptx": load_markitdown, ".xlsx": load_markitdown,
        ".txt": load_markitdown, ".md": load_markitdown,
    },
    "pymupdf4llm": {".pdf": load_pymupdf4llm},
}


def resolve_handler(suffix: str, parser: str):
    """按所选解析器返回文件读取函数;扩展名不在该解析器范围则退回默认。"""
    p = PARSERS.get(parser)
    if p is not None:
        h = p.get(suffix)
        if h is not None:
            return h
    return EXT_HANDLERS.get(suffix)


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


def _count(col) -> int:
    try:
        return col.count()
    except Exception:
        return -1


def _open_col(path: Path):
    client = chromadb.PersistentClient(path=str(path))
    return client.get_or_create_collection(COLLECTION, metadata={"hnsw:space": "cosine"})


def main():
    ap = argparse.ArgumentParser(description="本地 RAG 入库脚本(版本化事务:新目录→验证→热切换)")
    ap.add_argument("--docs", default=str(DOCS_DIR), help="文档目录(默认 ./docs)")
    ap.add_argument("--chunk-size", type=int, default=512, help="分块大小(字符,中文建议 400-600)")
    ap.add_argument("--overlap", type=int, default=64, help="块间重叠(字符)")
    ap.add_argument("--force", action="store_true", help="强制重新入库所有文件")
    ap.add_argument("--reset", action="store_true", help="清空向量库后重建")
    ap.add_argument("--prune", action="store_true", help="删除源文件已不存在的孤儿向量块(清理后退出)")
    ap.add_argument("--heading", action="store_true", help="按 ## 标题切分(每标题一块,适合诗集/结构化文档)")
    ap.add_argument("--parser", default="default",
                    choices=["default", "markitdown", "pymupdf4llm"],
                    help="文档解析器:default=内置(pypdf/文本);markitdown=网页/PDF/DOCX/PPTX;"
                         "pymupdf4llm=PDF→Markdown(需 pip install markitdown / pymupdf4llm)")
    args = ap.parse_args()

    if not ollama_ready():
        sys.exit("Ollama 未运行。请先启动:ollama serve(或打开 Ollama 桌面端)。")

    docs_dir = Path(args.docs)
    if not docs_dir.is_dir():
        sys.exit(f"docs 目录不存在: {docs_dir}")

    parser = args.parser
    supported_exts: set = set(EXT_HANDLERS)
    if parser in PARSERS and PARSERS[parser] is not None:
        supported_exts |= set(PARSERS[parser])
    files = [p for p in sorted(docs_dir.rglob("*"))
             if p.is_file() and p.suffix.lower() in supported_exts
             # _collections 等以 _ 开头的目录存放合并合集文档,不重复入库(各分P笔记已单独入库)
             and not any(part.startswith("_") for part in p.relative_to(docs_dir).parts)]
    if not files:
        sys.exit(f"{docs_dir} 下没有可入库的文件(支持 {', '.join(sorted(supported_exts))})")

    cur_dir = chroma_dir()
    cur_client = chromadb.PersistentClient(path=str(cur_dir))
    cur_col = cur_client.get_or_create_collection(COLLECTION, metadata={"hnsw:space": "cosine"})
    old_count = _count(cur_col)

    # ── 版本化事务:所有变更只写入新版本目录副本 ──────────────────────────
    new_dir = chroma_next()
    if args.reset:
        # 重置语义:全新空库,不复制旧内容
        if new_dir.exists():
            shutil.rmtree(new_dir, ignore_errors=True)
        new_dir.mkdir(parents=True)
        print(f"[ingest] 重置:构建全新版本 {new_dir.name}")
        removed = old_count
    else:
        print(f"[ingest] 当前版本 {cur_dir.name}({old_count} 块) → 构建新版本 {new_dir.name} ...")
        try:
            chroma_copy_to(new_dir)
        except Exception as e:
            sys.exit(f"[ingest] 复制当前库失败,未做任何修改: {e}")
        removed = 0

    added = 0
    try:
        col = _open_col(new_dir)

        if args.prune:
            existing = {str(p.resolve()) for p in files}
            got = col.get(include=["metadatas"])
            orphan_ids = [
                bid for bid, meta in zip(got.get("ids") or [], got.get("metadatas") or [])
                if isinstance(meta, dict) and meta.get("source") not in existing
            ]
            if orphan_ids:
                for i in range(0, len(orphan_ids), 500):
                    col.delete(ids=orphan_ids[i:i + 500])
                removed = len(orphan_ids)
                print(f"清理孤儿向量块: {len(orphan_ids)}")
            else:
                print("没有孤儿向量块。")
        else:
            manifest = {} if (args.force or args.reset) else load_manifest()
            total_chunks = 0
            for path in files:
                key = str(path.resolve())
                h = file_hash(path)
                if not args.force and manifest.get(key) == h:
                    print(f"跳过(未变化): {path.relative_to(docs_dir)}")
                    continue
                try:
                    text = resolve_handler(path.suffix.lower(), parser)(path)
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
                    # 分P系列信息:便于按系列检索/聚合同一视频的多个分P笔记
                    for f in ("series_id", "series_title", "series_page_title"):
                        v = doc_meta.get(f)
                        if isinstance(v, str) and v:
                            base_meta[f] = v[:200]
                    for f in ("series_page", "series_total"):
                        v = doc_meta.get(f)
                        if isinstance(v, int) and not isinstance(v, bool):
                            base_meta[f] = v
                    dur = doc_meta.get("duration_sec")
                    if isinstance(dur, (int, float)):
                        base_meta["duration_sec"] = float(dur)
                try:  # 删掉该文件的旧向量再重写(在副本上,失败可回滚)
                    old = col.get(where={"source": key})
                    if old.get("ids"):
                        col.delete(ids=old["ids"])
                        removed += len(old["ids"])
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
                    added += len(batch)
                if machine_chunk:
                    embs = embed_batch([machine_chunk])
                    col.add(
                        ids=[f"{key}#machine"],
                        embeddings=embs,
                        documents=[machine_chunk],
                        metadatas=[{**base_meta, "chunk": -1, "kind": "machine"}],
                    )
                    added += 1
                manifest[key] = h
                save_manifest(manifest)
                print(f"入库: {path.relative_to(docs_dir)} ({len(chunks)} 块" +
                      (" + 机器层" if machine_chunk else "") + ")")
                total_chunks += len(chunks) + (1 if machine_chunk else 0)

        # ── 验证:块数必须与账目一致,否则视为损坏,回滚 ──────────────────
        new_count = _count(col)
        expected = old_count - removed + added
        if new_count < 0 or expected < 0 or new_count != expected:
            raise RuntimeError(f"验证失败: 账目 {expected} 块 ≠ 实际 {new_count} 块")

        chroma_switch(new_dir)
        try:  # 释放旧库句柄,Windows 下不释放会被文件锁拦住 retire
            cur_client._system.stop()
        except Exception:
            pass
        chroma_retire()
        print(f"[ingest] 验证通过({new_count} 块),已热切换到 {new_dir.name};当前版本 {chroma_dir().name}")
    except Exception as e:
        shutil.rmtree(new_dir, ignore_errors=True)
        print(f"[ingest] 发生错误,已回滚(当前版本 {cur_dir.name} 未变): {e}")
        sys.exit(1)

    if args.prune:
        return

    print(f"完成。本次入库/更新 {total_chunks} 个片段,向量库版本 {chroma_dir().name}")


if __name__ == "__main__":
    main()
