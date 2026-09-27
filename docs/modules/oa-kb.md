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
