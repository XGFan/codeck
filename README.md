# CoDeck

macOS 桌面应用：搜索和阅读 Claude Code 留在本机 `~/.claude` 下的历史 Session，并能 Connect ToH clay 里正在运行的 Session；haa 派出的 Worker 在 agy（Antigravity CLI）、codex、pi 上的对话，也能在派活的 Session 里只读地查看。名字合写了 code、co-deck（与终端共显）和 deck；显示名写作 CoDeck，代码与路径里用小写 `codeck`。

- **侧栏按 Project 分组**：顶部固定的 Live 列出正在运行的 Session；中间只列你添加的 Project，顺序由你拖动排定，组里的 Session 按你最后一次输入排序，AI 回复不会让它们跳动；像 `~/Project/<公司>` 这样装着多个仓库的目录可以「收拢子 Project」，子仓库成为它下面的子组；底部固定的 Recent 按时间列出其余所有 Session，没添加的 Project 的也在这里。用 haa 派过活的 Session 行尾是它派过的 Worker 个数，点开列出这些 Worker，点一个跳到派活对话里启动它的地方。
- **找得到**：⌘K 一个搜索框同时查 Project、Session（标题、Project、分支，即时）和对话内容（全文索引，中英文子串匹配、`"短语"`、`-排除词`）；选 Project 可筛选列表或限定搜索范围；命中直接跳到对应消息，包括 Subagent 内部和已回退的分支。在工作区根目录启动、改动横跨多个仓库的 Session 会出现在它改过的每个仓库下。
- **读得舒服**：参考 Codex 的排版，每轮的过程折叠成「已处理 1 分 50 秒」一行、只露出回答，展开后每次工具调用是一行字（Subagent 面板里、以及进行中的那一轮里连续的合成「读取 1 个文件、编辑 2 个文件、运行 1 条命令」一行，进行中的组头写正在跑的那次与用时），Bash 终端输出、Edit diff、代码高亮按需展开；Subagent 在右侧面板查看完整过程；Branch 切换、Fork 折叠、compact 分隔；⌘F 会话内查找、`j`/`k` 按轮次跳转、轮次大纲；Session 列表可收起，竖屏也有宽敞的对话记录；对话列宽度在设置里调，侧栏宽度与 Recent 的高度拖动即可调节。
- **实时**：监听文件变化，新 Session 自动出现；正在进行的 Session 实时追随。CoDeck 启动的 Session 空闲时自动保活提示词缓存（默认空闲 40 分钟时发一条不进对话的 `/btw`，1 小时缓存过期前续上，回来接着聊不用整段重新写缓存；这些 Session 同时关掉 Claude Code 自己的空闲压缩，大上下文空闲久了也不会被自动压缩）。一轮结束时没在看的 Session 在侧栏标「已完成」；等待作答或已完成几分钟（设置里调，也可关掉）还没去看的发通知：有人在用 Mac 时发 macOS 通知，没人在用时推到 iPhone（经 Bark），点通知直接打开它；在 Mac 或 iPhone 上看过，两边都不再提醒。
- **Cost**：参照 ccusage 的算法按 API 单价估算每个 Session 的花费（含 Subagent，resume / Fork / 转入后台复制的历史不重复计算），统计页按时间范围汇总。
- **Connect**：ToH clay 里装了 ccrpc 插件的 Session，打开时自动 Connect（可在设置里关掉），或在标题栏的「···」菜单里点「Connect」，之后可以直接发提示词（可粘贴截图，图片作为一整块留在光标处，可拖动换位置、悬停预览）和斜杠命令（输入 `/` 补全内置、自定义、插件的命令与 skill，输入框里的命令高亮，`/add-dir` 补全目录、`@` 补全文件，支持 `../`）、忙时插话（和终端里一样进 Claude Code 的队列）、回复前按 Esc 撤回刚发的提示词（和终端里一样从对话里拿掉、文字回到输入框）、作答审批 / 提问（也可「先聊聊」）/ 选择、切换权限模式、模型与思考等级、停止后台任务、回退到 Main Line 上某条提示词之前（悬停提示词点「回退」或输入 `/rewind`（`/checkpoint`），可选恢复代码与对话、只恢复对话或只恢复代码）；在侧栏的 Session 行上右键重命名（发送 `/rename`，空闲时可用）；「关闭」结束 Session 并关掉它的 Pane；也可以在侧栏组头点「+」、在 Project 或子 Project 上右键或按 ⌘N 选 Project 新建 Session，或把已结束的 Session 在新 Pane 里 Resume（`claude --resume`）后接着 Connect，或从任一 Session 的某条提示词之前（或整个 Session）Fork 出新 Session（悬停提示词点「Fork」或「···」菜单里的「Fork」，可选只恢复对话或恢复代码与对话），并按目录给 claude 追加参数（如 `--add-dir`）。对话内容仍来自本应用的索引与实时追随，ccrpc 只提供状态与控制（见 [crates/ccrpc](crates/ccrpc)）；例外是终端已显示、文件还没写入的正文（如 Code Mode 里代码等着提问时），先接在对话末尾，写入后只显示文件里的。
- **统计**：订阅额度（当前 5 小时、本周全部模型、按模型的周额度，侧栏左下角的统计按钮点开就能看）、用量（Cost / 输入 / 输出，按模型堆叠，缓存命中率）、使用频率（一周以内按小时，更长的范围按天）与一周内的用量走势；看某一天时是按小时的用量、当天各 Session 在什么时候跑、以及对照前一天或上周期同一天的走势。默认看本周期（跟随订阅的每周重置，账号没有订阅额度时用自定义的重置时间），可切到某一天、月份、最近 7 / 30 / 90 天或全部，天、周期和月份可前后翻，在图上点一天就进到那一天；可下钻到 Session 列表。
- **链接**：`codeck://session/<sessionId>` 在 CoDeck 里打开这个 Session（应用没开时先启动它）；`codeck new` 的输出里带这个链接，别的工具新建 Session 后可以把它记下来，之后点一下就跳回来。链接只打开，不新建、不发送任何东西（[ADR-0014](docs/adr/0014-url-scheme-opens-only.md)）。
- **iPhone**：原生 App 经局域网连到打开了「局域网访问」的 CoDeck，或运行 `codeck-host` 的 Host（Mac 或 Linux），浏览、搜索 Session，阅读 Transcript，并 Connect 运行中的 Session 作答审批、继续对话（见下文「iPhone 与 Host」）。

## 快捷键

| 按键 | 作用 |
|---|---|
| ⌘K | 搜索 Session、Project 和对话内容（⇥ 跳段，Project 上 ⌘↵ 限定范围） |
| ⌘F | 在当前 Session 内查找（Enter / ⇧Enter 上下跳转） |
| `j` / `k` | 跳到下一个 / 上一个你的输入 |
| ⌘↑ / ⌘↓ | 跳到对话顶部 / 底部 |
| ⌘N | 新建 Session（选已添加的 Project，⌘O 选其他目录） |
| ↑ / ↓ | 在 Session 列表中切换（列表获得焦点时） |
| ⌃⌘L | 收起 / 展开 Session 列表 |
| ⌘, | 设置（界面主题、自动 Connect、等待作答与已完成的通知（含推到 iPhone）、缓存保活、局域网访问、对话宽度、数据目录、ccrpc、格式兼容性诊断、重建索引） |
| Esc | 关闭搜索、查找或 Subagent 面板；Connect 后选回退点时（没有这些要关）退出选回退点 |
| Enter / ⌘Enter | Connect 后：空闲发送；忙时插话（当前工具调用结束后送达）/ 中断本轮立即发送（同终端里的 ctrl+enter）；等待作答时把焦点移到请求卡片 |
| ↑（光标在输入框第一行） | Connect 后：忙时把排队的消息取回输入框编辑（同终端里的 ↑），放在已有内容前面；从 CoDeck 插话时带的图片一并取回 |
| Esc（焦点在输入区） | Connect 后：忙或等待作答时中止本轮（回退的确认卡片上是取消回退，正在准备回退时不起作用）；卡片里的输入框中只离开输入框 |
| 1 / 2 / 3 | Connect 后：选第一张请求卡片的选项（焦点在输入区内、不在输入框和 haa Worker 状态条上时） |

术语见 [CONTEXT.md](CONTEXT.md)，完整规格见 [docs/spec.md](docs/spec.md)，关键取舍见 [docs/adr/](docs/adr/)。

## 只读保证

应用从不写入、移动或删除数据目录（默认 `~/.claude`）、agy 的数据目录（`~/.gemini/antigravity-cli`）、`~/.haa`、codex 的 `~/.codex` 与 pi 的 `~/.pi/agent` 下的任何文件，不打开 agy 的 SQLite（[ADR-0002](docs/adr/0002-read-only.md)）。Connect 后对 Claude Code 的写入只经 ccrpc（向 Pane 的 PTY 写入、回复 ccrpc 插件的审批请求），应用仍不写数据目录下的任何文件。应用自己的状态只放在：

| 内容 | 位置 |
|---|---|
| 索引（可丢弃，随时重建） | `~/Library/Caches/dev.joy.codeck/index.sqlite` |
| 价格表缓存 | `~/Library/Caches/dev.joy.codeck/pricing.json` |
| 设置（数据目录覆盖、侧栏添加的 Project 等） | `~/Library/Application Support/dev.joy.codeck/settings.json` |
| ccrpc 日志（按连接分目录，保留 14 天） | `~/Library/Logs/dev.joy.codeck/ccrpc/` |
| 输入区粘贴的图片 | `~/Library/Caches/dev.joy.codeck/images/` |

应用唯一的联网请求是在后台下载 LiteLLM 的公开价格表（缓存超过一天才重新下载），用来计算 Cost；不发送任何本机数据，下载失败时使用内置快照（[ADR-0005](docs/adr/0005-fetch-litellm-prices.md)）；另外只在设置里填了 Bark 的 Device Key 时，通知经 Bark 的服务器推到 iPhone（[ADR-0019](docs/adr/0019-host-decides-notifications-iphone-via-bark.md)）。默认不监听任何端口，只有打开「局域网访问」时才在局域网地址上接受连接（见「iPhone 与 Host」）。

索引只镜像数据目录当前内容：源文件被删，对应 Session 也随之消失；升级后索引格式变化会自动重建（[ADR-0003](docs/adr/0003-index-is-disposable-mirror.md)）。索引放在 Caches 中，不进入 Time Machine 备份。

首次启动时先扫描元数据（4.7 GB 数据约 5 秒），列表即可浏览；全文索引在后台建立（约 1 分钟，索引约 1 GB），期间 Session 列表底部显示进度，搜索结果不完整。工具输出不进索引，也不提供搜索（[ADR-0004](docs/adr/0004-tool-output-scanned-not-indexed.md)）。

## 数据目录

按以下顺序确定：设置中的覆盖 → 环境变量 `CLAUDE_CONFIG_DIR` → `~/.claude`。

从 Finder / Dock 启动的应用读不到 shell 里的环境变量，如果使用了 `CLAUDE_CONFIG_DIR`，请在「设置 → 数据」（⌘,）中填写路径。

haa Worker 的对话所在的目录：agy 的 `~/.gemini/antigravity-cli`、codex 的 `~/.codex`、pi 的 `~/.pi/agent`，开发时可用环境变量 `CODECK_AGY_ROOT`、`CODECK_CODEX_ROOT`、`CODECK_PI_ROOT` 换掉；haa 的目录（Task 记录）用 `CODECK_HAA_HOME`。

## 环境要求

- macOS 14+，Apple Silicon
- Rust 1.91+（`rustup`）、Xcode Command Line Tools
- Node 22+ 与 pnpm
- Connect（可选）：ToH（clay 后端）与 ccrpc；ccrpc 依次取 `CODECK_CCRPC`、`~/.local/bin/ccrpc`、PATH 里的 `ccrpc`，插件用 `ccrpc plugin install` 安装（见 [crates/ccrpc](crates/ccrpc)）
- haa（可选）：装了 haa 时，Live 或已连接的 Session 在输入区上方显示它名下的 haa Worker，agy、codex、pi 的 Worker 点开在右侧看它的对话（从它们自己的记录现读，不进列表与搜索；Worker 在干活时实时跟随）；haa 依次取 `CODECK_HAA`、`~/.local/bin/haa`、PATH 里的 `haa`，需要支持 `haa ls --all --json --watch` 的版本

## 开发

```sh
pnpm install
pnpm tauri dev          # 启动应用（读取真实数据目录）
pnpm dev:mock           # 只启动前端，使用内置 mock 数据（浏览器打开 http://localhost:1420）
```

Rust 侧的 IPC 类型是唯一来源，修改 `crates/transcript/src/model/*`（组装用的类型）或 `crates/codeck-core/src/model/*`（应用层类型）后重新生成前端绑定：

```sh
pnpm bindings           # 写入 web/src/ipc/bindings.ts（勿手改）
```

## 测试

```sh
cargo test --workspace                                  # 解析、组装、索引、搜索、统计、诊断（基于脱敏 fixture）
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all                # 提交前格式化 Rust 代码
pnpm format                    # 提交前格式化前端代码（Prettier）；pnpm format:check 只检查
scripts/install-git-hooks.sh   # 一次性：装 pre-commit 钩子（Rust 或前端代码没格式化、hooks 规则不过时拦下提交）与 pre-push 钩子（推送前跑检查）
scripts/check.sh               # 推送前的检查（代替 CI）：按改动跑 Rust / ccrpc mock e2e / 前端 / 真实后端 E2E 各组；同一份内容通过过就不再跑，先跑它再 push，push 时不用再等
pnpm typecheck && pnpm lint && pnpm test                # 前端类型检查、hooks 规则检查（ESLint）与单元测试
pnpm exec playwright install webkit && pnpm test:e2e    # E2E（mock 模式，WebKit）
```

- `pnpm test:e2e:host`：真实后端 E2E，起 `codeck-host` 读一份 fixture 副本，测 `/web/transcript.html`（用例在 `web/e2e/host/`，端口 `E2E_HOST_PORT`，默认 38497）。
- `E2E_PORT=<端口>`：E2E 的端口（默认 1421），并行跑多份 E2E 时各用一个。E2E 先把 mock 模式的应用构建到 `dist-e2e/<端口>/`，再从那里起静态服务（`web/dist-e2e/`）；端口上已有服务（如 `pnpm dev:mock --port <端口>`）时直接用它。
- `CODECK_FIXTURE_DENYLIST="词1,词2"`：fixture 脱敏检查额外拦截的私有词（如公司、客户名），不写进仓库。
- 真实数据探针（只读，索引写入临时目录），用于检查性能与兼容性：

```sh
CODECK_REAL_ROOT=~/.claude cargo test -p transcript --release --test assemble -- --ignored --nocapture    # 组装全部 Session
CODECK_BENCH_ROOT=~/.claude cargo test -p codeck-core --release --test search -- --ignored --nocapture    # 建全文索引并测查询耗时
```

内置价格快照（`crates/transcript/src/pricing-snapshot.json`）的刷新方式：

```sh
curl -sSf https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json \
  | cargo run -p transcript --example update_pricing
```

`crates/codeck-core/tests/fixtures/` 是从真实 Session 精简、脱敏得到的结构样本（见其中的 README），由 `crates/codeck-core/examples/sanitize.rs` 生成；`crates/transcript/tests/` 里解析层的测试也读这份 fixture。

## iPhone 与 Host（局域网）

iPhone App 连到一台 **Host**（打开了「局域网访问」的 CoDeck，或运行 `codeck-host` daemon 的 Mac 或 Linux 机器），浏览它的 Session、阅读 Transcript，并 Connect 它的 ToH clay 里运行的 Session：看进度、作答审批与提问、继续对话（可附照片）、切换权限模式 / 模型 / 思考等级、停止后台任务、Disconnect 或关闭 Session；也能在 Host 上新建 Session、Resume 已结束的 Session、Fork（整个 Session，或从某条提示词之前），已连接时回退到某条提示词之前。列表、输入区与卡片是原生界面，Transcript 是 Host 提供的网页。同一个 Session 在一个 Host 上只有一个 Connect，连到该 Host 的各客户端共用（[ADR-0011](docs/adr/0011-host-crate-daemon-and-native-ios.md)）。

**TLS 与配对**：Host 默认只监听本机局域网网卡（名字以 `en`、`eth`、`wl` 开头）的私网 IPv4 地址，不含 VPN、虚拟机与容器网桥，其他网卡要用 `--listen` 指定；默认的监听地址随网络变化增减，daemon 不用重启。局域网上只讲 HTTPS：Host 第一次需要时生成一张自签证书（存在 settings.json 旁的 `tls/`），iPhone 只认配对时记下的那张。除了 `/health` 与配对接口，每个请求都要带这台设备配对时得到的 token；在 Host 上移除一台设备，它的连接立即断开（[ADR-0017](docs/adr/0017-lan-access-tls-and-qr-pairing.md)）。另外只认以 IP 访问的请求、拒绝来自网页的跨源请求；来源不限网段，在外经 WireGuard 等隧道连回家、能访问到这台机器局域网地址的手机也能用（配对与之后的连接都一样）。显式 `--listen 127.0.0.1` 的回环监听照旧明文、不鉴权，只给本机开发与测试用。局域网 TLS 连接全进程最多 128 条、每个来源 16 条，180 秒没有数据即断开。

**配对**：在 Host 上生成二维码——桌面版在「设置 › 通用 › 局域网访问」里点「配对新设备」，daemon 运行 `codeck-host pair`（在终端里打印二维码）——用 iPhone 上的 CoDeck 扫码，或用系统相机扫码后在 CoDeck 里确认。二维码 5 分钟内只能用一次。iPhone 只存一台 Host，扫新码即替换；Host 换了地址就再扫一次：证书没变、这台设备的 token 仍有效时只更新地址，不会多出一台设备。已配对的设备在桌面的同一处列出、可移除；daemon 用 `codeck-host devices` 与 `codeck-host unpair <id>`。这几个子命令经状态目录里的 `control.sock` 与运行中的 daemon 交互：状态目录不能是空路径或根目录，daemon 把它设为 0700；路径不能太长（`control.sock` 受 unix socket 路径上限约束，超过时 daemon 直接说明）；同一个目录不能同时给两个 daemon 或桌面版用。

在 Mac 上用桌面版当 Host：打开「设置 › 通用 › 局域网访问」，点「配对新设备」后用 iPhone 扫码。桌面窗口和 iPhone 共用同一个 Connect，都能操作；打开期间关窗只隐藏，⌘Q 才退出（[ADR-0012](docs/adr/0012-desktop-app-is-the-lan-host.md)）。应用不阻止系统休眠，Mac 睡着后 iPhone 连不上。同一台 Mac 上不要同时开着它和 daemon：两者用同一个端口，而且是两个 Host，一个 Session 同时只能被其中一个 Connect。

Linux 或不想开桌面版时，启动 daemon（与桌面版的索引、设置、日志分开，状态目录默认 macOS `~/Library/Application Support/dev.joy.codeck.host`、Linux `$XDG_STATE_HOME/codeck`）：

```sh
pnpm build:web                                   # Transcript 页 → web/dist-web/
cargo build --release -p codeck-host             # → target/release/codeck-host
target/release/codeck-host --web-dir web/dist-web    # 默认端口 38471；--listen <IP> 指定网卡，--data-root、--state-dir 可覆盖
```

**通知**：在 iPhone 上装 Bark（App Store），把它首页推送地址里的 key 填进桌面版「设置 › 通用 › iPhone 推送（Bark）」的 Device Key（自建了 bark-server 的同时改服务器），点「发送测试推送」确认能收到；再在 iPhone 的设置里给 Bark 打开「后台 App 刷新」，处理完的通知才会从手机上删掉。点 Bark 的通知会打开 CoDeck 的这个 Session。有人在用 Mac 时只发 Mac 通知；离开 Mac、或过了「补推到 iPhone」的时长还没处理，再推到 iPhone；只跑 daemon 时总是推到 iPhone，在它状态目录的 `settings.json` 里写 `"notify": {"bark": {"deviceKey": "<key>"}}`（[ADR-0019](docs/adr/0019-host-decides-notifications-iphone-via-bark.md)）。

目前的限制：回复前撤回的提示词（ADR-0010）在 iPhone 的对话记录里仍然显示；没有请求频率的限制（连接数的上限见上）；在外只能经 WireGuard 等转进家里局域网的隧道连，隧道直接连到 Host 本机（utun 网卡）或用 Tailscale 的 100.x 地址都连不上（Host 不监听那类网卡，iPhone 只收 RFC 1918 地址）。

daemon 的设置（启动参数、新开的 Pane 等）读状态目录里的 `settings.json`，格式同桌面版，客户端不能修改。iPhone App：`cd ios && xcodegen generate && open CoDeck.xcodeproj`，选自己的设备与 Team 后运行；首次启动扫 Host 上的配对二维码，iOS 会询问是否允许使用相机与访问本地网络。

不开 Xcode、用 Ad Hoc 证书装机时运行装机脚本：无签名 Release 构建，按证书组重签，经 devicectl 的网络通道安装（手机与 Mac 已配对即可，不用数据线）：

```sh
ios/tools/install-device.sh [--cert <证书组>] [Release] [设备名或 UDID]   # 默认设备「iPhone 18 Pro Max」
```

证书组是一个目录，放一份描述文件（`*.mobileprovision`）与 `entitlements.plist`，签名证书要已导入钥匙串；`--cert` 给目录路径，或 `IOS_CERT_ROOT`（默认 `~/Developer/Joy/ios-cert`）下的目录名，不给时用脚本里 `CERT_GROUP` 的缺省值。只支持 Release，Debug 构建装不上。手机上已有别的团队签的 CoDeck 时先在手机上卸载（已保存的 Host 随之丢失），否则装不上。

## 构建

```sh
pnpm tauri build --bundles app --target aarch64-apple-darwin
```

产物在 `target/aarch64-apple-darwin/release/bundle/macos/CoDeck.app`，使用 ad-hoc 签名、未公证；首次打开如被 Gatekeeper 拦截，右键选择「打开」。

安装到「应用程序」（先退出正在运行的旧版本）：

```sh
ditto "target/aarch64-apple-darwin/release/bundle/macos/CoDeck.app" "/Applications/CoDeck.app"
```

在 macOS 27 上，`tauri build` 设置的 `MACOSX_DEPLOYMENT_TARGET=14.0` 会让 cargo strip 后的 proc-macro 动态库无法加载（`mis-aligned LINKEDIT string pool`），因此 `Cargo.toml` 中对 `profile.release.build-override` 关闭了 strip，不影响最终应用。

## 命令行（codeck）

`crates/codeck-cli` 编出可执行文件 `codeck`，供 AI（如 Claude Code 经 Bash）查询本机的 Session。除 `new` 外全部只读，不需要应用开着，也不抢 Connect。stdout 是一个 JSON 文档（`show` 是文本），失败时退出码 1，stderr 是一行 `{"code","message"}`（[ADR-0013](docs/adr/0013-codeck-cli-read-only-and-new-only.md)）。

| 命令 | 作用 |
|---|---|
| `codeck sessions [--project P] [--live] [--limit N]` | 列出 Session，带 Live 状态与 Agent |
| `codeck search "词" [--project P] [--limit N]` | 全文搜索，语法同 ⌘K，命中带 sessionId 与轮次 |
| `codeck show <id> [--turn N] [--full] [--agent ID]` | 紧凑文本形式的对话，默认 Main Line |
| `codeck wait <id> [--timeout 秒]` | 等到 Session 变成 idle、waiting 或结束；超时退出码 124 |
| `codeck new --cwd DIR` | 新建 Session，提示词从 stdin 读，发出后放手；输出里的 `url` 在 CoDeck 里打开它 |

索引只读打开，版本或数据目录不一致时报错，不会改动它；桌面没开时索引不更新，结果里的 `indexedAt` 说明数据有多新。`--project P` 收 Project 的路径。全局选项 `--cache-dir DIR` 指定索引所在目录，默认桌面的 `~/Library/Caches/dev.joy.codeck/`，在 daemon 的 Host 上指向 `<状态目录>/cache`。

`new` 用 ccrpc（查找顺序同上）在 clay 里新建 Session，启动参数与「新开的 Pane」同桌面的设置；目录没有信任过时报错，由人先在终端里打开一次；提示词不能以 `!` 开头。使用说明在 [crates/codeck-cli/SKILL.md](crates/codeck-cli/SKILL.md)，要装成 Claude Code 的 Skill 时手动复制到 `~/.claude/skills/codeck/`，CLI 不写数据目录。

安装：

```sh
cargo build --release -p codeck-cli
rm -f ~/.local/bin/codeck && cp target/release/codeck ~/.local/bin/codeck   # 先删再拷，原地覆盖时 macOS 会杀掉新进程
```

## 结构

```
crates/transcript/ 解析库：容错解析、对话组装、组装用的显示模型、进程文件、价格（ccrpc 也用它）
crates/codeck-core/   索引与查询：扫描、SQLite 索引（FTS5 trigram）、搜索、统计、诊断；应用层的 IPC 类型
crates/ccrpc/     ccrpc：以 JSONL 驱动 ToH clay 里的 Claude Code（见其 README）
crates/codeck-cli/    codeck 命令行（可执行文件 codeck）：给 AI 用，查询 Session，新建 Session（ADR-0013）
crates/codeck-host/   Host 运行时（不依赖 tauri）：后台 worker、文件监听、Live 轮询、设置、价格、ccrpc 子进程、Connect 状态、局域网 HTTP + WebSocket 服务（命令表的 remote 部分与 Transcript 页）；命令表只定义一次。可执行文件 codeck-host（src/bin/）是 headless daemon 的命令行外壳，一直提供上述服务
desktop/          Tauri 外壳：把命令表生成为 tauri 命令、把 Host 事件转成 tauri 事件、窗口与插件；局域网访问打开时也提供上述服务
web/              React 前端：src/features/* 各功能模块，src/ipc/ 为 IPC 层（real / remote 两种实现与 ccrpc、haa 的协议类型），src/mocks/ 为 mock 实现与数据；三个入口 html（transcript.html 是给 iPhone 的只读 Transcript 页）与 Vite、TypeScript、ESLint、Playwright 的配置；e2e/ 是 Playwright 用例（mock），e2e/host/ 是真实后端用例
ios/              iPhone App（SwiftUI；xcodegen 的 project.yml）
```

**CoDeck、ccrpc 与 ToH 的分工**：ToH 在本机用 Holder 持有 clay Pane 的 PTY，Claude Code 跑在里面，Mac / iPhone / web 的 Client 都能接手同一个 Pane。ccrpc 把一个 Pane 里的交互式 Claude Code 变成 JSONL 接口：经 Holder 收屏幕、写按键，经 ccrpc 插件的 hooks 得知审批、提问与轮次边界并代答审批。CoDeck 每 Connect 一个 Session 起一个 `ccrpc attach` 子进程（Session 同时显示在终端里，两边都能输入）（一个 Session 同时只能连一个 ccrpc），Disconnect 只结束这个 ccrpc，Session 照常运行。对话内容来自 CoDeck 自己的索引与实时追随，不经 ccrpc（[ADR-0007](docs/adr/0007-monorepo-parsing-library-and-drive-via-ccrpc.md)）；只有终端已显示、文件还没写入的正文取自 ccrpc 的 `pending_text`，写入后以文件为准。

## 许可证

Copyright (C) 2026 XGFan

本项目以 [GNU Affero General Public License v3.0 或更高版本](LICENSE)（AGPL-3.0-or-later）发布。你可以自由使用、修改和分发；分发修改版，或以网络服务形式向他人提供修改版时，须以同一许可证公开对应源码。
