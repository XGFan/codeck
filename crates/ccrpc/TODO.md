# TODO

## Agent SDK 超集能力（已落地，后续）

已落地：一等启动参数（`--model`/`--fallback-model`/`--permission-mode`/`--effort`/`--system-prompt*`/`--allowed-tools`/`--disallowed-tools`/`--tools`/`--add-dir`/`--mcp-config`/`--strict-mcp-config`/`--setting-sources`/`--agents`）、执行护栏（`--max-turns`/`--max-budget-usd`/`set_limits`/`turn_end.stop_reason`）、`answer_permission` 的 `updated_input`/`updated_permissions`、按需 Hook 转发（`--subscribe-hooks`/`subscribe_hooks`/`hook_event`/`answer_hook`）、JSONL 桥接自定义 MCP 工具（`ccrpc mcp-bridge`/`--mcp-bridge`/`--tool`/`register_tools`/`tool_call`/`answer_tool_call`）、结构化输出 JSON Schema 校验（`--json-schema`/`prompt.output_schema`/`turn_end.structured_output`）以及一次性命令 `ccrpc run` / `ccrpc query`（全部基于 ToH clay Pane，绝不使用 `claude -p`）。

- 后续：为 `ccrpc run`、MCP 桥接工具调用、结构化输出重试与 `subscribe_hooks` 补齐实机 / mock 模型端到端用例。

## 兼容升级与协议补全（已落地，后续）

- ccrpc 插件：PostToolUseFailure / PermissionDenied 结束请求、hook 已超时后回落按键，都没有端到端用例；Claude Code 升级后先重跑 probes.md 的 hooks 一节（hook 输入字段、阻塞时界面是否照常显示）
- 学到的布局只在本机：常见界面学到后用 `ccrpc layouts export .` 导出成内置布局，提交前检查其中的整屏文字
- 分析器只处理“等待作答的对话框”；输入框、模式行、后台任务面板仍是代码里的识别，Claude Code 改了这些界面要改 recognize.rs
- `stop_task` 停 Subagent 只按面板上的描述匹配，没有端到端用例（目前只测了后台 shell）
- 被 ccrpc 停掉的后台任务在主线忙时先记为 `stopped`，Claude Code 的结束通知要等当前工具结束才送达
- 全屏 TUI 下拍到的输入框、审批框、提问框、后台面板与默认 TUI 一致；计划审批只在默认 TUI 下实测

## MessageDisplay（`pending_text`，2026-12-02 落地，后续）

- 某条消息丢了一批（hook 超时被杀等）时，之后的批次一直攒在 `early` 里不发，到所在一轮结束才清：可给每条消息的 `early` 设上限，或等一会儿后跳过缺的那批。
- 不触发它的重画只实测了 `--resume` 时的历史与 Ctrl+O；调整窗口尺寸、`/rewind` 之后、全屏 TUI 下滚动没测。若会触发，旧消息会被当成新的 `pending_text` 发出，且每批都起一次 hook 进程。
- hook 是同步执行的：插件装在用户级，任何 claude 流式输出时每批（约 100ms）都起一次 `ccrpc hook`（不在 clay Pane 里立即退出，单次中位 4.1ms）；机器忙时的长尾没测。
- Code Mode 自主唤醒没有 UserPromptSubmit 的轮，目前靠带新 `prompt_id` 的主线 Stop / StopFailure 补报；仍需回放原始日志验证生产路径（修复前 271 份日志漏报 7 次）。如果在第一个可关联 hook 前中止，仍无法可靠识别；仅有 Stop 时不保证用量完整。
- 没有提示词的轮（任务通知唤起的等）里，MessageDisplay 的 `prompt_id` 与这一轮 `turn_end` 的是否一致没实测：`turn_end` 带了不同的 id 时，这一轮的正文要到 20 条上限或 Session 更换才移出。
- 扣住的场景经 ccrpc 没有端到端用例（mock 模型下 claude 不开 Code Mode），只有单测与实机记录；Claude Code 升级后重跑 probes.md 的 MessageDisplay 一条。

## GUI MVP 要的改动（只在本机用，不发布）

GUI 原是另起的 Tauri 应用 cc-gui，已并入 CoDeck 的 Connect 功能：对话内容来自 CoDeck 自己的索引，ccrpc 只提供状态与控制；CoDeck 每 Connect 一个 clay 里的 Claude Code 就连一个 `ccrpc attach`；TUI 同时在 Mac Client 里显示，认不出的界面在 TUI 里手动处理。

已做：`ls --json`（带标题）、`get_state` 的 `mode` / `model` / `context_tokens` 与 `session_info` 推送、共显、目录信任框作为 choice、`exit {close_pane, stop_tasks}`、`--log`、`progress` 事件、`get_messages` 的分页 / 增量缓存 / 后台线程 / `subagents`、`permission_request` 的 `options`、`choice` / `permission_request` 的 `layout_source`、`--log` 补足（版本、识别决策、整屏）、mock 端到端录 wire（`CCRPC_E2E_WIRE_DIR`）。

- 认不出的界面：v0 先经分析器归类，归不了的 GUI 只显示屏幕原文、在 TUI 里处理（不在 GUI 里按键）
- 斜杠命令、模型的候选列表

## 形态

- 常驻进程 + unix socket（一条连接管多个 Session，沿用同一套 JSONL 消息）；同一 Session 连多个 ccrpc（现在第二个 `attach` 报「已有 ccrpc 连着这个 Session」）。2026-11-05 评估后先不做：每个连接一个 ccrpc 时，一个 Session 约 15 MB，省资源不是理由；共享的收益只在多个调用方同看 / 同控一个 Session、同时连很多 Session 并快速切换（Session 列表的推送已由 `ls --json --watch` 做到）。代价是故障不再隔离、慢命令（`get_messages` 等最长 120 秒）互相拖住、升级要断开全部连接、脚本不能再直接管道驱动。真要做时依次考虑：只读的旁观连接（不占 hook socket、只收事件）；常驻路由 + 每个 Session 一个 ccrpc 工作进程（保留隔离与逐个升级）。
- 调用方 SDK（Rust、TypeScript / Python）与示例
- 分发：版本号、CHANGELOG、release 二进制

## 使用方（协议之上的子项目，各自单独设计）

- 主控 Claude Code 调度 Claude Code Worker（类 haa）：派 Task、取 Result、Ask / Approval 转给主控、插话、中止；事件以 monitor 推给主控；人可随时在 ToH 上接手
- ToH Client 的结构化操作：Session 状态（忙 / 闲 / 等审批）、审批卡片、发提示词、长任务完成推送（对应 ToH TODO 的「长任务完成通知推送」）
- 远程调用：经 ToH daemon 暴露，复用它的令牌、配对与 tailnet

## 机器忙时 mock e2e 偶发失败（2026-11-26 查过，作答与 Fork 已修）

复现：`cargo test -p ccrpc --test e2e mock_ -- --ignored --test-threads=6` 的同时在仓库根目录 `pnpm test:e2e --repeat-each=3`；失败用例的收发时间线看 cargo 打出的 stdout（或单条加 `--nocapture`）。

- 已修：**作答后状态不变**是 ccrpc 的问题，真实使用也会遇到。hook 放行后，提问框有一会儿会丢数字键与 `left` / `right`（见 probes.md），原先只靠固定睡 0.8s，键丢了也照样报 `request_end`，调用方的卡片没了、对话框还在等。现在每个键按下后等对话框变化，没变化时补一个 `down` 判断前一个键是不是被读到又丢了，确认丢了才重按；看到对话框离开才结束请求，超时请求留着。放行后不等直接按时这条路每次都会走到（`mock_model_ask_chat` 3/3 通过）。
- 已修：`fork` / `rewind` 按两次 `Esc` 后选择器没出现（满载下见过 2 次），现在 3 秒后仍是空闲的空输入框就再按，最多再按两次；选择器出现后的第一下 `↑` 没动同样再按一次。
- 已在用例里处理：启动时 ccrpc 报出的 `dialog(waiting_for: startup)`（进程文件出现前的 shell 回显，按 spec 会原地更新）不再当成错误；`ready` 时已经 idle 也算启动完；发 `prompt` / `exit` / `compact` 前先等 idle，按 `prompt_id` 认本轮的 `turn_end`。
- 和启动等待 0.5s / 1.5s 无关：两边交替对比，作答类全部成功。
- 已改：`start_session` 与 `settle_idle` 不再按时间推断，改为轮询 `get_state` 新增的 `input_ready`（输入框已画好）与 `settled`；测试配置写上 `hasSeenAutoDefaultNudge`，Opus 启动后不再晚弹 auto mode 提议（它曾挡住第一个 `prompt`）。
- 已改（用例里的固定等待，2026-11-26 盘点过）：`task_notification` 的后台任务改为等门控文件、确定在本轮回复期间结束；`follows_the_background_session` 的 `/model` 同时等 `choice` 或 `session_info`；`compact` 等屏幕上出现 Compacting 再中止；`sigterm_detaches` 用 `get_state` 往返代替 300ms；`add_dir` 等屏幕上出现命令输出；只是上限的期限放宽（`wait_screen` 5s→20s、`until_idle` 10s→20s、`mock_model.rs` 里 2–10s 的放到 15–25s）；`turn_end` 后紧接着发要求 idle 的命令的 8 处先等 idle。
- 还没做：
  - `follows_the_background_session`：空闲的整套里见过 1 次第一轮 `turn_end` 的 `usage` 全为 0（第二轮正常），像是 `turn_end` 先于 transcript 里带用量的条目被读到；单跑 5 次没复现。
  - `turn_end` 先于状态回到 idle，调用方紧接着发 `prompt` 会被拒（`not_idle`），机器忙时间隔更长；用例里已在命令前等 idle，按 spec 是调用方要等，要不要在 ccrpc 里给短宽限没定。
  - 负向等待（「N ms 内不发生」）与 `real.rs` 里的固定 sleep 没动。

## 待确认

- 按键间隔现在常是 50ms（忙时 spinner 也算屏幕有反应），端到端都过；换慢机器或更长菜单时留意

## 已知限制

- 登录过期时启动的 claude 一直没有进程文件，`/login` 成功后也没有，ccrpc 停在 `starting`，只能关掉重开（2.1.354，2026-12-22 真实使用 1 次，日志 `2026-12-22/m973ee478bf96-215039`；没登录过的沙箱里进程文件照常出现，没复现）
- `prompt` / `steer` 写入前照常清空输入框：人在 TUI 里写了没发的内容会被清掉（GUI 为主、TUI 里少写草稿，先不处理）
- 调成工作尺寸后不调回去：人在窄屏上看着时，那一端按 120×40 错排，直到它的 Client 抢回尺寸；已按过键的命令读不懂屏幕时只调尺寸、报错，要调用方再发一次
- 第一次查找 transcript 时偶发的文件系统错误会让已有 transcript 之后按实时读，重放历史 block
- 连续两次审批合并成同一段 waiting 的情形只做了逻辑处理（插件报来前一个的 PostToolUse 后重新认定），没有端到端用例
- 同时有几个后台 Subagent 在等审批、且工具输入里都没有可在审批框里比对的内容时，认不出屏幕上是哪个，改发 `dialog`
- Workflow Run 偶尔只读到 `journal.jsonl`：`workflow` 事件的 `name` 为 null、`phases` 为空直到结束（端到端偶发，`workflows/<runId>.json` 没被读到）
- 插件装在用户级：每次工具调用都会起一次 `ccrpc hook` 进程（不在 clay Pane 里立即退出），换了 ccrpc 可执行文件的位置要重新 `ccrpc plugin install`
- Subagent Run 文件变短（被替换）时从头重读，会重发其中的 block
- 原样重发的判定只认纯文字提示词：带图片的提示词重发也会报 `branch`；带图片的提示词也不参与 Branch 的分叉判定
- `get_messages` 的第一次要读完整个主文件（连接时就在后台开始），几十 MB 的 transcript 要等几秒
- 普通对话框等待（非审批）里连续出现两个菜单时，第二个 choice 会被吞掉（与 `dialog:` 公告的既有行为相同）
- 分析进行中（最长 60 秒）换成别的认不出的屏幕，仍显示原来那个 `analyzing: true` 的 `dialog`，要等分析结束才更新
- 审批类工具若以审批之外的 waitingFor 出现、又被学成标题不像审批的 choice，会盖住工具（未见过）
- 按数字键作答（编号审批框、choice、提问）时，若对话框恰在核对屏幕与按键之间被人关掉，数字会落到输入框；输入框为空且有反馈草稿卡片时，`2` 会把草稿发给 Anthropic（窗口很短，未见过）
- rewind：终端的回退列表按记录的条目类型决定列不列本地命令（2.1.329 实测：记成 `user` 条目的 `/model`、`/effort`、`!` 命令列，记成 `system` / `local_command` 条目的 `/context`、`/rename` 不列），ccrpc 照此排除；其余本地命令没有逐个实测
- rewind：文字相同的提示词靠选择器里的先后对应，再以确认页上的发送时间逐页核对；其中有插话（选择器是否列出未实测）时报 `ambiguous`，只能在终端里回退。在终端里直接回退过、还没发新提示词时，ccrpc 不知道终端的对话已变短，同样文字且发送时间落在同一档（如都是 2h ago）的提示词仍可能对应错

## 维护

- Claude Code 升级后按 [docs/adapt-claude.md](../../docs/adapt-claude.md) 适配；拍新布局用 `ccrpc debug screen`
