# ccrpc 现行的决定

写法同根目录 [docs/decisions.md](../../../docs/decisions.md)，编号独立。

## ADR-0001 共用 Pane，读不懂屏才调尺寸

PTY 尺寸归人的 ToH 客户端；仅屏认不出时调 120×40 不还原，人操作后抢回。避免重画跳动和对话框随尺寸变。

## ADR-0002 AI 布局立即生效

按键前另有非模型结构检查，不过报 `unrecognized` 不按键。屏上内容（可能含密钥）会发给分析模型。

## ADR-0003 必须装插件且不改变表现

只靠读屏和 transcript 推断审批/轮次太脆弱。人看到的要与无插件一致：只扣阻塞时界面照常显示的 hook；后台 Subagent 审批和 ExitPlanMode 仍按屏答。hook 不写进上下文的 stdout，不用 `-p` 或默认 MCP，不做无插件回退。

## ADR-0004 轮次与 Cost 上限由 ccrpc 记账

`claude` 的 `--max-turns`、`--max-budget-usd` 只在 `-p` 下有效（ADR-0003）。

- 每个 `turn_end` 算一轮（含通知与中止）。轮次到限拒新输入，`new` 首轮已到限则中止；Cost 到限一律中止。
- Cost 按 transcript 主线与 Subagent 估算（不含压缩、起标题），偏低多在 10% 内；未知定价视作到限。
- 仅本进程有效，重连须重设。`/clear` 不清零，`new --fork` 从 0 起；重连与 `--resume` 按当前 transcript 重算（`/clear`、转后台前不算，Fork 复制的算入）。

## ADR-0005 权限改写与可选 Hook 默认零开销

`answer_permission` `allow` 透传 `updated_input` / `updated_permissions`（禁 `setMode`，非法报 `bad_request` 并保留请求），`deny` 可带 `interrupt`。

- Hook 默认关：未订阅不增删事件、不轮询，发完即 EOF；`--subscribe-hooks` / `subscribe_hooks` 订阅，非默认 13 事件经最小 `--plugin-dir` 加载。
- 阻塞式 `UserPromptSubmit` / `Stop` 等 `answer_hook`（绕过排队）再推进轮次。

## ADR-0006 自定义工具走可选 MCP 桥接

默认零开销：未传 `--mcp-bridge` / `--tool` / `--tool-file` 不启桥接、不传 `--mcp-config`。

- `ccrpc new` 建私有 socket 与临时 `--mcp-config` 指向 `ccrpc mcp-bridge`，与用户 `--mcp-config` / `--strict-mcp-config` 共存；仅本进程有效，断开清工具并发 `list_changed`，重连不恢复。
- 非阻塞 stdio 并发处理 `tools/call`、`ping`、`notifications/cancelled`，变更发 `list_changed`；`answer_tool_call` 绕过排队，10 分钟超时。

## ADR-0007 结构化输出走隔离的内部 MCP 工具与 `jsonschema`

默认零开销：未传 `--output-schema` / `--json-schema` 不启桥接、不改参数；绝不用 `-p`（ADR-0003）。

- 复用可选 MCP 桥接注册保留内部工具 `structured_output`，与用户工具隔离（不入 `tools`、不发 `tool_call_request`）；`jsonschema` 校验（禁外部 `$ref`），失败回 `isError` 供轮内自纠，`turn_end` 附 `structured_output` 或 `structured_output_error`。
- `prompt` 先验状态与护栏再切本轮 schema，被拒（如 `not_idle`）时原轮 schema 与上次结果不变。
