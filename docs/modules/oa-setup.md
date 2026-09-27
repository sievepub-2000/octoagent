# oa-setup 安装包（E4，2026-09-27）

纯 Rust 的安装 / 卸载程序，不用 WiX、Inno Setup 或任何外部工具。

## 打包

```text
cargo xtask dist                      # 在 Windows 上
cargo xtask dist --target x86_64-pc-windows-msvc
```

`xtask` 先 `cargo build --release --locked -p octoagent -p oa-setup`，再把 `octoagent.exe`（主题、语言包、内置技能都已编进主程序，不需要另外带文件）和 `version.txt` 压成 zip，**追加到 `oa-setup.exe` 末尾**，写出 `dist\OctoAgent-Setup-<版本>.exe`。zip 的中央目录在文件末尾，zip 库能跳过前面的程序直接读出，所以安装程序打开自己的 exe 就能拿到文件，不需要重新编译、也不需要资源编译器。`.cargo/config.toml` 里的别名：`xtask = "run --package xtask --"`。`/dist/` 已在 `.gitignore` 中。

## 安装

- 默认目录 `D:\Program Files\octoagent`（1.0 要求）；没有 D 盘时用 `%ProgramFiles%\OctoAgent`。对话框：**是** = 安装，**否** = 选择其他位置（系统文件夹选择器；选中的是盘符根目录或非空文件夹时自动在下面建 `octoagent` 子目录，这样卸载时不会清空别人的文件夹），**取消** = 退出。
- 目标目录不可写（如 Program Files）时，以 `runas` 重新启动自己（UAC 提示）——不需要清单文件。
- 写文件：先写 `*.oa-new` 再替换；旧文件被占用（OctoAgent 正在运行）时先把它改名挪开（Windows 允许给运行中的 exe 改名），所以覆盖升级不会失败。
- 卸载程序 `uninstall.exe` = 安装程序去掉 zip 后的那部分。`install-manifest.txt` 记录装了哪些文件。
- 开始菜单快捷方式 `OctoAgent.lnk`（`IShellLinkW` + `IPersistFile`）：管理员安装时放进所有用户的开始菜单，否则放进当前用户的。
- "应用和功能"卸载项：`HKLM`（管理员）或 `HKCU` 的 `...\Uninstall\OctoAgent`，包含 DisplayName / DisplayVersion / Publisher / InstallLocation / DisplayIcon / UninstallString / QuietUninstallString / EstimatedSize / NoModify / NoRepair。
- 用户数据在 `%APPDATA%\OctoAgent` 和 `%LOCALAPPDATA%\OctoAgent`，安装和升级都不碰。
- 结束时询问是否立即启动。
- 参数：`/S` 静默，`/D=<目录>` 指定目录。

## 卸载

- `uninstall.exe` 先把自己复制到临时目录并从那里继续（`/stage2=<目录>`），这样才能删掉安装目录；需要管理员权限时同样以 `runas` 重启自己。
- 只删 manifest 里列出的文件，再删空文件夹；用户自己放进安装目录的文件会保留。文件被占用时重试几次，仍删不掉就提示先退出 OctoAgent。
- 删除开始菜单快捷方式和卸载项。
- **询问是否同时删除用户数据**（对话、设置、长期记忆、知识库），默认不删。
- 临时目录里的卸载程序副本登记为重启后删除（`MoveFileExW`）。

## 测试

- Linux 上：安装目录的选择、payload 打包与读取（包括"exe + zip"这种格式）、安装 → 覆盖升级 → 卸载只删自己的文件、没有 payload 时的提示，共 4 项。
- Windows 目标 `clippy -D warnings` 零告警。**未真机装过**：请在 Windows 上 `cargo xtask dist`，然后装到 `D:\Program Files\octoagent`（UAC）、检查开始菜单和"应用和功能"、覆盖升级、卸载（保留数据 / 删除数据两种）。

## 未做

- 没有签名（Authenticode）。签名会改动 exe 末尾，将来签名时要先追加 payload 再签，并确认 zip 读取不受签名块影响（或改为把 payload 放进资源段）。
- 程序图标：主程序目前没有嵌入图标资源，快捷方式和卸载项用的是 exe 的默认图标。
