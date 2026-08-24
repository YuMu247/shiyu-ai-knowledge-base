"""backfill_sources.py — 回填笔记来源 URL（四写一致：frontmatter source / 📎 行 / structured.source / meta.source）。

用法：
  # 单条
  python -m backend.backfill_sources --id=<history_id> --url="https://www.bilibili.com/video/BV..?p=1"
  # 批量（每行 id<TAB>url）
  python -m backend.backfill_sources --file=list.txt
  # 系列自动回填：标题含 <series_key> 的笔记 → --series-url
  python -m backend.backfill_sources --series-key="营销的逻辑（全9讲）" --series-url="https://www.bilibili.com/video/BV1oS4y1p7N9?p=1"
"""
import json
import os
import re
import sys


def data_dir() -> str:
    override = os.environ.get("VIDEOLENS_DATA_DIR")
    if override and override.strip():
        return override.strip()
    if os.path.isdir("D:\\"):
        return os.path.join("D:\\", "VideoLens")
    base = os.environ.get("LOCALAPPDATA") or os.environ.get("APPDATA") or os.path.expanduser("~")
    return os.path.join(base, "VideoLens")


def history_root() -> str:
    return os.path.join(data_dir(), "history")


def set_frontmatter_source(md: str, url: str) -> str:
    """把第一对 --- 里的 source: xxx 替换为 url（不存在则在首行后插入）。"""
    if md.startswith("---"):
        end = md.find("\n---", 3)
        if end == -1:
            return md
        head = md[3:end]
        tail = md[end:]
        if re.search(r"^source:.*$", head, re.M):
            head = re.sub(r"^source:.*$", f"source: '{url}'", head, flags=re.M)
        else:
            head = head.rstrip("\n") + f"\nsource: '{url}'\n"
        return "---" + head + tail
    return md


def ensure_link_line(md: str, url: str) -> str:
    """正文里补「📎 来源：」行（若无）。"""
    if "📎 来源：" in md:
        return md
    # 插在 meta 行（顶部标题后第一段）之后：找首个空行后的 meta 行
    lines = md.splitlines()
    # 简单策略：在 "---" 结束后的第一个非空行块（含 meta 行）后插入
    idx = 0
    for i, l in enumerate(lines):
        if l.strip().startswith("🎬"):
            idx = i
            break
    # 跳到 meta 行之后（标题用空行分隔）
    for j in range(idx + 1, len(lines)):
        if lines[j].strip() == "":
            insert_at = j + 1
            break
    else:
        insert_at = len(lines)
    lines.insert(insert_at, f"📎 来源：{url}")
    return "\n".join(lines)


def backfill(eid: str, url: str) -> bool:
    d = os.path.join(history_root(), eid)
    if not os.path.isdir(d):
        print(f"[x] {eid} 不存在")
        return False
    md_p = os.path.join(d, "result.md")
    st_p = os.path.join(d, "structured.json")
    meta_p = os.path.join(d, "meta.json")
    try:
        md = open(md_p, "r", encoding="utf-8", errors="replace").read()
        md = set_frontmatter_source(md, url)
        md = ensure_link_line(md, url)
        with open(md_p, "w", encoding="utf-8") as f:
            f.write(md)
        if os.path.isfile(st_p):
            st = json.load(open(st_p, "r", encoding="utf-8"))
            st["source"] = url
            st["platform"] = "Bilibili" if "bilibili" in url.lower() else "视频"
            with open(st_p, "w", encoding="utf-8") as f:
                json.dump(st, f, ensure_ascii=False, indent=2)
        if os.path.isfile(meta_p):
            meta = json.load(open(meta_p, "r", encoding="utf-8"))
            meta["source"] = url
            meta["platform"] = "bilibili" if "bilibili" in url.lower() else "other"
            with open(meta_p, "w", encoding="utf-8") as f:
                json.dump(meta, f, ensure_ascii=False, indent=2)
        print(f"[ok] {eid} -> {url[:60]}")
        return True
    except Exception as e:
        print(f"[x] {eid} {e}")
        return False


def main():
    args = sys.argv[1:]
    ids_urls: list[tuple[str, str]] = []
    if "--id=" in " ".join(args):
        i = args.index("--id=".join(["--id="])) if False else None
    # 简单解析
    pairs = [a for a in args if a.startswith("--id=")]
    for p in pairs:
        eid = p.split("=", 1)[1]
        url = next((a.split("=", 1)[1] for a in args if a.startswith("--url=")), "")
        if eid and url:
            ids_urls.append((eid, url))
    for a in args:
        if a.startswith("--file="):
            with open(a.split("=", 1)[1], "r", encoding="utf-8") as f:
                for line in f:
                    line = line.strip()
                    if line and "\t" in line:
                        eid, url = line.split("\t", 1)
                        ids_urls.append((eid, url.strip()))
    if not ids_urls:
        key = next((a.split("=", 1)[1] for a in args if a.startswith("--series-key=")), None)
        surl = next((a.split("=", 1)[1] for a in args if a.startswith("--series-url=")), "")
        if key and surl:
            root = history_root()
            for name in sorted(os.listdir(root)):
                meta_p = os.path.join(root, name, "meta.json")
                if not os.path.isfile(meta_p):
                    continue
                meta = json.load(open(meta_p, "r", encoding="utf-8"))
                if key in (meta.get("title") or ""):
                    ids_urls.append((meta.get("id") or name, surl))
        else:
            print(__doc__)
            sys.exit(1)
    ok = sum(1 for eid, url in ids_urls if backfill(eid, url))
    print(f"\n回填完成: {ok}/{len(ids_urls)}")


if __name__ == "__main__":
    main()
