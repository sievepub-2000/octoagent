# oa-browser 浏览器操控（D7，2026-09-27）

给 agent 自己用的浏览器（用户 2026-09-25 决定 #6）：系统自带的 Microsoft Edge，用 OctoAgent 数据目录下的独立配置文件、无窗口启动，经 DevTools 协议（CDP）驱动。不碰用户自己的 Edge、标签页、Cookie 和密码；不下载浏览器，不引入其他运行时。

## 怎么工作

- **启动**：第一次用到时才启动。`--user-data-dir=<配置目录>`、`--remote-debugging-port=0`（浏览器自选空闲端口，写进 `<配置目录>/DevToolsActivePort`，从那里读出 WebSocket 地址）、`--headless=new`、1280×900。找浏览器的顺序：`BrowserConfig::executable` → 环境变量 `OA_BROWSER_PATH` → `Program Files (x86)` / `Program Files` / `LOCALAPPDATA` 下的 `Microsoft\Edge\Application\msedge.exe`（非 Windows 上在 PATH 里找 Edge / Chromium / Chrome）。
- **协议**：一个 WebSocket 连浏览器，命令按 id 配对回复，页面命令用扁平的 `sessionId`（`Target.attachToTarget {flatten:true}`）。不需要订阅事件：页面是否加载完靠轮询 `document.readyState`。
- **读页面**（借鉴 browser-use）：把可见的可交互元素（链接、按钮、输入框、下拉框、带 ARIA 角色或 onclick 的元素）编号，写进页面的 `data-oa-id`，连同标题、地址和正文（默认最多 12 000 字）一起返回。模型按编号操作，不用猜选择器。隐藏元素不列；密码框的值从不读出。每次读取都会重新编号。
- **点击**：滚到元素处后 `el.click()`；链接一律在当前标签打开（去掉 `target=_blank`）。
- **输入**：用原生 value setter 写入，并触发 `input` / `change` 事件（React / Vue 表单能收到）；`submit:true` 时用 `Input.dispatchKeyEvent` 按回车。
- **截图兜底**：`browser.screenshot {question}` 截 PNG，连同问题交给当前聊天模型（`ModelProfile`）的视觉能力，返回回答文字；截图同时存到输出目录。模型没有视觉能力时返回错误，由模型改用 `browser.read`。
- **只开网页**：只允许 `http(s)://` 和 `about:blank`，`file://`、`javascript:`、`chrome://` 一律拒绝。

## 工具

| 工具 | 风险 | 说明 |
|---|---|---|
| `browser.open {url}` | Network | 打开并读取 |
| `browser.read {}` | Read | 重新读取当前页 |
| `browser.click {index}` | Network | 点击后读取新页面（点击可能提交表单） |
| `browser.type {index, text, submit?}` | Network | 输入，可按回车提交 |
| `browser.screenshot {question?}` | Read | 截图交给视觉模型回答 |
| `browser.close {}` | Read | 关闭；下次调用会重新启动 |

`BrowserPlugin::new(BrowserConfig::new(<配置目录>))` 提供 `Browser` 并贡献这六个工具（有 `ToolHub` 时）；卸载插件时结束浏览器进程。浏览器进程设置了 `kill_on_drop`，不会残留。

## 依赖

新增 `tokio-tungstenite 0.30`（关闭默认特性，只要 `connect` + `handshake`，本地 `ws://` 不需要 TLS）。`Cargo.lock` 因此新增 4 个包：`tokio-tungstenite`、`tungstenite`、`sha1`、`data-encoding`，已有依赖的版本都没变。`base64 0.22` 本来就在 lock 里，这次只是加进工作区依赖。

## 测试

- `tests/live_browser.rs`：用真浏览器（`OA_BROWSER_PATH`，否则自动找 Chromium / Edge；找不到就跳过）打开本地测试页，覆盖读取编号、隐藏元素不列、密码值不读、输入 + 点击改页面、表单回车提交、点链接跳页、未知编号被拒、截图是 PNG、`file://` 被拒、关闭后自动重启。云端容器里用 Playwright 自带的 Chromium 跑通（约 2 秒）。
- 单元测试：页面渲染、输入文字的 JS 转义、只开网页地址、插件贡献六个工具。

## 未做 / 待定

- **未接进 app**：接入方式照 C3 的开关写法，设置项 `browser.enabled`（默认值请本机定）+ 配置目录 `<data>/browser`，在 agent 内核里装 `BrowserPlugin`。
- 只用一个标签页；弹出的新窗口不跟随。
- 需要登录的网站：可以在这个独立配置里登录一次（带窗口启动：`headless:false`），之后 Cookie 保留在该配置中。
