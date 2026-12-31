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

## ADR-0004 轮次与 Cost 上限由 ccrpc 独立账本执行

`--max-turns`、`--max-budget-usd` 与 `set_limits` 不透传给 `claude`（`claude` 只在 `-p` 下支持，违反 ADR-0003），而由 `session/guardrails.rs` 的独立账本在 ccrpc 侧跟踪并执行。

- **一轮的定义**：主线完成的一轮（实时为 `turn_end`，历史 transcript 为 `system/turn_duration`）。一条提示词内的多次工具调用与多轮 API 往返合算一轮；不开启轮次的本地命令（`/status`、`/cost`、`/btw`）不计轮次。
- **Cost 核算**：独立接收所有 `TxEvent::Usage`（主线与 Subagent，含主线结束后才落盘的后台 Subagent 用量，按 message id 去重）。启用 `max_budget_usd` 时，遇到未知价格的模型且有非零 token，不按 `0` 静默放行，而是标记价格未知并立即中止/拒绝（`guardrail_reached` / `budget_unknown_pricing`）。
- **执行时机**：`prompt` 在等上一轮结束后再检查；`steer` 同样受检（正在跑的一轮若将用满 `max_turns` 则拒绝插话）。轮次中途超预算时复用 `abort` 逻辑（先关 `/btw`、被面板吞掉 Esc 时重试），确认离开 `busy`/`waiting` 后才记为已中止。
- **重连与恢复**：`attach`、`--resume` 首次读入已有 transcript 时从历史回填已用轮次与 Cost；`--fork` 跳过复制自原 Session 的条目，从 0 约束新分支；`/clear` 与转入后台保持累计账本不归零。

