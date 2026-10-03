# 实测：WeKnora Lite 在 Windows 上作为"增强知识库"（2026-10-03）

10-01 的决定是：安装目录布局完成后，先在 Windows 上实测 WeKnora，再决定是否提供"增强知识库"插件（`docs/方案-安装目录布局与三方项目集成-2026-10-01.md` §9.3）。本文是实测结果和结论。

## 1. 对象与方法

- WeKnora v0.8.2（Tencent，MIT，`3e8b0bf`），Lite 版：单个程序，SQLite 存储，内存队列，不依赖外部服务。
- 官方没有 Windows 服务端发行包（GitHub Release 不带任何二进制）。本次从源码编译。
- 测试环境：本机 Windows 11 Pro。工具链为便携版，放在 `research/build/toolchains`，已被 git 忽略，没有装进系统：Go 1.26.8（go.dev）、MinGW-w64 GCC 16.2.0（winlibs），两者 SHA-256 均已核对。
- 测试实例只监听 `127.0.0.1:8080`（官方配置默认是 `0.0.0.0`，已改掉）。使用一次性本地测试账号，测试结束后已关停。

## 2. 结果

| 项目 | 结果 |
|---|---|
| 能否在 Windows 上构建 | **能，但门槛高**：必须开 cgo（gojieba 是 C++，sqlite-vec / FTS5 是 C，DuckDB 有 Windows 预编译库），因此需要 Go 1.26 加 MinGW-w64；另外 `sqlite-vec` 绑定要求系统提供 `sqlite3.h`（Linux / macOS 系统自带，Windows 没有），需要手工补一个头文件才能编过。OctoAgent 自己只用 Rust + MSVC |
| 程序体积 | `WeKnora-lite.exe` **267.7 MB**（OctoAgent 主程序 43 MB，驻守程序 4.8 MB） |
| 内存 | 空闲时工作集约 **240 MB**（私有约 250 MB） |
| 启动 | 数据库迁移 0 → 30 只需 0.1 秒，但从迁移完成到开始提供服务**用了 1 分 41 秒** |
| MCP 服务 | WeKnora 已**内置 MCP Server**：每个端点一个 `/mcp/<端点id>`，使用 Streamable HTTP 传输和端点令牌（Bearer）鉴权。仓库里的 Python `mcp-server` 只为兼容旧部署保留 |
| 与 OctoAgent 对接 | **通过**。用 0.1.10 新增的 HTTP MCP 客户端连接实测端点，列出 9 个工具（`ask`、`search_knowledge`、`grep_chunks`、`list_documents`、`list_knowledge_bases`、`read_document`、`wiki_index`、`wiki_read_page`、`wiki_search`），`list_knowledge_bases` 调用正常（实机测试 `oa_tools::mcp::live_http_server_lists_and_runs_a_tool`） |
| 导入文档 | **没有向量模型就无法导入**：即使知识库只开关键词检索（`vector_enabled=false, keyword_enabled=true`），文档解析也直接失败，报错 `failed to get embedding model: model ID cannot be empty`。4 号机目前只部署了对话模型，按维护约定不再新增端口和实例，所以本次无法完成检索效果对比 |

## 3. 顺带发现并修复：OctoAgent 自己的中文问句检索

用同一份语料（`docs/用户手册.md`）和 12 个中文问句测试 OctoAgent 的知识库（只用关键词，不用向量），每个问句都对应手册里一个已知章节：

| | 第一名命中 |
|---|---|
| 修复前 | **1 / 12**：问句没有空格，整句被当作一个短语，几乎不可能出现在原文里 |
| 修复后（`6fa2a50`） | **6 / 12**：去掉疑问词和虚词后，把问句切成二元组和三元组召回，再按覆盖率打分；精确短语命中仍排在最前 |

剩下没命中的主要是同义词（问"打字速度"，手册写"输入速度"）和手册里根本没有的词（"白名单"）。这类问题只能靠向量检索解决，OctoAgent 配置了 `kb.embedding_profile` 后已支持混合检索。比较脚本：`crates/oa-kb/examples/kb_eval.rs`，以及 `research/build/weknora/compare.py`（本地，未入库）。

## 4. 结论与建议

**不内置、不随安装包分发 WeKnora**；作为"可选的外部知识库"，通过 MCP 接入。理由：

1. 构建链与 OctoAgent 的技术约束冲突：要求 Go + MinGW + cgo，还要修补头文件；而 OctoAgent 的约定是"除非必要全部用 Rust，不加新的环境组件"。
2. 代价大：程序 268 MB（是 OctoAgent 的 6 倍）、常驻约 240 MB 内存、启动约 1 分 40 秒。
3. 依赖向量模型：没有向量模型就无法导入任何文档，需要用户另外部署一个向量模型服务。
4. 接入已经打通：WeKnora 内置的 MCP 服务走 Streamable HTTP，OctoAgent 0.1.10 能直接连。有需要的用户自己部署 WeKnora（建议用官方桌面版或在另一台机器上部署），然后在 OctoAgent 里加一个 MCP 服务器就能用：

```json
// extensions\mcp\weknora\server.json
{
  "name": "weknora",
  "type": "http",
  "url": "http://127.0.0.1:8080/mcp/<端点 id>",
  "headers": { "Authorization": "Bearer <端点令牌>" }
}
```

  注意：令牌会以明文形式写在这个文件里，安装目录对本机所有用户可读（见审查报告 §7 的方案 A 取舍）。

5. OctoAgent 自带的 `oa-kb` 继续作为默认知识库：零依赖、随程序启动，本次已修复中文问句检索；配置向量模型后支持混合检索。

## 5. 复现

```bash
# 构建（Git Bash，便携工具链加入 PATH；GOPATH / GOCACHE 放在 research/build/weknora 下）
CGO_ENABLED=1 CGO_CFLAGS="-Wno-deprecated-declarations -I<含 sqlite3.h 的目录>" \
  go build -tags sqlite_fts5 -ldflags "-w -s -X '...handler.Edition=lite'" -o WeKnora-lite.exe ./cmd/server
# 运行：工作目录里放 config/（host 改为 127.0.0.1）、migrations/、.env.lite
```

`sqlite3.h` 取自 `github.com/mattn/go-sqlite3` 模块里的 `sqlite3-binding.h`（复制后改名）。
