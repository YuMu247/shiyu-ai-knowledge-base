"""query.py — 检索本地知识库。

用法:
    python query.py "问题" --k 5
    python query.py "问题" --k 5 --json   # 机器可读输出,供 agent 管道使用
"""
import argparse
import json
import sys

import chromadb

from kb_rag import chroma_dir, embed_batch, ollama_ready

try:
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
except Exception:
    pass

COLLECTION = "knowledge_base"


def main():
    ap = argparse.ArgumentParser(description="本地 RAG 检索")
    ap.add_argument("question", help="查询问题")
    ap.add_argument("--k", type=int, default=5, help="返回片段数")
    ap.add_argument("--json", action="store_true", help="JSON 输出")
    args = ap.parse_args()

    if not ollama_ready():
        sys.exit("Ollama 未运行。请先启动:ollama serve(或打开 Ollama 桌面端)。")

    client = chromadb.PersistentClient(path=str(chroma_dir()))
    try:
        col = client.get_collection(COLLECTION)
    except Exception:
        sys.exit("向量库为空。请先运行 python ingest.py 入库。")

    emb = embed_batch([args.question])[0]
    res = col.query(
        query_embeddings=[emb],
        n_results=args.k,
        include=["documents", "metadatas", "distances"],
    )

    docs = res["documents"][0]
    metas = res["metadatas"][0]
    dists = res["distances"][0]

    if args.json:
        print(json.dumps([
            {
                "source": m.get("relpath", m.get("source", "")),
                "chunk": m.get("chunk"),
                "similarity": round(1 - d, 4),
                "text": doc,
            }
            for doc, m, d in zip(docs, metas, dists)
        ], ensure_ascii=False, indent=2))
        return

    for i, (doc, m, d) in enumerate(zip(docs, metas, dists), 1):
        print(f"── 片段 {i} ── 来源: {m.get('relpath', m.get('source', ''))} "
              f"(块 {m.get('chunk')}, 相似度 {1 - d:.3f})")
        print(doc.strip())
        print()


if __name__ == "__main__":
    main()
