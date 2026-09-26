# oa-research：学术检索与引文核验

> 对应生态整合路线 S3（`docs/调研-办公能力生态整合-2026-09-26.md`）。作者：云端 Claude，2026-09-26。

## 1. 做什么

| 工具 | 作用 | 风险级别 |
|---|---|---|
| `research.search` | 在 OpenAlex 和 Crossref 里查文献，返回标题、作者、年份、期刊、DOI、被引次数、摘要（截到 600 字）和免费全文链接 | `Risk::Network` |
| `research.verify` | 把一条参考文献和 Crossref DOI 登记库比对，判断是真实文献、信息写错，还是可能编造的 | `Risk::Network` |

`research.verify` 的判定：

| 判定 | 含义 |
|---|---|
| `verified` | 有 DOI 且已注册，标题、年份、第一作者都对得上；或者没有 DOI，但 Crossref 找到了高度匹配的文献（同时给出建议补上的 DOI） |
| `mismatch` | DOI 真实存在，但标题、年份或作者和登记信息不符，常见于"真 DOI 配假标题" |
| `uncertain` | 找到相近的文献，但匹配不充分，需要人工核对 |
| `not_found` | DOI 未注册，或者 Crossref 里没有相符的文献，可能是编造的 |

比对规则：
- 标题：登记标题的词有 75% 以上出现在引文里才算符合。中日韩文字按单字比对，英文去掉停用词和单个字母。
- 年份：允许相差 1 年（网络首发和印刷版常差一年）。
- 作者：看第一作者的姓是否出现在引文里；中文姓名按全名比对。

## 2. 数据源

- **OpenAlex** `GET /works?search=`：元数据最全，自带开放获取链接，摘要以倒排索引下发，由本模块还原成正文。
- **Crossref** `GET /works?query=`（关键词）、`GET /works?query.bibliographic=`（整条引文匹配）、`GET /works/{doi}`（按 DOI 查）。
- **Unpaywall** `GET /v2/{doi}?email=`：给没有全文链接的结果补开放获取链接，每次检索最多查 5 篇。必须配置联系邮箱，否则跳过。

`search` 默认先查 OpenAlex，数量不够再用 Crossref 补齐，并按 DOI 去重。OpenAlex 出错时自动退回 Crossref；两边都失败才报错，不会返回一个看似正常的空结果。

## 3. 接入方式（待本机 Claude 完成）

```rust
let cfg = oa_research::ResearchConfig { mailto: settings.research_email.clone(), proxy: settings.proxy.clone(), ..Default::default() };
let research = std::sync::Arc::new(oa_research::Research::new(cfg)?);
registry.register(oa_research::ResearchSearch(research.clone()));
registry.register(oa_research::ResearchVerify(research));
```

- 设置里加开关"学术检索"，**默认关闭**（外发数据要显式开启，见调研文档 §4），再加一个可选的"联系邮箱"。
- 只在开关打开时注册这两个工具。
- 在 `Cargo.toml` 里 `oa-research.workspace = true`。根 `Cargo.toml` 的 `[workspace.dependencies]` 已经登记好。

## 4. 验证情况

- Linux：14 项单元测试 + 6 项 HTTP 集成测试通过（本地模拟服务器扮演三个接口，覆盖合并去重、开放获取补链、DOI 核实、DOI 未注册、编造引文、服务端出错），`cargo clippy --all-targets -D warnings` 零警告。
- **未实网验证**：云端网络策略不允许访问 api.openalex.org / api.crossref.org / api.unpaywall.org。需要本机用真实接口跑一次冒烟测试，确认字段解析和线上数据一致。
