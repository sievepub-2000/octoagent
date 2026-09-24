---
root: .
allow:
  - crates/oa-kb/src/**
  - crates/oa-kb/tests/**
check:
  - cargo clippy -p oa-kb --all-targets --message-format short -- -D warnings
  - cargo test -p oa-kb --message-format short
context:
  - crates/oa-kb/Cargo.toml
  - crates/oa-core/src/error.rs
  - docs/design/07b-知识库.md
read_only:
  - dom_smoothie-0.18.1
  - htmd-0.5.5
  - pdf-extract-0.12.0
  - encoding_rs-0.8.35
max_iters: 120
---
# 任务卡 v1-K1：知识库仓库、画像、转换与摄入（oa-kb）

## 背景
设计见预读 `07b-知识库.md`（第十二章）。本卡实现仓库结构、知识库画像、转换器与摄入；检索与体检在 K2。**先用 search 在只读目录中确认 `dom_smoothie`、`htmd`、`pdf-extract` 的实际 API**（例如 `dom_smoothie::Readability::new(html, Some(url), None)` 与 `.parse()`、`htmd::convert(html)`、`pdf_extract::extract_text_from_mem`），不要臆造。

## 公共 API（逐字一致；模块 `vault.rs`、`profile.rs`、`convert/`、`ingest.rs`、`error.rs`）
```rust
pub use error::KbError;          // Io、Http(String)、Blocked(String)、Unsupported(String)、TooLarge{limit_mb}、Convert(String)、Invalid(String)；实现 HasErrorCode（新增域用 ErrorDomain::Doc，OA-DOC-0101 起）

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct KbProfile { pub name: String, pub description: String, pub persona: String, pub answer_rules: String,
                       pub auto_use: AutoUse, pub created_at: String /* RFC3339 */ }
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)] #[serde(rename_all = "snake_case")]
pub enum AutoUse { Always, Mention }

pub struct Vault { /* root */ }
impl Vault {
    /// 新建：创建 schema.md、index.md、log.md、raw/、wiki/、attachments/、.octoagent/kb.toml（写入画像）。已存在非空目录 → Invalid。
    pub fn create(root: &std::path::Path, profile: KbProfile) -> Result<Vault, KbError>;
    /// 打开：若 .octoagent/kb.toml 不存在（例如用户已有的 Obsidian 仓库），在 `<root>/OctoAgent/` 下建立 raw/ wiki/ index.md log.md schema.md，
    /// 画像取默认（name = 文件夹名），不改动其它文件；返回的 Vault 记录 `managed_dir`（root 或 root/OctoAgent）。
    pub fn open(root: &std::path::Path) -> Result<Vault, KbError>;
    pub fn root(&self) -> &std::path::Path;
    pub fn managed_dir(&self) -> &std::path::Path;
    pub fn profile(&self) -> &KbProfile;
    pub fn save_profile(&mut self, p: KbProfile) -> Result<(), KbError>;
    pub fn is_obsidian(&self) -> bool;                      // root 下存在 .obsidian/
    /// 写入 raw 文档（文件名 `YYYY-MM-DD-<slug>.md`，重名时追加 -2、-3），YAML 头见下；返回相对 root 的路径。
    pub fn write_raw(&self, doc: &ConvertedDoc, meta: &RawMeta) -> Result<String, KbError>;
    /// 写 wiki 页面：rel 必须以 "wiki/" 开头或等于 "index.md"；规范化后必须位于 managed_dir 内（拒绝 `..`、绝对路径、盘符）。
    pub fn write_wiki_page(&self, rel: &str, content: &str) -> Result<(), KbError>;
    /// log.md 只追加：`- {RFC3339} {entry}\n`
    pub fn append_log(&self, entry: &str) -> Result<(), KbError>;
    pub fn read_page(&self, rel: &str, max_chars: usize) -> Result<String, KbError>;   // 同样的路径校验；超长截断并注明
    pub fn list_pages(&self, folder: Option<&str>) -> Result<Vec<String>, KbError>;   // 所有 .md（相对 root），排除 .obsidian/ 与 .octoagent/
    pub fn find_by_hash(&self, sha256: &str) -> Result<Option<String>, KbError>;        // 扫描 raw/ 的 YAML 头
    pub fn attachments_dir(&self) -> std::path::PathBuf;
}
pub fn slugify(title: &str) -> String;                     // 保留中文、字母、数字，其余转 '-'，合并连续 '-'，最长 60 字符
pub fn normalize_url(url: &str) -> Result<String, KbError>;// 去掉 fragment、默认端口、末尾 '/'，小写 host；非 http/https → Blocked

#[derive(Clone, Debug, PartialEq)] pub struct ConvertedDoc { pub title: String, pub markdown: String, pub attachments: Vec<(String /*file name*/, Vec<u8>)> }
#[derive(Clone, Debug, PartialEq)] pub struct RawMeta { pub source: String, pub kind: String /* web|pdf|docx|xlsx|pptx|image|text|html|clipboard|document */,
                                                        pub fetched_at: String, pub sha256: String, pub converter: String }
// raw 文件 YAML 头：---\ntitle: ...\nsource: ...\ntype: ...\nfetched_at: ...\nsha256: ...\nconverter: ...\n---\n（字符串值加双引号并转义）

// convert/ ——转换器
pub trait Converter: Send + Sync {
    fn name(&self) -> &'static str;
    fn accepts(&self, mime: &str, ext: &str) -> bool;   // ext 小写、不带点
    fn convert(&self, bytes: &[u8], hint: &SourceHint) -> Result<ConvertedDoc, KbError>;
}
#[derive(Clone, Debug, Default)] pub struct SourceHint { pub url: Option<String>, pub file_name: Option<String>, pub content_type: Option<String> }
pub struct HtmlConverter;     // 编码识别（Content-Type charset → <meta charset> → encoding_rs 检测 UTF-8/GB18030）→ dom_smoothie 正文 → htmd；标题取 Readability 结果或 <title>
pub struct PdfConverter;      // pdf_extract::extract_text_from_mem；按换页符 \x0C 分页生成 "## 第 N 页"；无文字时 Err(Unsupported("scanned pdf needs OCR"))
pub struct TextConverter;     // txt/md 原样（去 BOM、统一换行）；csv → Markdown 表格（前 500 行，含表头转义 `|`）；json → ```json 代码块
/// Office 与图片由应用层注入（依赖 Office 驱动与 OCR，本 crate 不直接依赖它们）。
pub type ExternalConvert = std::sync::Arc<dyn Fn(&std::path::Path) -> Result<ConvertedDoc, KbError> + Send + Sync>;
pub struct Converters { /* 内置 + 外部 */ }
impl Converters {
    pub fn builtin() -> Converters;
    pub fn with_external(self, exts: &[&str], f: ExternalConvert) -> Converters;   // 如 ["docx","doc","xlsx","pptx","png","jpg"]
    pub fn convert_file(&self, path: &std::path::Path) -> Result<ConvertedDoc, KbError>;
    pub fn convert_bytes(&self, bytes: &[u8], hint: &SourceHint) -> Result<ConvertedDoc, KbError>;
}

// ingest.rs
#[derive(Clone, Debug, PartialEq)] pub enum Source { Url(String), File(std::path::PathBuf), Text { title: String, markdown: String, origin: String } }
#[derive(Clone, Debug, PartialEq)] pub enum IngestStatus { Queued, Fetching, Converting, Stored { rel_path: String }, Duplicate { rel_path: String }, Failed { error: String } }
pub struct FetchPolicy { pub max_page_mb: u64, pub max_file_mb: u64, pub fetch_images: bool, pub allow_private_hosts: Vec<String>, pub timeout: std::time::Duration }
impl Default for FetchPolicy;    // 20 / 100 / true / 空 / 30s
/// 获取 + 转换 + 查重 + 写 raw + 追加 log。`progress` 报告状态变化。网页图片下载到 attachments/ 并把 Markdown 中的图片链接改为相对路径（失败的图片保留原 URL）。
pub async fn ingest(vault: &Vault, conv: &Converters, src: Source, policy: &FetchPolicy, http: &reqwest::Client,
                    progress: &(dyn Fn(IngestStatus) + Send + Sync)) -> Result<IngestStatus, KbError>;
/// SSRF 防护：解析主机名（`tokio::net::lookup_host`），任一地址为回环/私有/链路本地/未指定/组播且不在 allow_private_hosts → Blocked。
pub async fn check_url_allowed(url: &str, policy: &FetchPolicy) -> Result<(), KbError>;
```
## 其他要求
- `schema.md` 模板写明：知识库名称与领域描述、目录约定（raw 不可改、wiki 页用 `[[双链]]`、每个 wiki 页末尾"来源"小节列出 raw 文件链接）、页面命名规则、index.md 与 log.md 的格式。`index.md` 初始为标题 + "（尚无页面）"；`log.md` 初始写一条创建记录。
- 时间用 `time` crate（`OffsetDateTime::now_utc()`，RFC3339）。
- 下载时检查 `Content-Length` 与实际读取字节数不超过上限（流式读取计数）。
- 不做任何网页脚本执行；只处理 `text/html`、`application/xhtml+xml`、`application/pdf`、`text/*`、`application/json`；其他 Content-Type → Unsupported。

## 测试（至少 18 个，网络相关用本地 `tokio::net::TcpListener` 起一个极简 HTTP 服务返回固定 HTML/PDF，**不访问外网**）
slugify（中文、符号、长度）、normalize_url、Vault::create 结构与画像读写、open 现有 Obsidian 仓库（有 .obsidian/）只建 OctoAgent/ 子目录、write_wiki_page 路径穿越被拒、append_log 只追加、write_raw 重名追加序号与 YAML 头可解析、HtmlConverter（带 GBK 编码的页面、正文提取出标题与段落、表格转为管道表）、TextConverter 的 csv 与 json、Converters 外部注入被调用、ingest URL（本地服务）→ Stored、重复提交 → Duplicate、超过大小上限 → TooLarge、127.0.0.1 默认被 Blocked（本地服务测试时把 "127.0.0.1" 放入 allow_private_hosts）。
