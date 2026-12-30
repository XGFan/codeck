# ccrpc 现行的决定

写法同仓库根目录的 [docs/decisions.md](../../../docs/decisions.md)，编号各自独立。

## ADR-0001 与人共用 Pane，读不懂屏幕时才调尺寸

PTY 尺寸归人的 ToH 客户端。只有屏幕认不出时才调成 120×40，调完不还原，人一操作就会抢回去。

- 没选每次读写都调：Claude Code 会整屏重画，人那边画面会跳，对话框的内容也会随尺寸变。

## ADR-0002 AI 分析出的界面布局立即生效

等人确认就没法无人值守。模型可能理解错，所以按键前另有一道不依赖模型的结构检查，过不了就报 `unrecognized`，不按键。屏幕上的内容（可能含密钥）会发给分析用的模型服务。

## ADR-0003 受控 Session 必须装 ccrpc 插件，始终驱动 clay Pane 里的交互式 Claude Code（永不用 `-p`），扩展能力按需开启

只靠屏幕和 transcript 推断审批与轮次太脆弱，因此仍然强制要求 ccrpc 插件，且**永远不使用 `claude -p` 模式**——所有 Session（包括无人值守与一次性任务）都在 ToH clay Pane 里驱动交互式 Claude Code（无人值守时用 `--hidden`），保留共显、人工随时接手、插话排队、Fork/Rewind 与后台任务追踪能力。

默认不开启可选 Agent SDK 扩展时，行为保持完全无侵入：只扣住阻塞时界面照常显示的 `PermissionRequest` hook（后台 Subagent 的审批和 `ExitPlanMode` 仍按屏幕作答），其余 hook 不阻塞、不向 stdout 写会进上下文的内容，不注入额外 MCP 或系统提示词，人在终端里看到的、能做的与没有插件时一致。

调用方显式启用可选扩展（hook 订阅转发、JSONL 桥接自定义工具 MCP、结构化输出 Schema）时，允许按 Session 粒度使用 hook stdout 上下文注入 / 输入改写与本地 MCP 桥接，以覆盖 Claude Agent SDK 的全部场景。

- 没选没有插件时退回读屏：两套并存，都要测。
- 没选在一次性任务里退回 `claude -p`：`-p` 脱离 clay Pane，失去人工接手、共显与交互式控制能力，且要维护两套协议适配。

## ADR-0004 一等启动参数与由 ccrpc 强制执行的轮次 / 预算护栏

将 Claude Agent SDK 常用的 Session 配置（系统提示词、工具白/黑名单、模型与回退模型、权限模式、思考等级、`--add-dir`、MCP 与配置源隔离、自定义子代理 `--agents`）提升为 `ccrpc new` / `ccrpc run` 的一等 CLI 参数，同时继续保留 `-- <claude 参数…>` 透传。

交互式 Claude Code 本身不像 `-p` 那样内置 `--max-turns` 与 `--max-budget-usd` 护栏，因此由 ccrpc 在轮次与费用账本里可靠执行：

- 每轮结束累加已完成轮次与估算费用，在 `turn_end` 报告 `stop_reason`（`end_turn` / `max_turns` / `max_budget_usd` / `aborted` / `error`）。
- 轮次进行中读到用量超出 `max_budget_usd` 时立即触发 `abort` 中止当前轮，避免失控工具循环。
- 达到上限后再发 `prompt` 返回 `guardrail_reached`，除非调用方通过 `set_limits` 调高上限。

## ADR-0005 按需订阅的 Hook 转发与上下文注入

调用方可通过 `--subscribe-hooks` 或 `subscribe_hooks` 命令订阅感兴趣的 Claude Code hook 事件（如 `PreToolUse`、`PostToolUse`、`PostToolUseFailure`、`UserPromptSubmit`、`Stop`、`SubagentStart`、`SubagentStop`、`Notification`）。

- 零开销默认：ccrpc 仅在存在订阅时写入 `<state>/s/<pid>.hooks`；未订阅时 `ccrpc hook` 直接发送即返，不等待回包，对热路径（如每 100ms 触发的 `MessageDisplay`）零额外往返。
- 订阅事件以 `hook_event` 推送到 JSONL，调用方用 `answer_hook` 回复放行/拒绝/阻断、改写工具输入（`updated_input`）或注入 `additional_context` / `system_message`；`answer_hook` 与只读命令一样在等待期间立即处理，避免与正在等待 `UserPromptSubmit` 的 `prompt` 命令死锁。
- `answer_permission` 同步支持 `updated_input` 与 `updated_permissions`，经挂起的 `PermissionRequest` hook 直接回传。

## ADR-0006 经本地 stdio MCP 桥接将自定义工具暴露给 JSONL 调用方

为在不使用 `-p` 的前提下实现类似 Claude Agent SDK 进程内自定义工具的能力，ccrpc 提供轻量级内部子命令 `ccrpc mcp-bridge --socket <path>`：

- 调用方通过 `--tool` / `--mcp-bridge`（或 `--json-schema`）启用时，ccrpc 绑定私有 Unix Socket 并生成临时 `--mcp-config` 交给交互式 `claude`，退出时自动清理。
- Claude Code 通过 stdio JSON-RPC 调用 `tools/list` / `tools/call`，桥接进程经 Unix Socket 转发到 ccrpc：`tools/list` 由共享工具表直接返回；`tools/call` 转为 JSONL 的 `tool_call` 事件，由调用方用 `answer_tool_call` 立即回传结果（同样在等待期间即时响应）。

## ADR-0007 一次性执行（`ccrpc run` / `query`）与无 `-p` 的结构化输出

`ccrpc run`（别名 `ccrpc query`）默认以 `--hidden` 启动交互式 clay Pane，等待就绪后发送提示词，按 `--output-format`（`json` / `stream-json` / `text`）输出，强制执行 `--max-turns` / `--max-budget-usd` / `--timeout`，结束后自动退出 Claude 并关闭 Pane（`--keep-pane` 可保留）。

结构化输出（`--json-schema` 或单条 `prompt` 的 `output_schema`）在不依赖 `-p` 的前提下采用双层校验：

1. 启动时指定 `--json-schema` 会自动在 ccrpc MCP 桥接上注册内置 `StructuredOutput` 工具并追加简短系统提示词；模型调用该工具时由 ccrpc 内部直接按 JSON Schema 校验，不合法时返回具体校验错误让模型当场自纠。
2. 轮次结束时，若未通过工具提交或仅在 `prompt` 上给了 `output_schema`，则尝试从 `last_text`（原始 JSON 或 ```` ```json ```` 代码块）提取并按同一 JSON Schema 校验，将解析结果写入 `turn_end.structured_output`（校验失败时写 `structured_output_error`）。
