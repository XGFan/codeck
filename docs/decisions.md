# 现行的决定

只写现在有效、从代码里看不出原因的决定。推翻一个就在同一个提交里改掉或删掉它，旧版本看 git 历史。代码里引用的编号都要在这里，由 pre-commit 核对。

## ADR-0001 桌面界面用 Tauri，不用 SwiftUI

对话渲染（Markdown、代码高亮、diff）在 Web 生态最成熟；SwiftUI 的 `List` 很难流畅显示大量高度不一的富文本。代价是 `tauri-driver` 不支持 macOS，E2E 只能用 mock 跑前端。

## ADR-0002 对 Claude Code 的数据只读

`~/.claude` 归 Claude Code 所有，格式没有公开契约，写入可能弄坏它的 resume。agy、codex、pi、haa 的目录同样只读，也不打开 agy 的 SQLite：它是 WAL 库，只读连接也会写 `-shm`。

## ADR-0003 索引可以随时丢弃重建

只镜像数据目录现在的内容，不做存档，不写迁移。放在 Caches 里，因为对话常含密钥，不该进 Time Machine 备份。重建时先提交最近活跃的少量 Session，让对话内容搜索先可用；全量完成前，结果数只代表已索引的内容。

## ADR-0004 工具输出不进全文索引

它约占数据的四成，收进来会让索引从 760 MB 涨到 2 GB 以上。⌘F 仍能查当前 Session 的工具输出。原有 trigram 全文索引不变；双汉字查询另外用精确词对索引，不扩大可搜索内容，也不改变命中数。

## ADR-0005 价格表联网获取，内置快照兜底

新模型和调价比应用更新频繁，只靠内置快照会长期缺价格。只下载 LiteLLM 的公开 JSON，不发送本机数据。

## ADR-0006 Session 也属于它改过的仓库

Project 是 git 仓库的根目录，worktree 归主仓库。在工作区目录启动、改动横跨几个仓库的 Session 很常见，只看启动目录会归错，所以还看 Edit / Write 类工具改过的文件。

- 没选 `cwd` 的变化和读取过的路径：几乎每个 Session 都会读到公共目录，噪声太大。
- 没选 `/add-dir`：启动参数和设置里加的目录不留记录，加了也不等于用了。

## ADR-0007 对话内容只来自索引，ccrpc 只管状态与控制

这样前端只有一条内容路径；内容也走 ccrpc 的话，翻页、Branch、Subagent 面板都要重做。唯一的例外是终端已显示、文件还没写入的正文，写入后以文件为准。解析规则只在 `crates/transcript` 实现一次，ccrpc 也用它。

## ADR-0009 Fork 用 `--fork-session` 加回退完成

Claude Code 的交互模式不能在指定消息处 Fork。先回退再 `/rename`，改名那条记录才会落在 Fork 点上。默认不恢复代码，因为 Fork 和原 Session 共用工作目录。

- 没选 `--resume-session-at`：只在 `-p` 下有效。
- 没选自己写一份截断的 transcript：违反 ADR-0002。

## ADR-0010 撤回的提示词只认 ccrpc 看到的

只看文件认不出来：它和连着发出、一起回答的两条提示词长得一样。试过按形状隐藏，2000 个 Session 里认出的 10 条全是误判。所以没有 Connect 时撤回的提示词会照常显示。

## ADR-0011 后端在不依赖 tauri 的 Host 里，iPhone 用原生界面

最终的 Host 是没有图形界面的 Linux。事件都是快照，客户端断线重连后整体重取，不补发历史。iPhone 试过网页加壳，体验很差，现在只有对话记录复用桌面的网页渲染。

## ADR-0012 Mac 上由 CoDeck 自己当 Host

一个 claude 只允许一个 ccrpc 连接，桌面和 daemon 各当一个 Host 会互相抢。桌面打开「局域网访问」后自己提供接口，和 iPhone 共用同一个 Connect。代价是 Connect 状态在 Rust 和 TypeScript 里各有一份，由 `hostParity.test.ts` 核对。

## ADR-0013 `codeck` 命令行只读，唯一的写是新建 Session

作答审批、信任目录是人的决定，AI 不能代做。以 `!` 开头的提示词会被当成 shell 命令执行、绕过审批，所以拒绝。

- 没选 MCP：要常驻上下文。
- 没选经 daemon 查询：桌面用户没有 daemon。

## ADR-0014 `codeck://session` 链接只打开 Session

任何网页都能放这种链接。如果它能带着提示词新建 Session，就等于让网页在这台 Mac 上执行命令。

## ADR-0015 认不出的界面在独立的终端窗口里处理

过渡做法，ccrpc 认得的界面够多就整块删掉，所以它不进 `Api` 和 Host 的命令表。窗口从不改 PTY 尺寸，否则 Claude Code 会重画，打乱 ccrpc 的识别。

## ADR-0016 订阅额度由无界面的 claude 读取

额度只有 Claude Code 知道。发的是 `get_usage` 控制请求，不发提示词，不产生费用；它没有文档，解析要宽容。斜杠命令的列表与只读视图（ADR-0023）用同一种探针，一次只跑一个，不带 hooks 与 MCP 服务器启动。

- 没选接管 statusLine：要改用户的设置，还得有 Session 在跑。
- 没选直接调 claude.ai 的接口：CoDeck 不碰登录凭据。

## ADR-0017 局域网上走 TLS，扫码配对

能连上 Host 就等于能在上面执行命令，而公共 Wi-Fi 也是私网地址，按网段挡不住。iPhone 只认二维码里的证书指纹。WKWebView 不放行网页自己连自签证书的 WebSocket，所以对话页的请求由 App 中转。

- 没选只加 token 不加密：token 会被抓包重放。

## ADR-0019 通知由 Host 判断，iPhone 经 Bark 推送

只有 Host 同时知道每个 Session 的状态和各端正在看什么。iOS 不让 App 在后台常驻连接；自己发 APNs 要付费开发者账号，以后有了只换发送这一层。

## ADR-0021 haa Worker 的对话按 id 现读，不进索引

agy、codex、pi 都这样，只在派活的 Session 里打开，接新后端也照此做。它们的记录一半以上是 haa 在临时目录里跑的测试，收进来会多出一批不存在的 Project。

- 没选读 haa 自己的 Transcript：那是精简副本，`haa stop` 时就删了。
- codex 运行时一直开着文件，FSEvents 要到关闭才报修改，所以 Host 另外每秒检查一次。

## ADR-0022 对话记录更新只传变了的消息

整份有 3 MB 多，每次真正变化的只有几 KB。版本取显示内容的指纹，不用文件大小和修改时间：读的时候文件可能又变了，同一个值会对应两份内容，客户端就会漏消息。

- 没选只传第一处变化之后的内容：很早的消息也会变，例如后来才补上的工具结果。

## ADR-0023 斜杠命令由 claude 自己列出，CoDeck 只补它不列的

列表来自 `initialize` 控制请求（同 ADR-0016 的无界面 claude，跑在 Session 的目录里）：插件开关、claude.ai 同步的 skill、别名只有 claude 知道。无界面模式不列开面板的命令，这些由 `codeck_core::slash::KNOWN` 补上，并写明 CoDeck 是接手、只读查看、照发还是拦下；claude 升级后由 check.sh 的漂移检查核对。

- 探针 claude 会写自己的进程文件，Engine 按 pid 排除。spawn 到登记之间若恰好扫描，会多出一闪 Live，不处理。
- 没选扫描 `commands`、`skills` 目录：漏掉插件开关与同步的 skill，名字也可能和 claude 的不一致。
- 没选在 CoDeck 里操作终端面板：面板随版本变，稳定性保证不了；需要终端的命令拦下，桌面可打开终端窗口。
- [Claude Code 2.1.345](https://github.com/anthropics/claude-code/blob/v2.1.348/CHANGELOG.md#21345) 起，`/changelog`（原名 `/release-notes`）可搜索，需要在终端操作。若同名的自定义命令占用其中一个名字，另一个仍指向终端面板。
- [2.1.347](https://github.com/anthropics/claude-code/blob/v2.1.348/CHANGELOG.md#21347) 起，`/remote-control <message>` 会开启远程控制并发送消息，不再是命名；它和 `/rc` 带不带参数都要在终端操作。付费测试中的 [`/eval-builder`](https://code.claude.com/docs/en/commands) 是 skill，仅当 `initialize` 列出时才提供补全。

## ADR-0024 用量另从 claude 的 OTel 事件补

/btw、提示建议、标题生成等请求不进 transcript，只在 claude 的 OTel 事件 `claude_code.api_request` 里有。Host 在 127.0.0.1:38472 接收，CoDeck 启动 claude 时经 `--settings` 的 env 打开，用户自己配了遥测就不加。事件只留用量字段，记进设置目录的 `usage/api-requests.jsonl`，索引重建时从它回放；统计与 transcript 按 request_id 去重。缓存保活据此核对自己那次 /btw：整段重写了缓存就停，等再有主线请求。

- 只覆盖 Host 启动的 claude，`codeck new` 与终端里起的没有；启动规则的 `--settings` 是文件时也不加，免得把文件内容带上命令行。
- 接收端只挡网页，不防本机进程伪造用量。
- 没选读 `~/.claude.json` 的 `lastModelUsage`：退出时才写，分不出时间。
