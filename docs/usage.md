# 使用说明

iPhone App 与局域网访问见 [iPhone 与 Host](iphone.md)。

## 快捷键

| 按键 | 作用 |
|---|---|
| ⌘K | 搜索 Session、Project 和对话内容（⇥ 跳段，Project 上 ⌘↵ 限定范围） |
| ⌘F | 在当前 Session 内查找（Enter / ⇧Enter 上下跳转） |
| `j` / `k` | 跳到下一个 / 上一个你的输入 |
| ⌘↑ / ⌘↓ | 跳到对话顶部 / 底部 |
| ⌘N | 新建 Session（⌘O 选其他目录） |
| ↑ / ↓ | 在 Session 列表中切换（列表获得焦点时） |
| ⌃⌘L | 收起 / 展开 Session 列表 |
| ⌘, | 设置 |
| Esc | 关闭搜索、查找或 Subagent 面板 |

Connect 后，焦点在输入区时：

| 按键 | 作用 |
|---|---|
| Enter | 空闲时发送；忙时插话，当前工具调用结束后送达；等待作答时把焦点移到请求卡片 |
| ⌘Enter | 忙时中断本轮，立即发送 |
| ↑（光标在第一行） | 忙时把排队的消息取回输入框编辑 |
| Esc | 中止本轮 |
| 1 / 2 / 3 | 选第一张请求卡片的选项（焦点不在输入框里时） |

## 数据目录

依次取设置中的覆盖、环境变量 `CLAUDE_CONFIG_DIR`、`~/.claude`。从 Finder / Dock 启动的应用读不到 shell 里的环境变量，用了 `CLAUDE_CONFIG_DIR` 时在「设置 → 数据」里填写路径。

haa Worker 的对话从各后端自己的目录只读地读取，开发时可用环境变量换掉：

| 目录 | 环境变量 |
|---|---|
| agy：`~/.gemini/antigravity-cli` | `CODECK_AGY_ROOT` |
| codex：`~/.codex` | `CODECK_CODEX_ROOT` |
| pi：`~/.pi/agent` | `CODECK_PI_ROOT` |
| haa 的 Task 记录：`~/.haa` | `CODECK_HAA_HOME` |

## 写入与联网

应用从不写入、移动或删除上面这些目录里的文件（[ADR-0002](adr/0002-read-only.md)），自己的文件只放在：

| 内容 | 位置 |
|---|---|
| 索引（可随时重建）、价格表缓存、粘贴的图片 | `~/Library/Caches/dev.joy.codeck/` |
| 设置 | `~/Library/Application Support/dev.joy.codeck/` |
| ccrpc 日志（保留 14 天） | `~/Library/Logs/dev.joy.codeck/ccrpc/` |

应用自己发起的联网请求只有两种：下载 LiteLLM 的公开价格表，用来计算 Cost（[ADR-0005](adr/0005-fetch-litellm-prices.md)）；填了 Bark 的 Device Key 时，经 Bark 推送通知。打开「局域网访问」后才监听端口。

## 命令行

`codeck` 供 AI（如 Claude Code 经 Bash）查询本机的 Session，除 `new` 外全部只读。命令与输出格式见 [SKILL.md](../crates/codeck-cli/SKILL.md)。

```sh
cargo build --release -p codeck-cli
rm -f ~/.local/bin/codeck && cp target/release/codeck ~/.local/bin/codeck   # 先删再拷，原地覆盖时 macOS 会杀掉新进程
```

要装成 Claude Code 的 Skill，把 SKILL.md 复制到 `~/.claude/skills/codeck/`。

## 链接

`codeck://session/<sessionId>` 在 CoDeck 里打开这个 Session，`codeck new` 的输出里带着它。链接只打开，不新建、不发送任何东西（[ADR-0014](adr/0014-url-scheme-opens-only.md)）。
