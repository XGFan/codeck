# ccrpc

让 Host 本机的脚本用 JSONL 驱动跑在 ToH clay Pane 里的交互式 Claude Code：ccrpc 经 Holder 写 PTY，读 transcript / 进程文件 / 屏幕，并通过只含 hooks 的 ccrpc 插件得知审批、提问与轮次边界、代答审批与提问；插件不占上下文，也不改变 Claude Code 的表现。

## 前提

- macOS。
- Rust ≥ 1.91（edition 2024）。
- PATH 里有 `toh`（带 `toh ls --json` 与 Size 帧的版本，ToH ADR-0051），并已执行 `toh setup clay`。
- PATH 里有 `claude`。
- 装好 ccrpc 插件（见下）。

## 构建

```sh
cargo build --release
```

产物是 `target/release/ccrpc`。

## 快速上手

先装 ccrpc 插件（用户级；之后启动的 claude 生效，已在运行的要重启才加载）：

```sh
ccrpc plugin install      # 卸载：ccrpc plugin uninstall
```

插件只含 hooks，只在 clay Pane 里生效：SessionStart 时在状态目录（`CCRPC_STATE_DIR`，缺省 `~/.local/state/ccrpc`）报到，主线 AskUserQuestion 等作答期间留一份题目（供晚连的 ccrpc 识别当前屏幕上的题），其余事件交给连着的 ccrpc，未连接时什么也不做。hooks 调用安装时的 ccrpc 路径，换位置需重装。

在自己的项目目录里起一个受控 Session：

```sh
ccrpc new --cwd ~/proj
```

它经 `toh new` 在 clay 里启动 `claude`，随后进入 RPC 循环：stdin 每行一条命令，stdout 每行一条响应或事件，stderr 只写错误。stdin 关闭即断开，Session 不受影响。

一次性执行单条提示词并自动清理 Pane（同样走交互式 clay Pane，绝不用 `claude -p`；支持 `new` 的启动选项，但不接受 `--fork*`、`--subscribe-hooks`、`--mcp-bridge`、`--tool*`）：

```sh
ccrpc run --cwd ~/proj --hidden --auto-approve --trust-dir --timeout 120 --output-format text|json|stream-json "概括这个仓库"
```

`--auto-approve` 只批准工具权限（`permission_request`），不会自动通过目录信任框（需单独传 `--trust-dir`）；其余弹窗、提问或未识别界面均报 `needs_input` 并退出清理。提示词传 `-` 从 stdin 读取，拒绝 `!` 与单行斜杠命令（不产生 `turn_end`）；超时从创建 Pane 起算，启动失败、`SIGINT`/`SIGTERM` 均清理 Pane（清理失败则非零退出并带 `holder_id`）；若检测到人工接管共用 Pane，立即停止自动审批并保留 Pane（`--keep-pane` 可在正常结束时保留）。

接入已经在 clay Pane 里跑着的 Session：

```sh
ccrpc attach <Holder ID | sessionId>
```

没有加载插件的 Session（装插件前就在跑的 claude）不能 attach：重启 claude（如 `claude --resume <sessionId>`）后再连。一个 Session 同时只能连一个 ccrpc。

从某个 Session 的一条提示词之前 Fork 出新的 Session（`claude --resume <sessionId> --fork-session` 后回退到那条提示词之前，再改名），做完发 `fork` 事件，之后同 `new` 一样连着它；不带 `--fork-at` 是复制整段。`--fork-restore both` 会覆盖与原 Session 共用的文件，恢复前先以 `rewind` 请求问调用方，即使没读到警告也要确认。只有确认页明确说代码不变、没有警告且不提供一起恢复时，才直接只恢复对话：

```sh
ccrpc new --cwd ~/proj --fork <sessionId> --fork-at <提示词 uuid> --fork-title "标题 (Fork)"
```

在 Pane 里按 `←` 把对话转入后台（Claude Code 的 agents 页面）后，对话由后台的 claude 以新的 sessionId 接着跑，Pane 里的 claude 只转发它的界面：ccrpc 跟过去（发 `session_changed`，进行中的一轮在那边结束），`ls` 也报后台的 Session；Pane 停在 agents 列表时要写入的命令报 `unrecognized`，回到对话（Esc）后照常。配置目录的后台 daemon 若是由 clay 外的 claude 拉起的，后台 claude 不会向插件报到，转入后台的对话跟不过去（已知限制）。

受控 Session 与人共用 Pane：它同时显示在调用方的界面与 ToH Client 里，两边都能输入，PTY 尺寸归人的 Client，ccrpc 的屏幕跟着它走。屏幕在这个尺寸下读不懂（窄屏下对话框折行、审批框的选项读不全、矮屏里输入框被挤出屏幕）时，ccrpc 把 PTY 调成 120×40 再读，不调回去，人的 Client 下次抢尺寸就换回它的。ToH 升级前就开着的 Pane 不能连，要关掉重开。

列出本机 clay 里运行中的 Claude Code（Holder ID、sessionId、status、cwd、插件是否已报到，制表符分隔；`--json` 输出数组，另带 Pane 是否隐藏、claude pid、版本与会话标题；`--json --watch` 先打一行，之后变了再打一行，stdin 关闭即退出，由文件与进程事件唤醒）：

```sh
ccrpc ls [--json [--watch]]
ccrpc hide | show <Holder ID>   # 在 Mac 上隐藏 / 显示这个 Pane（toh hide / toh show）
```

`new` 的 PTY 初始尺寸是 120×40（`--size COLSxROWS` 可改）；`new --hidden` 开在隐藏窗口；`--log FILE` 记屏幕、hook、响应与按键（含提示词开头 60 个字）。常用 `claude` 参数、`--max-turns` / `--max-budget-usd`（[ADR-0004](docs/decisions.md)）、`--subscribe-hooks`（[ADR-0005](docs/decisions.md)）、`--mcp-bridge` / `--tool` / `--tool-file`（[ADR-0006](docs/decisions.md)）与 `--output-schema`（[ADR-0007](docs/decisions.md)）可直接写在 `new` 后（`ccrpc --help`），其余放 `--` 后透传；不接受 `-p` / `--print`。

检查依赖与配置（toh、claude 版本、目录、TUI、ccrpc 插件、布局库、分析器），每行 `ok` / `warn` / `fail`：

```sh
ccrpc doctor
```

认不出的对话框可交给分析器：设 `CCRPC_ANALYZER_API_KEY`，可选 `CCRPC_ANALYZER_BASE_URL`（缺省 `https://api.deepseek.com/anthropic`）、`CCRPC_ANALYZER_MODEL`（缺省 `deepseek-flash`）。学会的布局存进 `CCRPC_LAYOUT_DIR`（缺省 `~/.local/share/ccrpc/layouts`）并立即生效，`ccrpc layouts list | export <仓库目录>` 管理；分析会发整屏文字与挂起工具输入，记录存 `CCRPC_ANALYSIS_DIR`（留最近 200 条），`ccrpc analyzer records | test` 查看与验通。

Claude Code 配置目录缺省取 `CLAUDE_CONFIG_DIR`（再缺省为 `~/.claude`），可以在子命令前用 `--claude-config-dir DIR` 指定；`--toh-state-dir DIR`（或 `TOH_STATE_DIR`）只原样交给 `toh`。ccrpc 不读 ToH 状态目录里的文件：Holder 经 `toh ls --json` / `toh new --json` 得到，再按其中的 socket 连上。

一次交互。`>` 是调用方写入的一行，`<` 是 ccrpc 输出的一行。`context_window_size` 是 claude 2.1.345 起主线 hook 报告的容量；还没有 hook 报过、`/model` 或换 Session 之后是 `null`，不改变从 transcript 读取的已用量 `context_tokens`。

```
< {"type":"ready","protocol":6,"claude_version":"2.1.317","warnings":[],"state":"idle","waiting":null,"requests":[],"holder_id":"m9523c50cf1","session_id":"6f0e2b7c-4d31-4f6a-9c2e-08b1d5a7c340","cwd":"/Users/me/proj","size":[120,40],"mode":"manual","model":{"id":"claude-sonnet-4-5-20250929","name":"Sonnet 4.5"},"effort":null,"context_tokens":null,"context_window_size":null,"title":null,"queue":[],"tasks":[],"code_calls":[],"pending_texts":[],"feedback_draft":null}
> {"id":"1","type":"prompt","text":"给 src/util.rs 补一个单元测试"}
< {"type":"state","state":"busy","waiting":null}
< {"type":"turn_start","prompt_id":"5d0c…","trigger":"prompt"}
< {"type":"block","kind":"user","uuid":"2a1f…","index":0,"text":"给 src/util.rs 补一个单元测试"}
< {"type":"response","id":"1","command":"prompt","success":true,"data":{"uuid":"2a1f…","prompt_id":"5d0c…"}}
< {"type":"block","kind":"text","uuid":"7c03…","index":0,"text":"先看一下这个文件。"}
< {"type":"block","kind":"tool_use","uuid":"9d4e…","index":0,"id":"toolu_01Read","name":"Read","input":{"file_path":"/Users/me/proj/src/util.rs"}}
< {"type":"block","kind":"tool_result","uuid":"b512…","index":0,"tool_use_id":"toolu_01Read","content":"1  pub fn add(a: i32, b: i32) -> i32 {…","is_error":false}
< {"type":"block","kind":"tool_use","uuid":"c8a7…","index":0,"id":"toolu_02Edit","name":"Edit","input":{"file_path":"/Users/me/proj/src/util.rs","old_string":"…","new_string":"…"}}
< {"type":"state","state":"waiting","waiting":{"kind":"permission","waiting_for":"permission prompt"}}
< {"type":"permission_request","request_id":"toolu_02Edit","tool_use_id":"toolu_02Edit","tool_name":"Edit","input":{"file_path":"/Users/me/proj/src/util.rs","old_string":"…","new_string":"…"},"agent_id":null,"options":null,"layout_source":null,"from_code":false}
> {"id":"2","type":"answer_permission","request_id":"toolu_02Edit","decision":"allow"}
< {"type":"request_end","request_id":"toolu_02Edit"}
< {"type":"state","state":"busy","waiting":null}
< {"type":"response","id":"2","command":"answer_permission","success":true,"data":{"state":"busy"}}
< {"type":"block","kind":"tool_result","uuid":"e019…","index":0,"tool_use_id":"toolu_02Edit","content":"The file … has been updated.","is_error":false}
< {"type":"block","kind":"text","uuid":"f3b2…","index":0,"text":"已补上单元测试。"}
< {"type":"state","state":"idle","waiting":null}
< {"type":"turn_end","prompt_id":"5d0c…","trigger":"prompt","last_text":"已补上单元测试。","error":null,"aborted":false,"restored_text":null,"background_tasks":[],"duration_ms":8120,"usage":{…},"api_cost":0.012}
```

`prompt` 的响应在 transcript 里出现这条用户消息之后才回；命令执行期间事件照常发出，下一条命令等它返回。每个内容块在 transcript 里单独一行，各有自己的 `uuid`。

## 协议速览

每行一个 JSON 对象，`type` 区分种类。`id` 可选，字符串或数字，响应里原样带回。字段见 [docs/protocol.schema.json](docs/protocol.schema.json)。

命令（`data` 见 spec）：

| 命令 | 说明 |
|---|---|
| `prompt {text, images?, if_busy?, keep_draft?}` / `prompt {parts, if_busy?, keep_draft?}` | `idle` 时写提示词并回车，等 transcript 确认；带 `if_busy: "steer"` 时忙也不报错，执行时按当时的状态改作 `steer`（有请求在等作答时报 `not_idle`）；带 `keep_draft: true` 时发送前输入框里有未发送的内容就不按任何键，报 `has_draft`（`if_busy: "steer"` 走插话路径不受影响）；`images` 为图片文件路径或 `{"data": base64, "media_type"}`（ccrpc 存成文件），先粘贴路径；`parts` 为按顺序排列的 `{"text": …}` 与 `{"image": 路径}`，逐项粘贴，图片落在文字中间（不能与 `text`、`images` 同给）；以 `!` 开头的照终端在 shell 模式里运行；单行、以 `/名字` 开头的命令离开输入框后 2 秒内没有记录也没开一轮（`/cost`、`/status` 这类面板）时成功，`delivered_as` 为 `command` |
| `steer {text, images?}` / `steer {parts}` | `busy` 时写入，在本轮工具调用之间送达（可带图片，同 `prompt`）；立即执行的斜杠命令（`/goal`、插件的命令）`delivered_as` 为 `command` |
| `abort` | 发 `Esc`，等状态离开 `busy` / `waiting`；`queue` 不空时 claude 随即用它开下一轮，这一轮结束就返回（`state` 仍为 `busy`） |
| `edit_queue` | `busy` 且 `queue` 里有 `editable` 的项时，同终端里在空输入框按 `↑`：把 Claude Code 队列里人输入的内容取回、清空输入框，返回取回的各条，供编辑后重发 |
| `cancel_queue {queue_id}` | `busy` 时撤回 Claude Code 队列里的一条（须 `editable`）：取回全部、其余各条按原先后重新插话，返回被拿掉的那一项与重新入队的新 `queue_id` |
| `answer_permission {request_id, decision, message?, interrupt?, updated_input?, updated_permissions?}` | 作答审批（经插件；后台 Subagent 按屏幕键）；`allow` 可带 `updated_input` / `updated_permissions`（禁 `setMode`），`deny` 可带 `message` / `interrupt` |
| `answer_question {request_id, answers}` | 经插件作答 AskUserQuestion（选项、自由文本，多选题可两者一起；没答的题写 null，至少答一题）；带 `chat: true` 时是对话框的 Chat about this（先聊聊），已答的题一并带上，`question` 的 `chat` 为 false（claude 2.1.339 起）时报 `unsupported` |
| `slash {command}` | 输入 `/<command>` 后回车 |
| `rename {title}` | `/rename <title>`，等 transcript 记下新标题再返回 |
| `compact {instructions?}` | `/compact`，等压缩完成再返回压缩前后的上下文 token 数 |
| `set_model {model}` / `set_effort {level}` / `clear` | 分别等于对应的 slash 命令（`/model`、`/effort` 也会改新 Session 的默认；中途切换的确认以 `choice` 出现） |
| `send_keys {keys}` | 依次写命名按键、`{"text":…}` 或 `{"bytes":…}` |
| `get_state` | 立即返回完整快照：状态、挂起的请求（`requests`）、队列、后台任务、模型与上下文、输入框是否已画好（`input_ready`）、是否已不会再自己接着跑（`settled`）等（`ready` 带同样的字段） |
| `get_messages {since?, before?, limit?, subagents?}` | 返回 Main Line 上的内容块与游标，可从最新往回分页、可带 Subagent Run 的块（后台线程增量读取） |
| `get_screen` | 立即返回屏幕文本与光标 |
| `get_tool_result {tool_use_id}` | 立即返回工具结果全文（落盘过的读文件） |
| `get_image {uuid, index?}` | 立即返回带图提示词里的一张图片（base64） |
| `answer_choice {request_id, option_id}` | 按选项 id（`choice` 的 `options[].id`）作答 `choice`；id 不在选项里报 `bad_request` |
| `rewind {uuid}` | 在终端的 Rewind 选择器里找到 Main Line 上的这条提示词（或斜杠命令、`!` 命令），停在确认页，返回它写明的代码变化与可选的恢复项 |
| `answer_rewind {request_id, option \| cancel}` | 作答确认页：`both`（代码与对话）/ `conversation` / `code`，或取消；恢复了对话时返回放回输入框的提示词 |
| `set_mode {mode}` | 切权限模式：`manual` / `accept_edits` / `plan` / `auto` |
| `get_tasks` / `stop_task {task_id}` | 列出 / 停止后台 Subagent、shell、Monitor、Workflow Run；一轮结束、等消息的 Teammate 带 `idle: true`；列表变化时发 `tasks` 事件 |
| `dismiss_feedback_draft` | 关掉模型起草的反馈卡片（终端里的 `0`）；发送只能在终端里做 |
| `set_limits {max_turns?, max_budget_usd?}` | 设 / 清（`null`）轮次与 Cost 上限，返回上限与累计用量；到上限后发提示词、斜杠命令、压缩都报 `guardrail_reached` |
| `subscribe_hooks {events?}` | 设 / 清（`[]`）/ 查 opt-in hook 订阅（`{event, blocking?, matcher?}`）；默认关闭、零开销 |
| `answer_hook {request_id, decision?, reason?, updated_input?, additional_context?, continue?, stop_reason?, system_message?}` | 回复挂起的阻塞式 `hook_event`（不排队）；`UserPromptSubmit` 30 秒、其余 10 分钟没答，claude 放行继续 |
| `register_tools {tools}` / `unregister_tools {names}` / `set_tools {tools?}` | 启用 `--mcp-bridge` / `--tool` 时增删、替换或查自定义工具，变更发 `list_changed`；首次请求后改定义或删除要到 `/clear` 才生效 |
| `answer_tool_call {request_id, text \| content, is_error?}` | 回复挂起的 `tool_call_request`（不排队）；10 分钟没答会超时 |
| `exit {close_pane?, stop_tasks?}` | 退出 claude；`close_pane` 时连 Pane 一起结束；还有后台任务时只在带 `stop_tasks` 时停掉它们退出，否则报 `tasks_running` |

事件（没有 `id`）：

| 事件 | 说明 |
|---|---|
| `ready` | 连接后的第一条：`protocol`（6）、claude 版本、警告，加 `get_state` 的全部字段（完整快照） |
| `started` | `ready` 时还没有 sessionId（`new`、attach 到还停在启动界面的 claude）的，之后得知时发一次，带 `session_id`、`cwd` |
| `start_failed` | `new`（不带 `--fork`）的 claude 没能启动（`--resume` 找不到 Session、目录信任框答了否或按了 Esc、`command not found` 等），带 `code`（`untrusted` / `exited` / `no_claude`）与 `message`；ccrpc 随后结束这个 Pane，以退出码 1 结束 |
| `fatal` | `attach` / `new` 自己没法继续（参数不对、找不到目标、插件未启用……），带 `message`；stdout 的最后一行，退出码 1，同样的文字写到 stderr |
| `state` | 状态变化，`waiting` 时带子类与 `waitingFor` |
| `block` | 一个新内容块（落盘的大工具结果带 `persisted`，Workflow Run 里的带 `run_id`） |
| `turn_start` | 一轮开始：`prompt_id`、`trigger`；每个 `turn_end` 之前恰好一个（连接时已在进行的一轮没有） |
| `turn_end` | 一轮（一条提示词）结束：`prompt_id`、`trigger`、`last_text`、`error`、`aborted`、`restored_text`、`restored_uuid`、`background_tasks`、`duration_ms`、`usage`、`api_cost`，触及上限时带 `stop_reason`，启用 `--output-schema` 时带 `structured_output` 或 `structured_output_error` |
| `settled` | 一轮结束后不会再自己接着跑（idle 满 1 秒、没有进行中的轮、两个队列都空）时发一次，带仍在运行的后台任务 |
| `permission_request` | 挂起的审批，`request_id` 与 `tool_use_id` 都是工具调用的 id，后台 Subagent 的带 `agent_id`；`options` 为审批框上的选项 `{id, label, meaning}`（`id` 是对话框上的编号；含“总是允许”的全文），`layout_source` 说明是内置识别还是分析器学来的；computer use 的授权框（无编号菜单，按方向键作答）也作为审批发出 |
| `question` | 挂起的 AskUserQuestion（`request_id`、`tool_use_id`；`chat`：能否 Chat about this） |
| `rewind` | 回退的确认页：`code`（`{restores, delta, target}`，认不出为 null）、`code_text`（确认页原句）、`warning`、`options`；`rewind` 命令的响应带同一个对象 |
| `btw` | `/btw` 面板的问题与答案（面板关了以 `request_end` 结束，`close_btw` 可关闭） |
| `request_end` | 报过的请求（`permission_request`、`question`、`choice`、`rewind`、`dialog`、`unrecognized`、`btw`、阻塞式 `hook_event`、`tool_call_request`）结束了，按 `request_id` 删除 |
| `hook_event` | 已订阅的 hook 事件：`event`、`blocking`、`request_id`（非阻塞为 null）、`input` |
| `tool_call_request` / `tool_call_cancelled` | 自定义工具调用请求（`request_id`、`tool_name`、`arguments`）/ 取消通知（`request_id`、`reason`） |
| `dialog` | 其余对话框与启动界面（带 `request_id`）；认不出的交给分析器期间立即报出、带 `analyzing: true`，结束时按 `request_id` 原地更新或 `request_end` |
| `unrecognized` | 屏幕认不出，此时不按任何键（带 `request_id`） |
| `bash_output` | `!` 命令跑完后的输出（stdout、stderr），带它那条记录的 uuid |
| `queue` | Claude Code 的输入队列变了：`items` 每项 `{id, kind, from, text, editable, images}`（`id` 是 ccrpc 入队时给的，`steer` / `prompt` 的响应在 `queued` 时带同一个 `queue_id`；`images` 是经 ccrpc 发出的图片路径，不知道时为 null；`typed` 人输入的与插话；`session` 别的 Session 发来的；`agent` 本 Session 的 Subagent / Teammate 发来的；claude 入队时没记正文的项不列出，经 ccrpc 发出的除外） |
| `tasks` | 后台任务的列表变了，整份（含状态、`idle`） |
| `branch` | Main Line 换到了另一个 Branch，`at_uuid` 之后已发的 block 作废 |
| `workflow` | Workflow Run 的整份状态（阶段、各 agent） |
| `choice` | 等待在一个非审批、非提问的菜单（如计划审批、启动时的目录信任框（启动目录的、`--add-dir` 目录的）、`/add-dir` 的确认框（2.1.326 起没进过的目录先问是否信任、再问是否加入，先后两个 `choice`），以及工具自己画的无编号菜单），用 `answer_choice` 作答；`layout_source` 区分内置布局与分析器学来的；`detail` 是菜单上方带数字的说明原文（恢复旧 Session 时的 tokens 与额度占比），没有则为 null |
| `layout_learned` / `analysis_failed` | 分析器学到新布局 / 没给出可用的布局 |
| `session_info` | 权限模式、模型（`{id, name}`，`name` 是显示名）、思考等级、上下文用量（`context_tokens`）、容量（`context_window_size`）、标题变了 |
| `progress` | busy 时屏幕上的进度行（动词、用时、token 数） |
| `feedback_draft` | 模型起草了产品反馈（输入框上方的卡片）出现 / 消失，带 SendFeedback 的标题与全文 |
| `code_call` / `code_call_end` | Code Mode 下主线的代码（`REPL`）发起 / 结束了一次工具调用：transcript 要等代码的结果送达才有这些调用，此前由插件的 hook 报来 |
| `pending_text` | 主线正文在终端上又显示出一段（插件的 MessageDisplay）：transcript 要等整条消息结束（Code Mode 里还要等代码调用返回）才有它；一条消息是一次 API 回复的正文（可以是夹着工具调用的几个 text block），带所在一轮的 `prompt_id` |
| `compaction_start` / `compaction_end` | 开始压缩对话（含自动压缩）/ 压缩完成（带压缩前后的上下文 token 数） |
| `fork` | `new --fork` 做完（成功带新 Session 的 `session_id`，失败带 `error`） |
| `session_changed` / `session_exit` | 换了 Session（带 `previous`，一定非 null）/ Session 结束（二者发出时，所有请求都算结束，不逐个发 `request_end`；`session_exit` 之后 ccrpc 把已读到的命令答完、自己以退出码 0 退出） |

响应两种：

```
{"type":"response","id":"2","command":"answer_permission","success":true,"data":{"state":"idle"}}
{"type":"response","id":"3","command":"abort","success":false,"error":{"code":"not_busy","message":"当前状态为 idle"}}
```

## 边界

- 必须装 ccrpc 插件：只含 hooks，只在 clay Pane 里生效，不占上下文，不改变 Claude Code 表现。默认不加 MCP、不用 `-p`；自定义工具与结构化输出要显式启用（ADR-0006、0007）。
- 写只经 Holder 的 PTY 与插件的审批回复；读用 transcript、进程文件、屏幕与插件报来的事件；Claude Code 配置目录下的文件只读（插件由 `claude plugin` 命令安装），ToH 状态目录里的文件不读，只用 `toh` 命令与 Holder socket。
- 只服务本机 clay 里的 Session，调用方也只在 Host 本机；与人共用 Pane，读不懂屏幕时才调尺寸。
- 命令按到达顺序逐条执行；排队只有 Claude Code 自己的队列（`queue`）。例外：命令等待期间，不写入、不等待的命令（`get_state`、`get_screen`、`get_messages` 等）立即作答（`get_messages` 读好再回，后面的命令不等它），`abort` 在那条命令按完最后一个键后立即执行；它们只可能先于正在执行的那条，绝不先于更早收到的命令（见 spec 5 节）。
- 屏幕识别只认布局库里的布局：实测的内置布局（Claude Code 2.1.316 到 2.1.358，默认与全屏 TUI），或分析器分析得出的布局；认不出、分析不出就发 `unrecognized` 或 `dialog`，不猜、不按键。

## 测试

```sh
cargo test
```

单测回放 `tests/fixtures/` 里录制的 transcript 与屏幕文本。

端到端会启动真实 Claude Code，消耗模型额度，并使用隔离的 `TOH_STATE_DIR`、`CLAUDE_CONFIG_DIR` 与 `CCRPC_STATE_DIR`；ccrpc 插件为本次构建生成，经 `claude --plugin-dir` 加载，不安装：

```sh
CCRPC_E2E_API_KEY=… cargo test --test e2e -- --ignored --nocapture --test-threads=1
```

`mock_model_turns`、`mock_model_session`、`mock_model_tools`、`mock_model_custom_tool_*` 等测试自带本地 mock 模型（不消耗额度），覆盖轮次、队列、权限改写、hook 拦截、MCP 自定义工具与共用 Pane。设 `CCRPC_E2E_WIRE_DIR=目录` 可录成 jsonl fixture。

可选变量：`CCRPC_E2E_TUI=fullscreen`（用全屏 TUI 跑）、`CCRPC_E2E_BASE_URL`、`CCRPC_E2E_MODEL`、`CCRPC_E2E_TOH`（用哪个 `toh`；缺省用仓库同级目录的 `toh/target/debug/toh`，没有则用 PATH 里的）。

协议消息的 JSON Schema 在 [docs/protocol.schema.json](docs/protocol.schema.json)，待办在 [TODO.md](TODO.md)。
