# 适配新版 claude

`ccrpc doctor` 说本机版本不在实测范围内，或 `scripts/check.sh` 提示要收尾时做一遍。一次适配到本机装着的版本；中间跳过的版本不用补测，旧文案一直认。

## 1. 取证

```sh
scripts/claude-compat.py          # 上次适配以来：没登记的名字、失败的命令、没认出的界面、分析器记录
scripts/check.sh                  # 新版本会让 ccrpc 端到端与斜杠命令漂移重跑
```

再看两个版本之间的 CHANGELOG，留意 transcript、hook、对话框、队列、Esc、resume。端到端全过不等于没事：它只覆盖想到过的情形，日志里的才是真实碰到的。

## 2. 判定

按时间戳把 `ccrpc.log` 与那个 Session 的 transcript 对着看，弄清 claude 实际做了什么再归类：

| 看到的 | 改哪里 |
|---|---|
| 新的条目类型、内容块、system 子类型、工具名 | `crates/transcript/src/known.rs`；有该给人看的内容就先做显示，不只登记 |
| 新的 `origin.kind` | `crates/transcript/src/assemble/prompt.rs` |
| 菜单类对话框，或学到的布局 | `crates/ccrpc/layouts/`；标题取不含时间、数量的那一行，选项只写不变的开头 |
| 输入框、审批、提问、Rewind、信任框 | `crates/ccrpc/src/recognize.rs`，新旧文案都认 |
| 命令超时，但 claude 其实执行了 | `crates/ccrpc/src/session/` 里确认送达的条件 |
| 斜杠命令漂移 | `crates/codeck-core/src/slash.rs` |
| 新模型没有价格 | `cargo run -p transcript --example update_pricing` |

不改的：模型写错的工具名、用户自己的标签、一次性的宣传卡片、启动不到 1 秒的 `dialog`。复现不了的记进 `crates/ccrpc/TODO.md`，写明日志位置，不凭猜测改。

## 3. 修

1. 先写会失败的用例：时序与命令写进 `crates/ccrpc/tests/e2e/mock_model.rs`，屏幕存进 `tests/fixtures/screens/<名字>_<版本末段>.txt`，条目写进 `crates/transcript/tests/`。
2. 日志、分析器记录里的屏幕带着真实对话，进仓库前把对话换成 `hello` / `ok`，只留对话框。
3. 改到转绿。新行为写进 `crates/ccrpc/docs/probes.md`，标上用例名与版本；协议变了同步 schema 与 README。

## 4. 收尾

1. 把 `crates/ccrpc/src/session/mod.rs` 的 `TESTED_CLAUDE_VERSIONS` 上限改成本机版本，README「边界」里的版本一起改。这次提交的时间就是下次取证的起点。
2. `scripts/check.sh` 全过。
3. 替换本机的 CoDeck.app、`ccrpc` 与 `codeck`（先 `rm` 再 `cp`），`ccrpc doctor` 的 claude 一行是 `ok`，再重跑取证，没登记的名字应为空。
4. 提交标题写「fix: 适配 claude <版本> 的……」。
