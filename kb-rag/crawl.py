"""crawl.py — 批量抓取 URL 列表,输出干净的 Markdown 到 out/ 目录。

用法:
    python crawl.py urls.txt --out out --delay 1.5

urls.txt 每行一个 URL(空行和 # 开头注释忽略)。
输出文件按序号命名并附来源,可直接喂给 kb-rag/docs(向量库)和思源 import md(笔记库)。
"""
import argparse
import re
import sys
import time
from pathlib import Path

from markdownify import markdownify
from scrapling.fetchers import Fetcher

try:
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
except Exception:
    pass


def slug(url: str, i: int) -> str:
    m = re.search(r"https?://([^/]+)(/.+)?", url)
    base = m.group(1) if m else url
    tail = re.sub(r"[^\w\u4e00-\u9fff-]+", "_", (m.group(2) or "").strip("/")) if m else ""
    tail = tail[:60].strip("_")
    return f"{i:03d}_{base}_{tail}.md" if tail else f"{i:03d}_{base}.md"


def main():
    ap = argparse.ArgumentParser(description="批量抓取 URL 输出 Markdown")
    ap.add_argument("urls_file", help="每行一个 URL 的文本文件")
    ap.add_argument("--out", default="out", help="输出目录")
    ap.add_argument("--delay", type=float, default=1.5, help="请求间隔秒数(礼貌抓取)")
    ap.add_argument("--parser", default="markdownify", choices=["markdownify", "markitdown"],
                    help="网页→Markdown 解析器:markdownify=轻量内置;"
                         "markitdown=更强的文档感知解析(需 pip install markitdown)")
    args = ap.parse_args()

    def to_markdown(raw: str) -> str:
        if args.parser == "markitdown":
            try:
                from markitdown import MarkItDown
                return MarkItDown().convert_text(raw).text_content or ""
            except ImportError:
                raise SystemExit("pip install markitdown 后重试(或改用 --parser markdownify)")
        return markdownify(raw, heading_style="ATX")

    urls_file = Path(args.urls_file)
    if not urls_file.exists():
        raise SystemExit(f"URL 列表不存在: {urls_file}")
    urls = [l.strip() for l in urls_file.read_text("utf-8-sig").splitlines()
            if l.strip() and not l.strip().startswith("#")]

    out = Path(args.out)
    out.mkdir(exist_ok=True)

    ok = fail = 0
    for i, url in enumerate(urls, 1):
        try:
            page = Fetcher.get(url, stealthy_headers=True, timeout=30)
            raw = getattr(page, "html_content", None) or page.body
            if isinstance(raw, bytes):
                raw = raw.decode("utf-8", errors="replace")
            md = to_markdown(raw)
            fname = slug(url, i)
            (out / fname).write_text(f"# 来源: {url}\n\n抓取时间: {time.strftime('%Y-%m-%d %H:%M:%S')}\n\n{md}", "utf-8")
            print(f"[{i}/{len(urls)}] OK   {url}  ->  {fname}")
            ok += 1
        except Exception as e:
            print(f"[{i}/{len(urls)}] FAIL {url}: {e}")
            fail += 1
        time.sleep(args.delay)

    print(f"完成: 成功 {ok},失败 {fail},输出目录 {out.resolve()}")


if __name__ == "__main__":
    main()
