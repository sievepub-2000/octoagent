# 调研：WeKnora Lite 边车准备（M1 云端侧，2026-09-27）

> 本机在 `e365250` 派给云端的第 3 项："整理它的记忆 / 检索 / MCP 接口，给出最小边车方案和本地兜底接口草案（写文档即可）。下载 Windows 二进制和真机运行由本机在用户确认后做。"
> 作者：云端主开发会话。依据：WeKnora 源码 `Tencent/WeKnora@4df7ccb`（v0.8.2，2026-09-26），文中路径都指这个提交。**只读了源码，没有运行**（云端没有 Windows，也没有构建 Go + cgo 的环境）。

## 0. 结论（先看这里）

1. **Windows 没有官方的无界面服务端**。Lite 的服务端单文件只发布了 Linux / macOS 版；Windows 只有桌面应用安装包（Wails，带 WebView 界面，每次启动用随机端口）。要做边车，需要**自己在 Windows 上用 cgo 编译 `cmd/server`**（依赖 go-sqlite3、sqlite-vec、duckdb），可以放进我们的 Windows CI。
2. **记忆功能拿不到"智能"那一半**。WeKnora 的记忆模型设计得很好（5 类、主题去重与取代、待确认收件箱、过期、重要度、每日合并），但**自动抽取只在 WeKnora 自己的对话流程里触发，召回也只在它内部用**；对外的 REST 只有增删改查和确认 / 拒绝，内置 MCP 服务**没有任何记忆工具**。OctoAgent 的对话不经过 WeKnora，所以边车方案对记忆几乎只剩"存储"。
3. **知识库这一半有真价值**：内置 MCP 服务提供检索、grep、读文档、问答、wiki、文档导入等 11 个工具，外加完整 REST。
4. **建议修正方案 C**（需本机拍板）：
   - **知识库（kb）**：维持方案 C——WeKnora Lite 边车为可选增强，oa-kb 为默认 / 兜底实现，通过同一个 `dyn KnowledgeService` 接入 oa-kernel。
   - **记忆（memory）**：改为**方案 B（移植）**——把 WeKnora 的记忆**数据模型和规则**移植进 `oa-memory`（Rust + SQLite），抽取用 OctoAgent 自己的模型在会话结束时做。这样才真正能"纠正一次、下次生效"，而且不依赖边车进程。
5. **安全注意**：服务端默认监听 `0.0.0.0:8080`（`config/config.yaml`），做边车时必须改成 `127.0.0.1` + 随机端口。

## 1. 发布与构建

| 项 | 事实 | 出处 |
|---|---|---|
| 许可 | MIT（第三方组件各自许可见 `THIRD_PARTY_NOTICES.md`） | `LICENSE` |
| Lite 服务端发布平台 | linux/amd64、linux/arm64、darwin/amd64、darwin/arm64 的 tar.gz；**无 Windows** | `.github/workflows/release-lite.yml` 第 2a 段 |
| Windows 发布物 | `WeKnora-Lite-App_*_windows_amd64_setup.exe`（Wails 桌面应用，NSIS 安装包） | 同上第 2b 段 |
| 构建命令 | `CGO_ENABLED=1 go build -tags "sqlite_fts5" -o WeKnora-lite ./cmd/server`，`EDITION=lite` 只影响版本信息（ldflags） | `Makefile` `build-lite`、`scripts/get_version.sh` |
| cgo 依赖 | `mattn/go-sqlite3`、`asg017/sqlite-vec-go-bindings`、`duckdb/duckdb-go`（带 windows-amd64 预编译库） | `go.mod` |
| 前端 | 服务端可选内嵌 `web/`（`npm run build`）；边车不需要界面，可 `SKIP_FRONTEND=1` | `Makefile` |

**Windows 构建建议**：在 `.github/workflows/` 加一个手动触发的 job（`windows-latest`，装 Go + MSYS2 mingw-w64 gcc），`go build -tags sqlite_fts5 ./cmd/server`，产物上传为 artifact。CI 归协调会话，需要时由本机提给它。

## 2. 进程与配置

- 配置来源：`config/config.yaml`（viper 依次查 `.` 和 `./config`）+ 环境变量（`.env.lite.example`）。
- Lite 关键环境变量：`DB_DRIVER=sqlite`、`DB_PATH`、`RETRIEVE_DRIVER=sqlite`、`STORAGE_TYPE=local`、`LOCAL_STORAGE_BASE_DIR`、`STREAM_MANAGER_TYPE=memory`、`SYSTEM_AES_KEY`、`JWT_SECRET`、`NEO4J_ENABLE=false`、`WEKNORA_SANDBOX_MODE=disabled`、`ENABLE_GRAPH_RAG=false`、`CONCURRENCY_POOL_SIZE`。
- 监听：`server.host` / `server.port`，**默认 `0.0.0.0:8080`**，端口被占用时重试 10 次（`cmd/server/listen.go`）。
- 文档解析：Lite 内置 Simple 解析；`DOCREADER_ADDR` 指向可选的独立 docreader（gRPC，Python），边车不启用。
- 模型：需要为它配置 chat / embedding 模型（`config/builtin_models.yaml.example`，或 Ollama）。**这意味着 WeKnora 会另外调用一套模型**，OctoAgent 需要把用户的模型设置同步给它。

## 3. 鉴权（外部程序怎么调用）

中间件依次尝试：免鉴权白名单 → `Authorization: Bearer <JWT>` → `X-API-Key`（`internal/middleware/auth.go`）。

- `POST /api/v1/auth/auto-setup` 只给桌面应用用：要求 `X-WeKnora-Desktop-Token`，而这个令牌只有 `cmd/desktop` 会设置（`handler.SetLiteSetupToken`）。**无界面服务端用不了**。
- 边车可行的做法：首次启动时 `POST /auth/register`（本地账号，随机密码存系统凭据库）→ `POST /auth/login` 拿 JWT（`/auth/refresh` 续期）；或登录后 `POST /api/v1/tenants/{id}/api-keys` 建一个 API key，之后一律 `X-API-Key`。之后应设 `DISABLE_REGISTRATION=true`。

## 4. 知识库接口

**内置 MCP 服务**：路由 `/mcp/:endpoint_id`，每个端点单独的 Bearer 令牌；端点由 `/api/v1/mcp-endpoints` 创建（`internal/router/routes_mcp_endpoint.go`）。工具分四组（`internal/types/mcp_endpoint_tools.go`）：

| 组 | 工具 |
|---|---|
| retrieve | `list_knowledge_bases`、`search_knowledge`、`grep_chunks`、`list_documents`、`read_document` |
| chat | `ask`（基于知识库的问答，带引用） |
| wiki | `wiki_search`、`wiki_read_page`、`wiki_index` |
| ingest | `add_document`、`update_document`、`delete_document` |

OctoAgent 已有 MCP stdio 客户端；这里是 HTTP 传输，需要确认客户端是否支持 streamable HTTP，否则走 REST。完整 REST 见 `docs/swagger.yaml`。

## 5. 记忆接口

**数据模型**（`internal/types/memory.go`）——值得原样借鉴：

| 字段 | 含义 |
|---|---|
| `kind` | `profile` 画像 / `preference` 偏好 / `fact` 事实 / `task` 任务 / `interest` 兴趣；其中画像、偏好、兴趣是**常驻**类，总是注入上下文，其余按需召回 |
| `content`、`topic`、`normalized_key` | 陈述、可读主题、归一化主题键；**同键的新条目取代旧条目**（"我用 MySQL" → "迁到 Postgres"），读路径不需要模型 |
| `importance`（默认 3）、`use_count`、`last_used_at` | 排序与容量淘汰（超过上限时归档排名最低的） |
| `origin` | `explicit` 用户在对话里明确要求记住 / `extracted` 后台抽取 / `manual` 在记忆管理器里写的 |
| `status` | `active` / `superseded` / `archived` / **`pending`**（系统推断出来、等用户确认） |
| `valid_from`、`invalid_at`、`expires_at` | 有效期；`expires_at` 让"本周完成迁移"这类短期任务自动失效 |
| `source_session_id`、`source_message_id`、`replaces_id`、`superseded_by` | 来源与取代链 |

**REST**（`internal/router/routes_memory.go`，需完整权限的 API key）：`GET/PUT /memory/settings`；`GET /memory/items?status=&limit=&offset=`（**只能按状态分页，不能按内容检索**）；`POST /memory/items`（`kind`、`content`、`importance`，记为 `manual`）；`PUT/DELETE /memory/items/:id`；`POST /memory/items/:id/confirm | reject`；`DELETE /memory/items`；`GET /memory/topics`、`DELETE /memory/topics/:id`、`POST /memory/topics/:id/promote`；`GET/DELETE /memory/documents`。

**对外拿不到的部分**：
- 抽取：`memory.Service.ScheduleExtraction(session, message, model)`，唯一调用点是 WeKnora 自己的问答处理器 `internal/handler/session/qa.go`。
- 召回：`internal/application/service/chat_pipeline/memory_recall.go`，只在它的对话管道里用。
- 合并：每日一次的合并任务（`memory/consolidate.go`），同样内部。

## 6. 建议：修正后的 M2 形态（需本机拍板）

| 部分 | 原方案 C | 建议 | 理由 |
|---|---|---|---|
| kb | WeKnora Lite 边车为默认，oa-kb 兜底 | **oa-kb 为默认，WeKnora 边车为可选增强**（设置里开） | Windows 无官方服务端、需自建 cgo 构建；要另配一套模型；默认路径不应依赖外部进程 |
| memory | WeKnora 记忆 + 收件箱 | **移植 WeKnora 的记忆模型进 `oa-memory`**（Rust + SQLite），抽取 / 召回 / 合并由 OctoAgent 自己做 | 抽取和召回对外不可用；只剩存储的话，边车不如本地 SQLite |

移植范围（估计 800–1200 行 Rust，本机 L4 的一部分，云端可以代写）：5 类 + 常驻类注入；`normalized_key` 取代；`pending` 收件箱（确认 / 修改 / 丢弃）；`expires_at`；重要度 + 使用次数排序与容量归档；会话结束时用当前模型抽取（提示词参考 `internal/application/service/memory/extract.go`，注明 MIT 出处）。

## 7. 最小边车方案（仅在启用"WeKnora 增强知识库"时）

1. **获取**：Windows 用我们 CI 构建的 `weknora-lite.exe`（§1），校验 SHA-256 后放进 `%LOCALAPPDATA%\OctoAgent\weknora\`；下载前由本机向用户确认（本机规则）。
2. **配置**：生成 `config.yaml`（`server.host: 127.0.0.1`，`server.port` = 启动前探测到的空闲端口）和环境变量（`DB_PATH`、`LOCAL_STORAGE_BASE_DIR` 指向上述目录；`SYSTEM_AES_KEY`、`JWT_SECRET` 首次随机生成并存凭据库；关闭 Neo4j、沙箱、Graph RAG；`CONCURRENCY_POOL_SIZE=2`）。
3. **启动 / 停止**：作为 oa-kernel 插件——`apply` 里启动子进程（Windows 用 Job Object，保证 OctoAgent 退出时子进程一起退出），轮询 `/health`（或 `/api/v1/auth/config`）就绪后 `provide::<dyn KnowledgeService>(WeKnoraKb)`；`on_dispose` 里先优雅关闭（`shutdown_timeout` 30 s），超时再结束进程。插件卸载后，服务注册表自动退回 oa-kb（K1 的提供者栈）。
4. **鉴权初始化**：首次 register → login → 建 API key → 存凭据库；之后只用 `X-API-Key`。
5. **模型同步**：把用户在 OctoAgent 设置的模型写进它的模型配置；模型设置变化时重载该插件（依赖 `ModelProfile`，K2 自动完成）。
6. **健康与降级**：连续 3 次调用失败 → 标记插件失败、服务自动退回 oa-kb，界面提示"增强知识库暂不可用"。

## 8. 本地兜底接口草案（oa-kernel 服务）

两个服务都以 trait 对象注册：`ctx.provide::<dyn KnowledgeService>(...)`、`ctx.provide::<dyn MemoryService>(...)`。异步方法按规范用原生 `async fn in trait` + `trait_variant` 生成 Send 版本；下面只写签名。

```rust
/// 知识库：oa-kb（默认）与 WeKnora（可选）两种实现。
pub trait KnowledgeService: Send + Sync {
    fn backend(&self) -> &'static str;                                  // "oa-kb" / "weknora"
    async fn list_bases(&self) -> Result<Vec<KbInfo>, KbServiceError>;
    async fn search(&self, q: &KbQuery) -> Result<Vec<KbHit>, KbServiceError>;   // KbQuery { text, bases, top_k }
    async fn read(&self, doc: &DocRef, max_chars: usize) -> Result<String, KbServiceError>;
    async fn ingest(&self, base: &str, src: IngestSource) -> Result<DocRef, KbServiceError>;
    async fn remove(&self, doc: &DocRef) -> Result<(), KbServiceError>;
}
pub struct KbHit { pub doc: DocRef, pub title: String, pub snippet: String, pub score: f32, pub location: Option<String> }

/// 记忆：oa-memory 实现（移植 WeKnora 模型，见 §6）。
pub trait MemoryService: Send + Sync {
    /// 常驻块：profile / preference / interest，按重要度截断到 `budget_chars`。
    async fn resident(&self, budget_chars: usize) -> Result<Vec<Memory>, MemoryError>;
    /// 按问题召回（全文 + 主题匹配），会累加 use_count。
    async fn recall(&self, query: &str, limit: usize) -> Result<Vec<Memory>, MemoryError>;
    /// 写入；同 normalized_key 的活动条目被取代。推断出的条目以 Pending 写入。
    async fn remember(&self, draft: MemoryDraft) -> Result<Memory, MemoryError>;
    async fn inbox(&self) -> Result<Vec<Memory>, MemoryError>;                 // status = Pending
    async fn confirm(&self, id: &MemoryId, edited: Option<String>) -> Result<Memory, MemoryError>;
    async fn reject(&self, id: &MemoryId) -> Result<(), MemoryError>;
    async fn forget(&self, id: &MemoryId) -> Result<(), MemoryError>;
}
pub enum MemoryKind { Profile, Preference, Fact, Task, Interest }
pub enum MemoryStatus { Active, Superseded, Archived, Pending }
pub enum MemoryOrigin { Explicit, Extracted, Manual }
pub struct MemoryDraft { pub kind: MemoryKind, pub content: String, pub topic: String,
                         pub importance: u8, pub origin: MemoryOrigin, pub inferred: bool,
                         pub expires_at: Option<OffsetDateTime>, pub source_session: Option<SessionId> }
```

与 M3 的衔接：`oa-hooks` 的 `SessionEnded` 事件触发抽取；"纠正一次、下次遵守"= 抽取出 `preference`（`origin = Explicit` 直接生效，推断的进收件箱）→ 下次会话的常驻块里就有它。

## 9. 给本机的 M1 真机 spike 清单

只在决定保留"WeKnora 增强知识库"时需要做：

1. 用 CI 构建（§1）或本机装 Go + mingw 构建 `weknora-lite.exe`，记录体积。
2. 按 §7 的配置启动，确认只监听 127.0.0.1，记录冷启动时间、空闲内存、导入 10 份 Office 文档后的内存和磁盘。
3. register / login / API key 流程走通。
4. 导入 docx / xlsx / pptx / pdf 各一份，`search_knowledge` 与 oa-kb 的检索结果对比（中文）。
5. MCP 端点：OctoAgent 的 MCP 客户端能否以 HTTP 方式连上；不能的话记下需要补的传输。
6. 结束 OctoAgent 进程，确认子进程随之退出、没有残留端口。

## 10. 风险

- 上游迭代快（v0.8.x，周更级），REST / MCP 接口可能变；边车版本需固定并有兼容测试。
- 自建 cgo 构建增加 CI 时间（duckdb 大），建议单独 job、按需触发。
- WeKnora 另跑一套模型会翻倍用户的 token 开销；默认关闭是必要的。
