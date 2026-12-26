# CLAUDE.md

CoDeck：搜索、阅读并 Connect 本机 Claude Code Session 的 macOS 应用（`desktop` 外壳、`crates/*` 后端、`web` 前端），附 iPhone App（`ios`）与命令行。

- 改完跑 `scripts/check.sh`，它按改动跑格式、lint、测试与 E2E；改了 IPC 类型或命令表先 `pnpm bindings`。
- 适配新版 claude 按 `docs/adapt-claude.md` 做：先用 `scripts/claude-compat.py` 从本机日志取证。
- E2E 跑在 mock 上（`web/src/mocks`），改 IPC 要同步它；启动、后台调度、设置另要 `pnpm tauri dev` 实测。
- 本机数据只读：`~/.claude`、`~/.codex`、`~/.pi/agent`、`~/.gemini/antigravity-cli`、`~/.haa`。不提交未脱敏的真实 Session，fixture 用 `crates/codeck-core/examples/sanitize.rs` 生成。
- 测试不碰用户正在跑的 clay Session：ccrpc 的试验用独立的 `TOH_STATE_DIR`、`CLAUDE_CONFIG_DIR`、`CCRPC_STATE_DIR`。
- 文案与代码里的词：Session、Project、Live、Connect、Disconnect、Resume、Fork、Cost；不写会话、断开、接管、金额。
- 活跃开发阶段，不做兼容：接口、协议、落盘格式改了就直接改。
- 不只为本机考虑：登录 shell、系统、时区、本机还是远端 Host 都可能不同，设计和判断问题时按不同的使用场景衡量。
- ADR 都写在 `docs/decisions.md`（ccrpc 的在 `crates/ccrpc/docs/decisions.md`），不单独建文件，也不建 `docs/adr/`；推翻一个就在同一个提交里改掉它。spec 已移出，用 `git show 4b8ae68:docs/spec.md` 看。
