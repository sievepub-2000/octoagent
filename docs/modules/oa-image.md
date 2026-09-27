# oa-image：生图（S3）

> 对应生态整合路线 S3（`docs/调研-办公能力生态整合-2026-09-26.md` §1.4「生图就是 HTTP 调用，用 Rust 实现一个 `image.generate` 工具即可，服务商在设置里配置」），由本机在 `e365250` 派给云端。作者：云端主开发会话，2026-09-27。

## 1. 做什么

| 工具 | 作用 | 风险级别 |
|---|---|---|
| `image.generate` | 用用户配置的生图服务生成 1–4 张图（插画、封面、幻灯片背景、海报），保存到 app 自己的输出文件夹，返回文件路径和像素尺寸 | `Risk::Network`（提示词发往外部服务） |

参数：`prompt`（必填，≤2000 字）、`negative_prompt`、`aspect`（`square` / `landscape` / `portrait`）、`count`（1–4）、`provider`（服务 id，默认用户的默认服务）、`name`（文件名）。工具的 JSON Schema 里会列出已配置的服务 id。

## 2. 服务商与协议

| 预设 | 协议 | 默认地址 | 默认模型 | 三种比例的尺寸 |
|---|---|---|---|---|
| `ImageProvider::openai(key, model)` | OpenAI 兼容 `POST {base}/images/generations` | `https://api.openai.com/v1` | `gpt-image-1` | 1024x1024 / 1536x1024 / 1024x1536 |
| `ImageProvider::seedream(key, model)` | 同上（火山方舟与 OpenAI 兼容），附带 `watermark: false` | `https://ark.cn-beijing.volces.com/api/v3` | 必填（方舟控制台的模型或接入点 id） | 2048x2048 / 2560x1440 / 1440x2560 |
| `ImageProvider::wanx(key, model)` | DashScope 异步任务：`POST {base}/services/aigc/text2image/image-synthesis`（`X-DashScope-Async: enable`），再轮询 `GET {base}/tasks/{task_id}` | `https://dashscope.aliyuncs.com/api/v1` | `wanx2.1-t2i-turbo` | 1024\*1024 / 1280\*720 / 720\*1280 |

- 其他 OpenAI 兼容网关：自建 `ImageProvider { api: OpenAiCompatible, base_url, model, sizes, extra }` 即可。`extra` 里的字段并入请求体（DashScope 并入 `parameters`）。
- 返回 base64 或下载链接都支持；下载的内容按文件头校验必须是 PNG / JPEG / WebP / GIF，单张不超过 32 MB，否则报"不是图片"。
- OpenAI 兼容接口没有反向提示词字段，`negative_prompt` 以 `Avoid: …` 追加在提示词后；DashScope 用 `input.negative_prompt`。
- 文件名 = 提示词或指定名称（只保留文字、数字、`-`、`_`，最多 24 字）+ 8 位随机后缀，不会覆盖已有文件。
- `ImageProvider` 的 `Debug` 输出隐藏 API key；错误信息从不包含 key。

## 3. 接入方式（待本机完成）

```rust
let cfg = oa_image::ImageConfig {
    providers: vec![
        oa_image::ImageProvider::wanx(settings.wanx_key.clone(), None),
        oa_image::ImageProvider::seedream(settings.ark_key.clone(), settings.seedream_model.clone()),
    ],
    default_provider: Some("wanx".into()),
    output_dir: app_data_dir.join("images"),
    proxy: settings.proxy.clone(),
    ..Default::default()
};
registry.register(Arc::new(oa_image::ImageGenerate(Arc::new(oa_image::Images::new(cfg)?))));
```

- 按本机要求，设置里加"生图"开关，**默认关**；服务列表（类型、地址、key、模型）和默认服务可编辑，key 建议存系统凭据库（`keyring`）。开关打开且至少有一个服务时才注册。
- 用 K2 工具中心：写一个插件在 `apply` 里 `oa_tools::plugin::contribute(ctx, [tool])`；设置变更时重载该插件即可。

## 4. 错误与错误码

| 错误码 | 变体 | 含义 | 工具返回 |
|---|---|---|---|
| OA-DOC-0201 | `NoProvider` | 没有配置任何生图服务 | Fatal，提示用户去设置 |
| OA-DOC-0202 | `UnknownProvider` | 指定的服务 id 不存在 | InvalidArgs，列出可用 id |
| OA-DOC-0203 | `MissingKey` | 服务没有 API key（不发请求） | Fatal，提示用户去设置 |
| OA-DOC-0204 | `Network` | 网络错误 | Retryable |
| OA-DOC-0205 | `Status` | 服务返回非 2xx（附服务的错误信息） | 429 / 5xx 为 Retryable，其余 Fatal |
| OA-DOC-0206 | `Parse` | 响应格式不对 | Fatal |
| OA-DOC-0207 | `Rejected` | 任务失败或内容审核拦截 | Fatal，提示改写提示词或告诉用户 |
| OA-DOC-0208 | `Timeout` | DashScope 任务超过等待上限（默认 180 秒） | Retryable |
| OA-DOC-0209 | `NotAnImage` | 返回的不是图片或超过 32 MB | Fatal |
| OA-DOC-0210 | `Io` | 写文件失败 | Retryable |

## 5. 验证情况（2026-09-27，Linux）

- `cargo test -p oa-image`：2 项单元测试（base64 解码、文件名）+ 7 项 HTTP 集成测试（本地模拟服务器扮演三类接口：base64 与链接两种返回、请求体字段与尺寸映射与 `extra` 合并、401 / 审核拦截 / 503、非图片内容、DashScope 异步头与轮询、任务失败、超时、部分结果被审核过滤、服务选择与缺 key 不发请求、key 不出现在错误和 Debug 中、工具参数校验与输出），全部通过。
- clippy `-D warnings` 零警告；按 `rustfmt.toml` 格式化。
- **未实网验证**：云端访问不了 OpenAI / 火山方舟 / DashScope。接口形状按各家公开文档实现，需要本机用真实 key 各跑一次冒烟测试，特别确认：Seedream 当前模型 id 与支持的尺寸、万相模型名与尺寸范围。

## 6. 后续

- 图生图 / 局部重绘（OpenAI `images/edits`、万相图像编辑）未做。
- 可按模型自动选择尺寸（例如 DALL·E 3 的 1792x1024），目前由 `sizes` 配置。
