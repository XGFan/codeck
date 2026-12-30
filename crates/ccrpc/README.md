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

插件只含 hooks，只在 clay Pane 里生效：SessionStart 时在 ccrpc 的状态目录（`CCRPC_STATE_DIR`，缺省 `~/.local/state/ccrpc`）报到，主线的每次 AskUserQuestion 等着作答期间在那里留一份题目（Code Mode 里从代码发起的提问要等代码结束才写进 transcript，提问弹出后才 attach 的 ccrpc 从这里得知，并且只认屏幕上正显示着的那一道），其余事件交给连着这个 Session 的 ccrpc，没有 ccrpc 连着时什么也不做。hooks 调用的是安装时那个 ccrpc 可执行文件，换了位置要重新 install。

在自己的项目目录里起一个受控 Session：

```sh
ccrpc new --cwd ~/proj
```

它经 `toh new` 在 clay 里启动 `claude`，随后进入 RPC 循环：stdin 每行一条命令，stdout 每行一条响应或事件，stderr 只写错误。stdin 关闭即断开，Session 不受影响。

`ccrpc new` 同时提供覆盖 Claude Agent SDK 常用配置的一等启动参数（全部映射到交互式 `claude` 启动参数或 ccrpc 侧护栏，绝不使用 `claude -p`）：`--model`、`--fallback-model`、`--permission-mode`、`--effort`、`--system-prompt`、`--append-system-prompt`、`--system-prompt-file`、`--append-system-prompt-file`、`--allowed-tools`、`--disallowed-tools`、`--tools`、`--add-dir`、`--mcp-config`、`--strict-mcp-config`、`--setting-sources`、`--agents JSON|@FILE`、`--max-turns N`、`--max-budget-usd USD`、`--subscribe-hooks EVENTS`、`--mcp-bridge`、`--tool JSON|@FILE`、`--json-schema JSON|@FILE`。

一次性非交互查询（自动在隐藏的 clay Pane 中运行交互式 Claude Code，结束后清理关闭，支持 `--output-format json|stream-json|text`、`--auto-approve`、`--timeout SECS`、`--json-schema`、`--keep-pane`、`--visible`、`--prompt-file FILE` 或 `-` 从 stdin 读入）：

```sh
ccrpc run --cwd ~/proj --auto-approve --max-turns 5 "总结这个仓库的架构"
ccrpc query --cwd ~/proj --json-schema '{"type":"object","properties":{"summary":{"type":"string"}},"required":["summary"]}' "输出 JSON 摘要"
```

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

`new` 的 PTY 初始尺寸是 120×40（`--size COLSxROWS` 可改）；`new --hidden` 把 Pane 开在 ToH Mac Client 的隐藏窗口里（iOS 与 web 照常列出），没人显示它，尺寸就一直是这个；`--log FILE` 把版本、状态判定、识别决策与当时的整屏、hook 事件、响应与按键记进文件，排查用（粘贴的提示词会记下开头 60 个字）。

检查依赖与配置（toh、claude 版本、目录、TUI、ccrpc 插件、布局库、分析器），每行 `ok` / `warn` / `fail`：

```sh
ccrpc doctor
```

认不出的对话框可以交给分析器：设置 `CCRPC_ANALYZER_API_KEY`（Messages 兼容接口的 key），可选 `CCRPC_ANALYZER_BASE_URL`（缺省 `https://api.deepseek.com/anthropic`）、`CCRPC_ANALYZER_MODEL`（缺省 `deepseek-flash`）。分析得出的布局存进本机布局库（`CCRPC_LAYOUT_DIR`，缺省 `~/.local/share/ccrpc/layouts`）并立即使用；`ccrpc layouts list` 列出，`ccrpc layouts export <仓库目录>` 导出成内置布局。分析器会收到整屏文字与挂起工具的输入。每次分析（学会的与失败的）都在本机留一条记录（`CCRPC_ANALYSIS_DIR`，缺省 `~/.local/share/ccrpc/analyses`，只留最近 200 条）：当时的屏幕、送出的挂起工具输入、模型的回复与结果；`ccrpc analyzer records` 列出。`ccrpc analyzer test` 让分析器识别一个内置对话框，检验 key、接口与模型能不能用（成功时输出模型与用时，不存布局）。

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
| `prompt {text, images?, if_busy?, keep_draft?, output_schema?}` / `prompt {parts, if_busy?, keep_draft?, output_schema?}` | `idle` 时写提示词并回车，等 transcript 确认；带 `if_busy: "steer"` 时忙也不报错，执行时按当时的状态改作 `steer`（有请求在等作答时报 `not_idle`）；带 `keep_draft: true` 时发送前输入框里有未发送的内容就不按任何键，报 `has_draft`（`if_busy: "steer"` 走插话路径不受影响）；带 `output_schema` 时按该 JSON Schema 校验本轮结构化输出（ADR-0007）；`images` 为图片文件路径或 `{"data": base64, "media_type"}`（ccrpc 存成文件），先粘贴路径；`parts` 为按顺序排列的 `{"text": …}` 与 `{"image": 路径}`，逐项粘贴，图片落在文字中间（不能与 `text`、`images` 同给）；以 `!` 开头的照终端在 shell 模式里运行；单行、以 `/名字` 开头的命令离开输入框后 2 秒内没有记录也没开一轮（`/cost`、`/status` 这类面板）时成功，`delivered_as` 为 `command` |
| `steer {text, images?}` / `steer {parts}` | `busy` 时写入，在本轮工具调用之间送达（可带图片，同 `prompt`）；立即执行的斜杠命令（`/goal`、插件的命令）`delivered_as` 为 `command` |
| `abort` | 发 `Esc`，等状态离开 `busy` / `waiting`；`queue` 不空时 claude 随即用它开下一轮，这一轮结束就返回（`state` 仍为 `busy`） |
| `edit_queue` | `busy` 且 `queue` 里有 `editable` 的项时，同终端里在空输入框按 `↑`：把 Claude Code 队列里人输入的内容取回、清空输入框，返回取回的各条，供编辑后重发 |
| `cancel_queue {queue_id}` | `busy` 时撤回 Claude Code 队列里的一条（须 `editable`）：取回全部、其余各条按原先后重新插话，返回被拿掉的那一项与重新入队的新 `queue_id` |
| `answer_permission {request_id, decision, message?, updated_input?, updated_permissions?}` | 作答审批（经插件；后台 Subagent 的审批按屏幕选项键），`message` 只能配 `deny`，作为反馈交给模型；`allow` 经插件作答时支持程序化改写工具输入（`updated_input`）与附加权限规则更新（`updated_permissions`） |
| `subscribe_hooks {events}` / `answer_hook {request_id, action?, reason?, updated_input?, additional_context?, system_message?, continue?}` | 按需订阅与作答 Claude Code 生命周期 Hook（ADR-0005，未订阅时零开销；支持在其他命令等待期间立即作答） |
| `register_tools {tools}` / `answer_tool_call {request_id, content, is_error?}` | 动态更新 MCP 工具桥接暴露的自定义工具并作答 `tool_call` 事件（需启动时开启 `--mcp-bridge` 或 `--tool`，ADR-0006；支持在等待期间立即作答） |
| `answer_question {request_id, answers}` | 经插件作答 AskUserQuestion（选项、自由文本，多选题可两者一起；没答的题写 null，至少答一题）；带 `chat: true` 时是对话框的 Chat about this（先聊聊），已答的题一并带上，`question` 的 `chat` 为 false（claude 2.1.339 起）时报 `unsupported` |
| `slash {command}` | 输入 `/<command>` 后回车 |
| `rename {title}` | `/rename <title>`，等 transcript 记下新标题再返回 |
| `compact {instructions?}` | `/compact`，等压缩完成再返回压缩前后的上下文 token 数 |
| `set_model {model}` / `set_effort {level}` / `set_limits {max_turns?, max_budget_usd?}` / `clear` | 分别对应 `/model`、`/effort`、动态调整 ccrpc 执行护栏（ADR-0004）与 `/clear` |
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
| `turn_end` | 一轮（一条提示词）结束：`prompt_id`、`trigger`、`last_text`、`error`、`aborted`、`restored_text`、`restored_uuid`、`background_tasks`、`duration_ms`、`usage`、`api_cost`，以及可选的 `stop_reason`、`structured_output`、`structured_output_error` |
| `hook_event` | 按需订阅的 Claude Code 生命周期 Hook 事件（`request_id`、`event`、`input`、`blocking`；ADR-0005），`blocking` 为 true 时等待 `answer_hook`，结束时发 `request_end` |
| `tool_call` | 通过 MCP 工具桥接发起的自定义工具调用（`request_id`、`tool_name`、`arguments`；ADR-0006），等待 `answer_tool_call`，结束时发 `request_end` |
| `settled` | 一轮结束后不会再自己接着跑（idle 满 1 秒、没有进行中的轮、两个队列都空）时发一次，带仍在运行的后台任务 |
| `permission_request` | 挂起的审批，`request_id` 与 `tool_use_id` 都是工具调用的 id，后台 Subagent 的带 `agent_id`；`options` 为审批框上的选项 `{id, label, meaning}`（`id` 是对话框上的编号；含“总是允许”的全文），`layout_source` 说明是内置识别还是分析器学来的；computer use 的授权框（无编号菜单，按方向键作答）也作为审批发出 |
| `question` | 挂起的 AskUserQuestion（`request_id`、`tool_use_id`；`chat`：能否 Chat about this） |
| `rewind` | 回退的确认页：`code`（`{restores, delta, target}`，认不出为 null）、`code_text`（确认页原句）、`warning`、`options`；`rewind` 命令的响应带同一个对象 |
| `btw` | `/btw` 面板的问题与答案（面板关了以 `request_end` 结束，`close_btw` 可关闭） |
| `request_end` | 报过的请求（`permission_request`、`question`、`choice`、`rewind`、`dialog`、`unrecognized`、`btw`）结束了，带 `request_id`；每个请求事件都有 `request_id`，调用方按它增改、按 `request_end` 删除，不必猜 |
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

- 必须装 ccrpc 插件：只含 hooks，只在 clay Pane 里生效，默认零开销、不占上下文、不改变 Claude Code 的表现（人在 TUI 上看到、能做的与没有插件时一样）。只有显式传入 `--mcp-bridge`、`--tool` 或 `--json-schema` 时才按需注入 stdio MCP 桥接服务器（ADR-0003 / ADR-0006），且绝不使用 `claude -p`。
- 写只经 Holder 的 PTY 与插件的审批回复；读用 transcript、进程文件、屏幕与插件报来的事件；Claude Code 配置目录下的文件只读（插件由 `claude plugin` 命令安装），ToH 状态目录里的文件不读，只用 `toh` 命令与 Holder socket。
- 只服务本机 clay 里的 Session，调用方也只在 Host 本机；与人共用 Pane，读不懂屏幕时才调尺寸。
- 命令按到达顺序逐条执行；排队只有 Claude Code 自己的队列（`queue`）。例外：命令等待期间，不写入、不等待的命令（`get_state`、`get_screen`、`get_messages` 等）立即作答（`get_messages` 读好再回，后面的命令不等它），`abort` 在那条命令按完最后一个键后立即执行；它们只可能先于正在执行的那条，绝不先于更早收到的命令（见 spec 5 节）。
- 屏幕识别只认布局库里的布局：实测的内置布局（Claude Code 2.1.316 到 2.1.357，默认与全屏 TUI），或分析器分析得出的布局；认不出、分析不出就发 `unrecognized` 或 `dialog`，不猜、不按键。

## 测试

```sh
cargo test
```

单测回放 `tests/fixtures/` 里录制的 transcript 与屏幕文本。

端到端会启动真实 Claude Code，消耗模型额度，并使用隔离的 `TOH_STATE_DIR`、`CLAUDE_CONFIG_DIR` 与 `CCRPC_STATE_DIR`；ccrpc 插件为本次构建生成，经 `claude --plugin-dir` 加载，不安装：

```sh
CCRPC_E2E_API_KEY=… cargo test --test e2e -- --ignored --nocapture --test-threads=1
```

`mock_model_turns`、`mock_model_session`、`mock_model_tools`、`mock_model_task_notification` 用测试里自带的本地 mock 模型（不消耗额度、不需要 key），覆盖插话在 Stop 之后自成一轮、后台任务的通知那一轮之后才发 `settled`、API 报错结束一轮、目录信任框、状态栏与进度事件、分页、`--log` 与 `exit`、审批的选项（`options`）、带 message 的拒绝与 AskUserQuestion；`mock_model_shared_pane` 覆盖与人共用 Pane（跟随人设的尺寸、读不出审批选项时调成 120×40）。设 `CCRPC_E2E_WIRE_DIR=目录` 时把每个 ccrpc 的收发原样录成 jsonl（CoDeck Connect 功能 E2E 的回放 fixture 由此而来）。

可选变量：`CCRPC_E2E_TUI=fullscreen`（用全屏 TUI 跑）、`CCRPC_E2E_BASE_URL`、`CCRPC_E2E_MODEL`、`CCRPC_E2E_TOH`（用哪个 `toh`；缺省用仓库同级目录的 `toh/target/debug/toh`，没有则用 PATH 里的）。

协议消息的 JSON Schema 在 [docs/protocol.schema.json](docs/protocol.schema.json)，待办在 [TODO.md](TODO.md)。
