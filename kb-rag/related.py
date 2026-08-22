"""related.py — 知识库关联推荐(方案 A:检索式 + 方案 B 图谱式一步关联)。

用法:
  python related.py "月亮" --k 5            # 检索式:直接命中 + 相关文档推荐
  python related.py "月亮" --graph 2        # 图谱式:命中片段 → 沿边找相似片段(知识漫游)
  python related.py --from-doc 静夜思 --k 5 # 从已知文档出发找相关文档
"""
import argparse
import json
import sys
from collections import defaultdict

import chromadb

from kb_rag import chroma_dir, embed_batch, ollama_ready

COLLECTION = "knowledge_base"

try:
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
except Exception:
    pass


def get_col():
    client = chromadb.PersistentClient(path=str(chroma_dir()))
    return client.get_collection(COLLECTION)


def doc_key(m):
    return m.get("relpath", m.get("source", "?"))


def print_hits(res, title):
    print(f"── {title} ──")
    docs = res["documents"][0]
    metas = res["metadatas"][0]
    dists = res["distances"][0]
    for doc, m, d in zip(docs, metas, dists):
        sim = 1 - d
        key = doc_key(m)
        head = doc.strip().replace("\n", " ")[:42]
        print(f"  {sim:.2f}  {key}  {head}")
    return docs, metas, dists


def related_docs(docs, metas, dists, k):
    """把 top-N 片段按文档归组,输出文档级推荐(排除直接命中的文档)。"""
    seen = set()
    groups = defaultdict(lambda: [0.0, 0, ""])
    for doc, m, d in zip(docs, metas, dists):
        key = doc_key(m)
        seen.add(key)
        sim = 1 - d
        g = groups[key]
        g[0] = max(g[0], sim)
        g[1] += 1
        if sim == g[0]:
            g[2] = doc.strip().replace("\n", " ")[:60]
    return groups


def main():
    ap = argparse.ArgumentParser(description="知识库关联推荐")
    ap.add_argument("query", nargs="?", help="问题/关键词")
    ap.add_argument("--k", type=int, default=5, help="直接命中数")
    ap.add_argument("--graph", type=int, default=0, metavar="N",
                    help="图谱式:从第 N 个命中片段出发找相似片段(知识漫游)")
    ap.add_argument("--from-doc", help="从文档名(relpath 包含匹配)出发找相关文档")
    args = ap.parse_args()

    if not ollama_ready():
        sys.exit("Ollama 未运行。")

    col = get_col()
    total = col.count()

    if args.from_doc:
        # 全文检索:按片段文本内容匹配关键词(支持诗题),取其向量均值找邻居
        import numpy as np
        res = col.get(include=["embeddings", "documents", "metadatas"])
        sel = [(e, d, m) for e, d, m in zip(res["embeddings"], res["documents"], res["metadatas"])
               if args.from_doc in doc_key(m) or args.from_doc in d]
        if not sel:
            sys.exit(f"未找到包含「{args.from_doc}」的片段或文档")
        print(f"(匹配到 {len(sel)} 个片段)")
        avg = np.mean([e for e, _, _ in sel], axis=0).tolist()
        neighbors = col.query(query_embeddings=[avg], n_results=args.k + len(sel),
                              include=["documents", "metadatas", "distances"])
        docs, metas, dists = print_hits(neighbors, f"与「{args.from_doc}」相关的片段")
        groups = related_docs(docs, metas, dists, args.k)
        print(f"\n── 📎 相关文档(按文档归组) ──")
        for key, (sim, cnt, snippet) in sorted(groups.items(), key=lambda x: -x[1][0]):
            print(f"  {sim:.2f}  {key}  ({cnt} 片段)  {snippet}")
        return

    if not args.query:
        sys.exit("请提供问题,或用 --from-doc")

    qv = embed_batch([args.query])[0]
    res = col.query(query_embeddings=[qv], n_results=max(args.k, 12),
                    include=["documents", "metadatas", "distances", "embeddings"])
    print(f"── 直接命中 ──(库内共 {total} 片段)")
    docs, metas, dists = print_hits(res, "直接命中")
    groups = related_docs(docs, metas, dists, args.k)

    print(f"\n── 📎 相关文档推荐 ──")
    for key, (sim, cnt, snippet) in sorted(groups.items(), key=lambda x: -x[1][0]):
        print(f"  {sim:.2f}  {key}  ({cnt} 片段)  {snippet}")

    if args.graph >= 1:
        n = min(args.graph, len(res["documents"][0])) - 1
        seed_emb = res["embeddings"][0][n]
        seed_txt = res["documents"][0][n].strip().replace("\n", " ")[:30]
        seed_doc = doc_key(res["metadatas"][0][n])
        print(f"\n── 🕸 图谱漫游:与「{seed_doc} | {seed_txt}…」最相似的片段 ──")
        neigh = col.query(query_embeddings=[seed_emb], n_results=6,
                          include=["documents", "metadatas", "distances"])
        print_hits(neigh, "相似片段")


if __name__ == "__main__":
    main()
