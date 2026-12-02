# TODO

ccrpc 的待办在 [crates/ccrpc/TODO.md](../crates/ccrpc/TODO.md)。

## 局域网配对

- 设计画布还没画：桌面「局域网访问」里的「配对新设备」弹层与「已配对的设备」列表、iPhone 的扫码页与外部链接的确认框。按 CLAUDE.md 的画布规则补进对应区域页（3 · 输入区与 Connect 或 1 · 窗口总览，iPhone 页）。

## 对话记录的消息类型

- 把对话记录里所有消息类型的界面过一遍（Subagent、Teammate、后台任务通知、Agent 之间的消息、斜杠命令输出、系统注入等），列出哪些要调整，统一设计后再改。
- SendMessage 与收件的 Agent 没有串起来：主线发给 Subagent / Teammate 的 SendMessage 只是一行工具调用，看不出发给了谁、对方何时收到、回了什么；反过来对方的回信也链不回这次 SendMessage。
- Agent 之间的消息（`<cross-session-message>`、`<agent-message>`）与插件的消息已显示为来源卡片，样式随上面的统一过一遍再定；channel 消息（`origin.kind` 为 `channel`，`<channel source=…>`，本机只见过 1 条测试消息）仍按系统注入隐藏，会出现在格式兼容性诊断的「认不出的消息」里。
- 条目类型 `session-owner`（账号与组织 id，53 个 Session）、`dev-mods`（1 个）不在 `known.rs`，进了格式兼容性诊断的「未知」；都是元数据，可登记为已知并隐藏。

## 终端已显示、transcript 还没写入的正文（MessageDisplay，2026-12-02 落地）

行为与已知限制见 `docs/spec.md` 的 Connect 一节与「已知限制」；ccrpc 一侧的待办在 crates/ccrpc/TODO.md 的同名一节。

- 一轮刚结束、下一轮紧接着开始时（排队的提示词、任务通知），上一轮末尾的正文在 `turn_start` 时去掉，窗口的对话记录要稍后才读到文件，于是消失片刻再出现。可改为等对话记录的 revision 越过这次 `turn_end` 再去掉，或把已结束的轮多留一轮（两边的 `pendingEnded` 规则要一起改）。
- 桌面窗口恰在流式输出时重新载入：Host 的快照与订阅期间暂存、随后回放的行可能重叠，同一段 delta 被加两次，正文对不上文件，留到下一轮开始。可让 ccrpc 在 `pending_text` 里带这段之前的长度，消费端跳过已加过的。
- 一次回复是「文字、工具调用、文字」时，若 claude 先把前一段写进文件，后一段显示完之前末尾会再显示一份前一段（mock 模型下各段同时写入，没见到）。可改为只显示文件里还没有的部分。
- 被扣住的消息里的 REPL 调用：正文已提前显示，代码本身与它发起的调用（`code_call`）要挂在 transcript 里的 REPL 调用上，仍要等写入后才显示。
- 合成的那条消息与普通回复一样显示，没有「还没写入」的标记或流式光标。
- 开销没测过：主线流式输出时约每 100ms 一批，主对话末尾重算一次（`useShownTranscript` 已拆成两个 memo，只重做末尾）；Host 每批都向 iPhone 推一次整份 ConnState（有节流）；`wire.jsonl` 每批一行。大 Session、长回复下看一次。
- `pendingEnded` 可能可以省掉、只按 `prompt_id` 清（评审建议）：前提是没有提示词的轮的 `turn_start` 也带 `prompt_id`，没核实。
- 实机只验证了「提问前收到正文、提问期间快照里有、轮结束后清空」；经 ccrpc 的「整条扣住」场景当天 16 轮都没复现（扣住时 hook 先于文件送到正文由同日带 settings hook 的实测覆盖）。遇到时核对：提问期间对话末尾有这段正文，答完后只剩文件里的一份。
