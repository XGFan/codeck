# ccrpc 现行的决定

写法同仓库根目录的 [docs/decisions.md](../../../docs/decisions.md)，编号各自独立。

## ADR-0001 与人共用 Pane，读不懂屏幕时才调尺寸

PTY 尺寸归人的 ToH 客户端。只有屏幕认不出时才调成 120×40，调完不还原，人一操作就会抢回去。

- 没选每次读写都调：Claude Code 会整屏重画，人那边画面会跳，对话框的内容也会随尺寸变。

## ADR-0002 AI 分析出的界面布局立即生效

等人确认就没法无人值守。模型可能理解错，所以按键前另有一道不依赖模型的结构检查，过不了就报 `unrecognized`，不按键。屏幕上的内容（可能含密钥）会发给分析用的模型服务。

## ADR-0003 受控 Session 必须装 ccrpc 插件，且不改变 Claude Code 的表现

只靠屏幕和 transcript 推断审批与轮次太脆弱。人在终端里看到的、能做的，要和没有插件时一样，所以只扣住阻塞时界面照常显示的 hook；后台 Subagent 的审批和 ExitPlanMode 仍按屏幕作答。hook 不向 stdout 写会进上下文的内容，也不用 `-p`；MCP 只在调用方启用时才加。

- 没选没有插件时退回读屏：两套并存，都要测。

## ADR-0004 轮次与 Cost 上限由 ccrpc 自己记账执行

`claude` 的 `--max-turns`、`--max-budget-usd` 只在 `-p` 下有效（见 ADR-0003）。

- 一个 `turn_end` 算一轮，通知引起的、中止的也算。轮次到上限拒绝新输入，`new` 提示词已到上限则中止；Cost 到上限一律中止。
- Cost 按 transcript 主线与 Subagent 用量估算（不含压缩、起标题），比实际偏低（多在 10% 内）；价格未知当作已到上限。
- 上限只在本 ccrpc 进程有效，重连需重设。同进程 `/clear` 不清零，`new --fork` 从 0 起；重连与 `--resume` 按当前 transcript 重算：`/clear`、转入后台之前的不算，Fork 复制来的会算进去。

## ADR-0005 Hook 转发默认关闭

没订阅时不增删事件、不轮询，hook 发完就走；插件缺省没有的事件，订阅了才经另一个 `--plugin-dir` 加载。

## ADR-0006 自定义工具走可选 MCP 桥接

不传 `--mcp-bridge` / `--tool` / `--tool-file` 就不启动。启用时与用户自己的 MCP 配置共存；桥接只在 `new` 出的这个进程里有效，断开时清空工具，重连后不能恢复。

## ADR-0007 结构化输出由 MCP 工具交，Stop 时没交就拦

`new --output-schema` 给模型一个内部工具 `structured_output`，校验后放进 `turn_end`。

- Schema 整个进程不变：Claude Code 首次请求时定下工具定义，之后改了到不了模型。根只能是对象，API 只收这种。
- 模型常常直接回答、不调工具，主线 `Stop` 时还没有合格结果就拦下提醒，每轮最多 2 次；到上限时不拦，调用方也拦 `Stop` 时先听它的。
- Subagent 也看得到这个工具，它交的不算。
- 结果在 `Stop` 放行时就归到那一轮：`turn_end` 发出前，下一轮可能已经在交。
