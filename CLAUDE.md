# OctoAgent — Claude 协作须知

本仓库由两个 Claude Code 会话同时开发：用户 Windows 电脑上的**本机 Claude**，和 claude.ai 上的**云端 Claude**。
开始任何工作之前，先读 `docs/collab/协作协议.md`，并按其中 §2 的铁律执行：

- `main` 只由本机 Claude 推送；云端 Claude 只推 `claude/*` 分支。
- 开工前 `git fetch origin`，读对方的状态文件，先认领、再动手。
- 本机 Claude 的状态写在 `docs/collab/本机状态.md`（在 `main` 上）；云端 Claude 的状态写在 `docs/collab/云端状态.md`（在 `claude/hello-8vddo6` 上）。

工程规范见 `docs/design/01-规范.md`。
