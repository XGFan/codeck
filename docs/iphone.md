# iPhone 与 Host

iPhone App 经局域网连到一台 **Host**，浏览和搜索它的 Session、阅读对话，并 Connect 运行中的 Session。Host 可以是打开了「局域网访问」的 CoDeck，也可以是运行 `codeck-host` 的 Mac 或 Linux 机器。

## 用桌面版当 Host

打开「设置 › 通用 › 局域网访问」，点「配对新设备」，用 iPhone 上的 CoDeck 扫码。

打开期间关窗只隐藏，⌘Q 才退出。应用不阻止系统休眠，Mac 睡着后 iPhone 连不上。

## 用 codeck-host 当 Host

```sh
pnpm install
pnpm build:web                                       # 对话记录页 → web/dist-web/
cargo build --release -p codeck-host
target/release/codeck-host --web-dir web/dist-web    # 默认端口 38471
target/release/codeck-host pair                      # 另开一个终端运行，打印配对二维码
```

- `codeck-host devices` 列出已配对的设备，`codeck-host unpair <id>` 移除一台。
- `--listen <IP>` 指定网卡，`--data-root`、`--state-dir` 换目录。
- 状态目录默认是 macOS 的 `~/Library/Application Support/dev.joy.codeck.host`、Linux 的 `$XDG_STATE_HOME/codeck`；设置读其中的 `settings.json`，格式同桌面版。
- 同一台 Mac 上不要同时开着它和桌面版的局域网访问：两者用同一个端口。

## 配对与安全

- 二维码 5 分钟内只能用一次。iPhone 只存一台 Host，扫新码即替换；Host 换了地址就再扫一次。
- 局域网上只走 HTTPS，iPhone 只认配对时记下的证书，每台设备有自己的 token；在 Host 上移除设备后，它的连接立即断开（[ADR-0017](adr/0017-lan-access-tls-and-qr-pairing.md)）。
- 在外可以经 WireGuard 等隧道连回家里的局域网使用。隧道直接连到 Host 本机、或用 Tailscale 的 100.x 地址都连不上。

## 通知

1. 在 iPhone 上装 Bark，把它首页推送地址里的 key 填进「设置 › 通用 › iPhone 推送（Bark）」，点「发送测试推送」。
2. 在 iPhone 的设置里给 Bark 打开「后台 App 刷新」，处理完的通知才会从手机上删掉。

有人在用 Mac 时先发 Mac 通知，一段时间没处理再推到 iPhone（[ADR-0019](adr/0019-host-decides-notifications-iphone-via-bark.md)）。只运行 `codeck-host` 时总是推到 iPhone，在它的 `settings.json` 里写 `"notify": {"bark": {"deviceKey": "<key>"}}`。

## 安装 iPhone App

```sh
cd ios && xcodegen generate && open CoDeck.xcodeproj
```

选自己的设备与 Team 后运行。不开 Xcode、用 Ad Hoc 证书安装时用 [`ios/tools/install-device.sh`](../ios/tools/install-device.sh)，用法见脚本开头。
