# 本地 RAG 知识库(kb-rag)

基于 segmentfault《本地 RAG 知识库搭建完全指南:DeepSeek V4 + ChromaDB 私有化方案》
的思路实现,做了两点务实简化:

1. **不依赖 langchain** —— 直接用 `chromadb` + Ollama REST API;
2. **不做 LLM 生成环节** —— 检索片段交给 DSH agent 综合回答,省掉 DeepSeek API。

架构:文档 → 切片(中文友好分隔符,512 字符/64 重叠)→ Ollama `bge-m3` 向量化
→ ChromaDB 本地持久化 → 提问时向量检索 top-k → agent 综合作答。
文档数据全程不离开本机。

## 使用

```powershell
# 0. 启动 Ollama(已装 bge-m3 的前提下)
ollama serve

# 1. 把文档放进 docs/ 目录(支持 pdf/txt/md/markdown/rst/adoc/html)
# 2. 入库(增量:未变化文件自动跳过;--force 强制重入;--reset 清库重建)
python ingest.py
python ingest.py --chunk-size 512 --overlap 64

# 3. 检索(agent 用 --json 取片段后自行综合回答)
python query.py "你的问题" --k 5
python query.py "你的问题" --k 5 --json
```

## 参数建议(来自参考文章)

| 场景 | chunk_size | overlap | k |
|---|---|---|---|
| 技术文档 / FAQ | 400-600 | 50-80 | 5 |
| 学术论文 / 法规 | 700-900 | 80-120 | 5-8 |

检索质量差时:调小 chunk_size、增大 k、确认 bge-m3 已加载。

## 环境变量

- `OLLAMA_URL` — Ollama 地址,默认 `http://127.0.0.1:11434`
- `KB_EMBED_MODEL` — 向量模型,默认 `bge-m3`

## 自动化知识库完整流水线

```
① 抓取(Scrapling)        ② 存储(思源笔记)           ③ 语义检索(RAG)
   crawl.py urls.txt         siyuan import md out/        ingest.py → query.py
   → out/*.md  ──────────→  笔记本「知识库」           → chroma/ 向量库
                                     ↑                        ↑
                          人类浏览/编辑(GUI)        agent 检索片段后自行综合
```

```powershell
# ① 批量抓取(URL 列表 → Markdown)
python crawl.py urls.txt --out out --delay 1.5

# ② 导入思源(人类可读的笔记库)
$K = '<SiYuan-Kernel.exe 路径>'
& $K import md --file 'out' --notebook <笔记本ID> --hpath '/爬取内容' -w '<思源工作空间路径>'

# ③ 入库向量库并检索(agent 的语义记忆)
python ingest.py --docs out
python query.py "问题" --k 5 --json
```

抓取/入库前需要网络代理时,给命令加 `HTTPS_PROXY=http://127.0.0.1:7897` 环境变量。

## 与 book-to-skill 的分工

- **RAG(本项目)**:海量、杂乱的资料型知识 —— 切片向量化,问什么捞什么;
- **book-to-skill**:精选的成体系书籍/文档 —— 拆成结构化技能,我按需加载章节;
- **思源笔记**:两者共同的人类可读落点,爬取与结论都在这里留档。
