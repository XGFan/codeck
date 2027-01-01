# ccrpc 现行的决定

写法同仓库根目录的 [docs/decisions.md](../../../docs/decisions.md)，编号各自独立。

## ADR-0001 与人共用 Pane，读不懂屏幕时才调尺寸

PTY 尺寸归人的 ToH 客户端。只有屏幕认不出时才调成 120×40，调完不还原，人一操作就会抢回去。

- 没选每次读写都调：Claude Code 会整屏重画，人那边画面会跳，对话框的内容也会随尺寸变。

## ADR-0002 AI 分析出的界面布局立即生效

等人确认就没法无人值守。模型可能理解错，所以按键前另有一道不依赖模型的结构检查，过不了就报 `unrecognized`，不按键。屏幕上的内容（可能含密钥）会发给分析用的模型服务。

## ADR-0003 受控 Session 必须装 ccrpc 插件，且不改变 Claude Code 的表现

只靠屏幕和 transcript 推断审批与轮次太脆弱。人在终端里看到的、能做的，要和没有插件时一样，所以只扣住阻塞时界面照常显示的 hook；后台 Subagent 的审批和 ExitPlanMode 仍按屏幕作答。hook 不向 stdout 写会进上下文的内容，也不用 `-p` 或 MCP。

- 没选没有插件时退回读屏：两套并存，都要测。

## ADR-0004 轮次与 Cost 上限由 ccrpc 自己记账执行

`claude` 的 `--max-turns`、`--max-budget-usd` 只在 `-p` 下有效（见 ADR-0003）。

- 一个 `turn_end` 算一轮，通知引起的、中止的也算。轮次到上限拒绝新输入，`new` 提示词已到上限则中止；Cost 到上限一律中止。
- Cost 按 transcript 主线与 Subagent 用量估算（不含压缩、起标题），比实际偏低（多在 10% 内）；价格未知当作已到上限。
- 上限只在本 ccrpc 进程有效，重连需重设。同进程 `/clear` 不清零，`new --fork` 从 0 起；重连与 `--resume` 按当前 transcript 重算：`/clear`、转入后台之前的不算，Fork 复制来的会算进去。

## ADR-0005 权限改写与可选 Hook 转发默认零开销

`answer_permission` `allow` 透传 `updated_input` / `updated_permissions`（禁 `setMode`，非法报 `bad_request` 并保留请求），`deny` 可带 `interrupt`。

- Hook 默认关闭：未订阅不增删事件、不轮询，发完即 EOF；`new --subscribe-hooks` / `subscribe_hooks` 订阅，非默认 13 个事件经最小 `--plugin-dir` 加载。
- 阻塞式 `UserPromptSubmit` / `Stop` 等 `answer_hook` 回复再推进轮次；`answer_hook` 绕过排队。

## ADR-0006 自定义工具走可选 MCP 桥接

默认零开销：未传 `--mcp-bridge` / `--tool` / `--tool-file` 时不启桥接、不传 `--mcp-config`。

- `ccrpc new` 建私有 socket 与临时 `--mcp-config` 指向 `ccrpc mcp-bridge`，与用户 `--mcp-config` / `--strict-mcp-config` 共存；桥接只在 `new` 出的该 ccrpc 进程有效，断开清空工具并发 `list_changed`，重连后不能恢复。
- 非阻塞 stdio 并发处理 `tools/call`、`ping`、`notifications/cancelled`，变更发 `list_changed`；`answer_tool_call` 绕过排队，10 分钟未答超时。


