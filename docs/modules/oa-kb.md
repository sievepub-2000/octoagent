# oa-kb 知识库

知识库（第 12 章）：Obsidian 兼容的 vault、入库转换、FTS5 全文索引、体检、档案与提示注入。本文件目前只记录 W2 混合检索，其余见 `crates/oa-kb/src/lib.rs` 各模块文档。

## W2 混合检索（C4，2026-09-27）

新增 `fusion.rs`、`vectors.rs`、`hybrid.rs`（对照 WeKnora v0.8.2 `service/retriever/composite.go`、`normalizer.go`、`keywords_vector_hybrid_indexer.go`、`knowledgebase_search_fusion.go`，MIT，出处写在各文件头）。现有 `index.rs` / `kb.rs` 未改，`KnowledgeBase::search` 行为不变。

- **向量库** `VectorStore`：`<vault>/.octoagent/vectors.db`（与 `index.db` 分开的 SQLite 文件），按与全文索引相同的切块存每块向量（小端 f32 BLOB），暴力余弦；页面按 sha256 + 模型 id 判断是否要重嵌；不同模型的向量互不比较。
- **嵌入输入**：内联 base64 图片换成 `[image]`，截断到 20 000 字；每批 32 条，失败按 200 ms 起翻倍退避、共 5 次。
- **融合**：两路各取 50 页（不少于请求数）；向量相似度低于 0.15 丢弃；两路都有结果时加权 RRF（k = 60，向量 0.7、关键词 0.3）；只有关键词时按最高分缩放到 [0, 1]；只有向量时保留余弦分。两路都命中的页用全文片段（带 « » 标记）。
- **退化**：没配嵌入模型、查询嵌入失败或超过 2 秒，就只用全文检索（FTS5 trigram + 短词 LIKE）。
- **接口**：`HybridSearch::for_vault(vault, Option<Arc<dyn Embedder>>, HybridConfig)`；`sync(vault, chunk_chars)` 增量嵌入并清理已删页面；`update_page` / `remove_page` 单页维护；`search(query, top_k, folder)`。`Embedder` 是 oa-kb 自己的 trait（不依赖 oa-llm），app 用 `oa_llm::embeddings::embed` + `kb.embedding_profile` 适配：

```rust
struct KbEmbedder(oa_llm::ModelConfig);
impl oa_kb::Embedder for KbEmbedder {
    fn model_id(&self) -> &str { &self.0.model }
    fn embed<'a>(&'a self, texts: &'a [String]) -> oa_kb::vectors::BoxFuture<'a, Result<Vec<Vec<f32>>, String>> {
        Box::pin(async move { oa_llm::embeddings::embed(&self.0, texts).await.map_err(|e| e.to_string()) })
    }
}
```

- **未接入**：`kb.search` 工具和 `KnowledgeBase` 仍走纯全文；把 `HybridSearch` 接到 app（`knowledge.rs` 的 `KbSearch`、入库后 `update_page`、设置了 `kb.embedding_profile` 时启动 `sync`）由本机或后续任务决定。
- **测试**（Linux 全过）：移植 WeKnora 融合 / 归一化 / 嵌入清洗测试；概念轴假嵌入模型验证"只有语义相近、没有共同字的查询能找到"、两路命中排第一、目录过滤、增量同步与删除、换模型重嵌、模型离线时退回全文。

## W3 wiki 增强（C6，2026-09-27）

新增 `wiki_links.rs`、`wiki_dedup.rs`、`wiki_health.rs`（对照 WeKnora v0.8.2 `wiki_linkify.go`、`wiki_ingest_dedup.go`、`wiki_lint.go`，MIT）。现有 `lint.rs` 等未改，`kb.lint` 行为不变。

- **互链** `linkify(text, refs, self)`：另一页的标题 / 别名（YAML `aliases:`）/ 文件名在正文中第一次出现时写成 `[[目标|原文]]`。不碰代码块、行内代码、已有 wiki 链接、Markdown / 引用式链接、图片、自动链接和引用定义；英文名要求词边界；单个汉字不链；长名优先；已链接过的页不再链（重复运行不变）。链接目标用唯一的文件名，重名时用完整路径。
- **疑似重复** `wiki_dedup`：标题只忽略大小写和空白（标点保留，"寓言"≠"《寓言》"）；相似度 = 标题 / 别名字符二元组或文件名词元的最大 Jaccard；≥ 0.5 报告（WeKnora 的例子："Acme Corp"/"Acme Corporation" ≈ 0.54 报告，毫无共同字的不报）。
- **体检** `health(vault) -> HealthReport`：原有 lint 结果 + 空页（去掉 YAML 头和标题行后不足 50 字节）+ 漏链（与 `linkify` 同一套判断，报告和修复永远一致）+ 疑似重复；严重度 error / warning / info；WeKnora 的 0–100 分（孤页过半 −25、过四分之一 −10、每个断链 −5、三页以上零链接 −15、每个空页 −3）和一句话摘要。
- **自动修复** `autofix(kb)`：补漏链、把指向不存在页面的链接改成纯文本（保留显示文字），经 `write_wiki_page` 写回并重建索引；再跑一次无变化。重复页、空页、孤页不自动处理（需要人或 agent 判断）。
- **未接入**：`kb.lint` 工具 / 知识库页的"体检"仍用原 `lint`。建议把工具输出换成 `health` 报告、加一个"一键修复"调用 `autofix`——属于 app（`knowledge.rs`、`startup.rs`）改动，由本机定是否派给我。
- **没做**（依赖 WeKnora 的模型入库流水线，OctoAgent 目前由 agent 直接写 wiki 页）：引用分批归类（`wiki_ingest_cite.go`）、分类目录规划（`wiki_ingest_taxonomy.go`）、模型参与的合并判断。若以后做"模型自动编译 wiki"，这几块再按需移植。
