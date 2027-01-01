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

- 一个 `turn_end` 算一轮，后台任务通知引起的、中止的也算。轮次到上限只拒绝新输入，不中止已排队或通知引起的轮；`new` 参数里的提示词拦不住，已到上限就中止它那一轮；Cost 到上限则一律中止。
- Cost 按 transcript 里主线与 Subagent 的用量估算，不含压缩、起标题等不写进去的请求，比 Claude Code 自己的总数低（实测多在 10% 以内）。价格未知当作已到上限，不当作 0。
- 上限只在这个 ccrpc 进程里，重连后要重设。同一进程里 `/clear` 不清零，`new --fork` 从 0 起；重连与 `--resume` 只按当前 transcript 重算：`/clear`、转入后台之前的不算，Fork 复制来的会算进去。

## ADR-0005 权限改写与可选 Hook 转发默认零开销

`answer_permission` 支持在 `allow` 时透传 `updated_input` / `updated_permissions`（拒绝 `setMode`，格式非法直接报 `bad_request` 且保留挂起请求），在 `deny` 时可选 `interrupt`。

- Hook 转发默认关闭：未订阅时默认插件不增删事件、不轮询文件，hook 连接发完载荷即收 EOF 返回。
- 通过 `new --subscribe-hooks` 或 `subscribe_hooks` 按需订阅；不在默认 13 个事件里的（如 `Notification`、`SessionEnd`）只在 `new` 传了 `--subscribe-hooks` 时生成最小伴随插件经 `--plugin-dir` 加载。
- 阻塞式 `UserPromptSubmit` / `Stop` 先等 `answer_hook` 回复再推进轮次跟踪（防止过早 `turn_end`）；`answer_hook` 绕过排队立即执行，避免死锁。

