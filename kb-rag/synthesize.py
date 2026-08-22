"""synthesize.py — 跨视频主题自动综述(L2→L3)。

从向量库检索与主题相关的多篇笔记(跨视频),用 DeepSeek 生成一篇
「主题综述」(L3 层)写入 docs/videolens/_collections/L3-<topic>.md —
与系列合集同目录,会被 sync_videolens 导入思源,且 ingest 跳过 _ 开头目录。

用法:
    python synthesize.py --topic "金融压力"
    python synthesize.py --topics "金融压力 财务自由" --k 8 --model deepseek-v4-flash

LLM: 复用拾语配置(D:\\VideoLens\\config.json)的 api_key/base_url/model;
未找到时回落 DEEPSEEK_API_KEY 环境变量。
"""
import argparse
import json
import re
import sys
from datetime import datetime
from pathlib import Path

import httpx
import chromadb

from kb_rag import chroma_dir, embed_batch, ollama_ready

try:
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
except Exception:
    pass

COLLECTION = "knowledge_base"
OUT_ROOT = Path(__file__).parent / "docs" / "videolens" / "_collections"
MAX_INPUT_CHARS = 30000  # 单次综述注入上限(约 2 万 token,防长文超限)


def llm_config(model: str | None):
    """从拾语配置读 LLM;失败回落环境变量。"""
    cfg_path = Path(r"D:\VideoLens\config.json")
    cfg = {}
    if cfg_path.exists():
        try:
            cfg = json.loads(cfg_path.read_text("utf-8"))
        except Exception:
            cfg = {}
    base_url = cfg.get("base_url") or "https://api.deepseek.com/v1"
    api_key = cfg.get("api_key") or __import__("os").environ.get("DEEPSEEK_API_KEY", "")
    model = model or (cfg.get("api_model") or "deepseek-v4-flash")
    if not api_key:
        sys.exit("未找到 API Key:请配置 D:\\VideoLens\\config.json 或环境变量 DEEPSEEK_API_KEY")
    return base_url, api_key, model


def collect_sources(topic: str, k: int) -> list:
    """检索与主题相关的文档块:返回 [(relpath, title, text), ...] 去重摘要。"""
    if not ollama_ready():
        sys.exit("Ollama 未运行,无法向量化检索。")
    col = chromadb.PersistentClient(path=str(chroma_dir())).get_collection(COLLECTION)
    emb = embed_batch([topic])[0]
    res = col.query(query_embeddings=[emb], n_results=k,
                    include=["documents", "metadatas"])
    # chromadb 返回双层嵌套:documents=[[d1,d2,...]](每组 query 一个列表),展平一层
    flat_docs = [d for lst in (res.get("documents") or []) for d in lst]
    flat_metas = [m for lst in (res.get("metadatas") or []) for m in lst]
    by_source = {}
    for doc, meta in zip(flat_docs, flat_metas):
        if not isinstance(meta, dict):
            continue
        key = meta.get("relpath") or meta.get("source") or ""
        if not key:
            continue
        title = meta.get("title") or Path(key).stem
        text = (doc or "").strip()
        if not text:
            continue
        cur = by_source.get(key)
        if cur is None:
            by_source[key] = {"title": title, "texts": [text]}
        else:
            cur["texts"].append(text)
    out = []
    seen_titles = set()
    for key, info in by_source.items():
        joined = "\n".join(info["texts"])[:MAX_INPUT_CHARS]
        title = info["title"]
        if title in seen_titles:  # 同视频重复笔记只取一份(排名靠前的)
            continue
        if joined:
            seen_titles.add(title)
            out.append({"relpath": key, "title": title, "text": joined})
    return out


SYSTEM_PROMPT = """你是知识综述编辑。将多篇主题相关的视频笔记合并为一份连贯的主题综述。
要求:
- 站在主题高度组织(是什么/为什么/关键机制/方法/结论),不是逐篇罗列;
- 引用单篇笔记的独特洞见时标注来源篇名(【篇名】);
- 术语首次出现给出解释;结论要有信息量,禁止空话与模板腔;
- 语言:简体中文,结构:## 主题概览 / ## 关键内容 / ## 方法与启示 / ## 术语表(可选)。
- 目标长度:900~1600 字。"""


def generate(base_url: str, api_key: str, model: str, topic: str, docs: list) -> str:
    body = {
        "model": model,
        "messages": [
            {"role": "system", "content": SYSTEM_PROMPT},
            {"role": "user", "content": (
                f"主题:{topic}\n\n以下是相关笔记摘要(共 {len(docs)} 篇):\n\n" + "\n\n".join(
                    f"【{d['title']}】(来源 {d['relpath']})\n{d['text']}" for d in docs
                ))
            },
        ],
        "temperature": 0.3,
        "max_tokens": 4000,
    }
    if "deepseek" in base_url.lower():
        body["thinking"] = {"type": "disabled"}
    url = base_url.rstrip("/") + "/chat/completions"
    r = httpx.post(url, json=body,
                   headers={"Authorization": f"Bearer {api_key}"}, timeout=300)
    r.raise_for_status()
    content = r.json()["choices"][0]["message"]["content"]
    return (content or "").strip()


def slug_topic(topic: str) -> str:
    return re.sub(r"[^\w\u4e00-\u9fff-]+", "-", topic).strip("-")[:40]


def write_out(topic: str, docs: list, md: str) -> Path:
    OUT_ROOT.mkdir(parents=True, exist_ok=True)
    fname = OUT_ROOT / f"L3-{slug_topic(topic)}.md"
    fm = {
        "title": f"主题综述｜{topic}",
        "kind": "l3-synthesis",
        "topic": topic,
        "sources": [{"title": d["title"], "relpath": d["relpath"]} for d in docs],
        "generated_at": datetime.now().strftime("%Y-%m-%dT%H:%M:%S"),
    }
    head = "---\n" + json.dumps(fm, ensure_ascii=False, indent=2) + "\n---\n\n"
    fname.write_text(head + f"# 主题综述｜{topic}\n\n" + md, "utf-8")
    return fname


def main():
    ap = argparse.ArgumentParser(description="跨视频主题自动综述(L2→L3)")
    ap.add_argument("--topic", default="", help="单个主题(或与 --topics 二选一)")
    ap.add_argument("--topics", default="", help="多个主题,空格分隔")
    ap.add_argument("--k", type=int, default=8, help="每主题检索块数(默认 8)")
    ap.add_argument("--model", default=None, help="LLM 模型(默认取拾语配置)")
    ap.add_argument("--min-sources", type=int, default=2, help="少于该篇数则不生成")
    args = ap.parse_args()

    if args.topic:
        topics = [args.topic.strip()]
    else:
        topics = [t.strip() for t in args.topics.split() if t.strip()]
    if not topics:
        sys.exit("请提供 --topic 或 --topics")

    base_url, api_key, model = llm_config(args.model)
    for topic in topics:
        docs = collect_sources(topic, args.k)
        if len(docs) < args.min_sources:
            print(f"跳过「{topic}」:仅命中 {len(docs)} 篇(需要 ≥{args.min_sources})")
            continue
        try:
            md = generate(base_url, api_key, model, topic, docs)
        except Exception as e:
            print(f"生成失败「{topic}」: {e}")
            continue
        out = write_out(topic, docs, md)
        print(f"✅ 综述已生成: {out.relative_to(Path(__file__).parent)} (来源 {len(docs)} 篇)")
        print(f"   来源: {', '.join(d['title'] for d in docs[:5])}" + ("…" if len(docs) > 5 else ""))


if __name__ == "__main__":
    main()
