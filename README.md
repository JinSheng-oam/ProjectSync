# ProjectSync

ProjectSync 是 Windows 桌面同步工具，将本地项目目录与 WebDAV 双向同步。每个项目可单独设置包含、排除规则，也可跳过 Git 已跟踪的文件。其他设备可以发现远端项目并选择绑定。

## 使用

1. 在「WebDAV 节点」添加服务器并测试连接。
2. 添加或绑定项目，选择本地目录、远端目录和同步范围，再查看首次同步预览。
3. 在「冲突中心」选择保留方式。配置 OpenAI 兼容服务后，也可生成 AI 合并稿，审阅后确认写入。

AI 同步范围建议会发送相对路径和需求；AI 冲突合并会向配置的服务发送冲突文件文本。Git 排除按本机项目绑定保存。

冲突合并也支持 Codex CLI：先在终端安装并登录 Codex CLI，再到「AI 设置 → 冲突合并」选择 Codex CLI，测试连接后保存。合并结果仍须审阅并确认写入；AI 同步范围建议继续使用兼容 API。

## 从源码运行

准备 Windows、PowerShell 7、Node.js、pnpm 和 Rust MSVC 工具链。通过 Visual Studio Installer 安装「使用 C++ 的桌面开发」，包含 MSVC x64/x86 和 Windows SDK。启动和打包脚本会自动加载编译环境。运行：

```powershell
.\start.ps1
```

构建 NSIS 安装包可运行 `.\build-installer.ps1`。本地开发页面使用 `http://localhost:1421`；浏览器预览使用模拟数据，真实 WebDAV 同步在桌面应用中运行。

桌面版可在 **常规设置 → 应用更新** 手动检查版本，也可关闭自动检查。更新安装包经 SHA-256 校验后保存到 Windows「下载」目录，点击「立即安装并重启」即可静默安装并自动重新打开。

发布更新时，统一更新 `src-tauri/tauri.conf.json`、`src-tauri/Cargo.toml` 和 `package.json` 中的版本号，将构建生成的 EXE 原名上传至匹配的 GitHub 正式 Release（如 `v1.1.4`），并将该 Release 设为最新。Windows 只发布一个 NSIS `.exe` 安装包。

运行 `reinstall.bat` 或在 PowerShell 7 中运行 `.\reinstall.ps1`，会从当前源码重新打包。脚本使用 NSIS 安装包，打包成功后请求 ProjectSync 退出，再安装新生成的包。可加 `-WhatIf` 查看计划。

开发构建缓存可用 `pwsh -NoProfile -File .\clean-build-cache.ps1` 预览。默认只检查调试增量缓存；可通过 `-Scope Debug` 选择整个调试构建目录，或使用 `-Scope ReleaseIncremental` 选择发布增量缓存。添加 `-Execute` 后仍须输入 `DELETE` 才会清理，且需先关闭 Cargo 和 Rust 编译进程。清理后下次构建会重新编译；发布安装包和同步数据不会被清理。
