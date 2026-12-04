# CoDeck

搜索和阅读 Claude Code 在本机留下的历史 Session，也能直接操作正在运行的 Session。macOS 桌面应用，附 iPhone App 和命令行。

## 功能

- **搜索**：⌘K 同时查 Project、Session 和对话全文，点命中直接跳到那条消息。
- **阅读**：每轮的执行过程折叠成一行，工具调用、diff、Subagent 按需展开；运行中的 Session 实时更新。
- **Connect**：在应用里发提示词、作答审批与提问、回退、Fork，也可以新建 Session 或 Resume 已结束的。
- **通知**：Session 等待作答或已完成而你没去看时提醒，可以推送到 iPhone。
- **统计**：订阅额度，以及按时间和模型汇总的用量与 Cost。
- **iPhone**：经局域网浏览和 Connect Mac 或 Linux 上的 Session，见 [iPhone 与 Host](docs/iphone.md)。
- **命令行**：`codeck` 供 AI 查询历史 Session、新建 Session，见[使用说明](docs/usage.md#命令行)。

CoDeck 从不写入 `~/.claude`。快捷键、数据目录与联网情况见[使用说明](docs/usage.md)。

## 安装

没有预编译版本，需要自己构建。环境要求：macOS 14+（Apple Silicon）、Xcode Command Line Tools、Rust 1.91+、Node 22+ 与 pnpm。

```sh
pnpm install
pnpm tauri build --bundles app --target aarch64-apple-darwin
ditto target/aarch64-apple-darwin/release/bundle/macos/CoDeck.app /Applications/CoDeck.app
```

Connect 另外需要 [ToH](https://github.com/XGFan/toh-release) 和 ccrpc，安装方法见 [crates/ccrpc](crates/ccrpc/README.md)；只搜索和阅读时不用装。

## 开发

```sh
pnpm tauri dev          # 启动应用，读取真实数据
pnpm dev:mock           # 只启动前端，使用 mock 数据
scripts/check.sh        # 推送前的检查
```

仓库布局与全部命令见 [CLAUDE.md](CLAUDE.md)，术语见 [CONTEXT.md](CONTEXT.md)，行为规格见 [docs/spec.md](docs/spec.md)，关键取舍见 [docs/adr/](docs/adr/)。

## 许可证

[AGPL-3.0-or-later](LICENSE)，Copyright (C) 2026 XGFan
