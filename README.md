# uulan

局域网里用的远程桌面，Windows、macOS 和 Linux 可以互相控制。只做局域网直连，不经过服务器，
目标是把延迟压到感觉不出隔了一层：写代码、看视频、玩游戏都能用。

## 优势

- **延迟低。** Mac 被控、Windows 控制，三天日常使用（6 小时会话、70 万帧）：2K 级画面 144 fps 时，
  从屏幕采集到对面显示完成的中位数是 8.3 ms；4K HEVC 是 16 ms。控制端解码只要 0.3 ms。
  测法和完整数据见[性能测试](#性能测试)。
- **画质不设上限。** 原生分辨率或 4K，界面里最高 144 fps（命令行可以更高），码率最高 400 Mbit/s。
  不出 B 帧，不攒帧，不设抖动缓冲。
- **像素不经过 CPU。** 采集、缩放、转色、编码、解码、显示都在 GPU 上做，两端都用硬件编解码。
- **鼠标指针零延迟。** 被控端只发光标形状，控制端用系统硬件光标在本地画，指针移动不等视频帧。
- **Wi-Fi 下不会越用越糊。** 码控看的是排队延迟，Wi-Fi 网卡偶尔离开信道造成的延迟尖峰不算拥塞；
  Mac 走 Wi-Fi 时还可以在会话期间自动关掉 AWDL。
- **没有服务器，没有账号。** 广播自动发现局域网里的设备，输密码就能连。
- **一个文件。** Windows 版是一个约 18 MB 的 exe，只依赖系统 DLL；Mac 版是一个 .app。
  同一个程序既能控制别人，也能被别人控制。

## 功能

| 功能 | 说明 |
|---|---|
| 方向 | Windows ↔ macOS ↔ Linux 互控，同一个程序里既是控制端也是被控端 |
| 发现 | UDP 广播列出局域网里的设备；可以记住密码，一键连接 |
| 分辨率 | 原生、4K、1944p、1800p、2K、1080p、720p。按被控端屏幕比例适配，不放大；窗口模式下流的尺寸跟着窗口走 |
| 帧率 | 30 / 60 / 90 / 120 / 144，命令行可以给任意值 |
| 编码 | 自动（4K 及以上用 HEVC，其余 H.264）/ H.264 / HEVC |
| 画质 | 流畅 / 高清 / 超清 / 原画，或者自定义码率 2–400 Mbit/s |
| 多显示器 | 会话窗口里每块屏一个标签，点一下原地切过去 |
| 声音 | 被控端的系统声音，48 kHz 立体声，5 ms 一包 |
| 剪贴板 | 文本双向同步，自动转换换行符 |
| 游戏模式 | 鼠标锁在窗口里，发送原始相对位移（Raw Input） |
| 按键 | Ctrl ↔ ⌘ 默认互换；菜单里一键发 ⌘Tab、Spotlight、⌘⌥Esc、Win+Tab、Ctrl+Shift+Esc 等组合键 |
| 统计 | 会话中实时显示帧率、码率、分阶段延迟和丢包 |

## 工作原理

```
被控端                                                                   控制端
屏幕采集 ─► GPU 缩放、转 NV12 ─► 硬件编码 ─► UDP 分片、按节奏发送 ─► 重组 + NACK ─► 硬件解码 ─► GPU 缩放、转色 ─► 显示
 Mac  ScreenCaptureKit           VideoToolbox                                         Win  Media Foundation / 自带 D3D11VA，D3D11 视频处理器，flip 交换链
 Win  DXGI Desktop Duplication   NVENC / AMF / QSV（Media Foundation）                Mac  VideoToolbox，AVSampleBufferDisplayLayer

系统声音（ScreenCaptureKit / WASAPI loopback）──► UDP ──────────────────────────► WASAPI / AVAudioEngine
注入输入（CGEvent / SendInput） ◄── TCP：键盘、按键、滚轮、剪贴板    UDP：鼠标移动、相对位移 ◄── 键盘钩子、Raw Input
光标形状 ──────────────────────────► TCP ──────────────────────────────────► 本地硬件光标
```

代码分成几块：

- `crates/core`：协议、设置、设备发现、控制端的网络会话（Rust，两端共用）。
- `crates/ui`：主窗口（设备、本机、设置）和托盘，用 GPUI 写，两端共用。
- `client`：程序本体 `uulan`。Windows 的控制端在 `client/src/win`，被控端在 `client/src/host`；Linux 的控制端与被控端在 `client/src/linux`（共用 `client/src/host_net` 的 UDP 节奏与码控逻辑）。
- `host`：Mac 的被控端和控制端（Swift），编成静态库，由 `client/build.rs` 链进同一个程序。
- `third_party/gpui-pre-windows`：改过的 GPUI Windows 后端，着色器预编译好，这样能从 Mac 交叉编译。

协议见 [PROTOCOL.md](PROTOCOL.md)，会话窗口的界面约定见 [UI_SPEC.md](UI_SPEC.md)。

## 性能优化

按流水线的顺序说。

### 采集

- **Mac**：ScreenCaptureKit 直接要 4:2:0 的 IOSurface，WindowServer 在 GPU 上转好色，缓冲原样交给
  VideoToolbox，中间不拷贝。流比屏幕小的时候（比如窗口模式），先按全尺寸采集，再用 Metal 做面积平均缩小：
  ScreenCaptureKit 自带的缩放在 HiDPI 文字上发虚、有锯齿，面积平均的效果接近在控制端缩放，编码器仍然只编小图。
- **Windows**：DXGI Desktop Duplication 采集，D3D11 视频处理器一次完成缩放和 BGRA → NV12（BT.709 limited），
  纹理直接喂给硬件编码器。D3D11 设备建在驱动这块屏的显卡上（双显卡笔记本跨卡复制会失败），会话之间复用。

### 编码

- 一切为延迟配置：实时模式、不重排、没有 B 帧、`MaxFrameDelayCount = 0`。Mac 上 2560×1600 以内的 H.264
  用 VideoToolbox 的低延迟码控；HEVC 和更大的画面用普通实时会话，最多两帧同时在编码器里。
- **永远编最新的一帧。** 编码器忙的时候，新采集的帧直接替换还没开始编的旧帧，不排队。
  Mac 上第二帧要等当前帧快编完（还剩约 2 ms）才交出去，这段时间里来了更新的帧就换上。
  4K HEVC 从采集到出码因此从约 23 ms 降到约 14 ms，帧率基本不变。
- Windows 用异步 MFT：编码器要输入时才交一帧，所以每次拿到的都是最新的画面。
- GOP 设成 6 万帧，不周期性插关键帧，只在开始和丢帧补不回来时才要关键帧。码率峰值限制在平均值的
  1.35 倍（0.5 s 窗口），压住关键帧造成的突发。

### 传输

- 视频和音频走 UDP，控制、键盘、剪贴板走 TCP。UDP 包标 DSCP EF，Wi-Fi 的 WMM 会把它放进语音/视频队列。
- 丢包时只重传缺的那几个分片（NACK）。局域网 RTT 只有 1–2 ms，一般 2–5 ms 内就补齐，所以不做 FEC。
- **按节奏发送大帧。** 关键帧、4K 滚动这种 0.5–2 MB 的帧，按 100–900 Mbit/s 平滑发出去，不一下子塞满交换机或
  AP 的缓冲。只有「大帧丢包而小帧不丢」（Wi-Fi、百兆口、缓冲溢出的典型表现）时才把节奏降 30%，连续 3 s
  没丢包再升 15%。随机丢包交给 NACK，不降速，也不降画质。
- UDP 包必须带当前会话的 token，并且来自 TCP 认证过的那个 IP，否则直接丢掉。

### 码率、帧率和分辨率自适应

被控端每秒评估一次，依据是控制端每 500 ms 回传的遥测（分阶段延迟、丢包、RTT）。

- **拥塞看最小 RTT。** 控制端每 50 ms ping 一次，每个窗口取最小的 RTT 和基线比。链路真的排队时，所有 ping
  都会变慢；Wi-Fi 网卡偶尔离开信道（AWDL、省电模式）只会让一部分 ping 变慢，最小值不动，不算拥塞。
  早先用 p95 判断，每次尖峰都砍 20% 码率，越用画面越糊。用三天的遥测回放对比：改之前一次会话里砍了 10 次
  码率（降到 8.6 Mbit/s，分辨率也降了），改之后 0 次。
- **编码跟不上就直接降到它跑得到的帧率。** 编码器丢帧时，按它这一秒实际编出的帧数直接选档位，
  不一档一档往下试，开在硬件做不到的帧率上几秒内就能稳住。控制端解码跟不上时降一档帧率。
- **自动恢复。** 链路连续 10 s 干净，码率每次加 25%，回到起始值为止。持续拥塞时分辨率降到 0.75 倍、0.5 倍，
  30 s 没有拥塞再升回去。

### 解码和显示

- **Windows**：Media Foundation 硬解（DXVA）。电脑上没有 HEVC 解码器（没装「HEVC 视频扩展」，显卡厂商也没带）时，
  用自带的 D3D11VA 解码器直接调显卡的 HEVC 硬件解码，什么都不用装。解码结果是留在显存里的 NV12，
  D3D11 视频处理器一次 Blt 完成缩放和转色，交给 flip 模型的交换链。全屏时允许撕裂，不等垂直同步。
  解码和显示在单独的高优先级线程上。
- **Mac**：VideoToolbox 硬解，AVSampleBufferDisplayLayer 不设时间基，解完立刻显示。
- 两端都不设抖动缓冲，帧到了就显示。

### 输入

- 键盘、鼠标按键、滚轮走 TCP，不能丢；鼠标移动走 UDP，丢一个下一个就补上了。
- 光标在本地画（见上）。游戏模式下发 Raw Input 的相对位移，被控端把光标画进视频。

### 切换显示器

切屏就是原地重连到另一块屏。被控端同一时间只跑一条采集 → 编码流水线，新的要等旧的编码器排空、关掉之后才开
（两条交叠时 NVIDIA 的编码器会在它自己的线程里崩溃）。D3D11 设备复用；控制端在握手里带上窗口大小，
流从第一帧起就是窗口尺寸，不用先开一次全尺寸的编码器。Windows 被控端切屏时，新流水线约 85 ms 就绪。

## 极限性能

上限由什么决定：

| 项目 | 上限 | 说明 |
|---|---|---|
| 分辨率 | 被控端的原生分辨率 | 不放大 |
| 帧率 | 界面 144 fps；Mac 被控端默认最多 144（`uulan-host --max-fps`），Windows 被控端最多 240 | 实际一般卡在编码器上 |
| 码率 | 400 Mbit/s | 大帧发送节奏最高 900 Mbit/s |
| 网卡 | 千兆有线最好 | Wi-Fi 看 AP 和信道，见下面的限制第 6 条 |

测试机器上测到的上限：

| 场景 | 结果 |
|---|---|
| Mac mini M4，4K HEVC | 约 100 fps，编码 10–12 ms/帧，这时硬件编码器已经跑满 |
| Mac mini M4，2096×1178 HEVC（2K 级窗口） | 144 fps 满帧，编码 4 ms/帧 |
| RTX 4060 Laptop，2560×1440 | 采集 145–198 fps，编码平均 4.0 ms，采集到发出 6.5 ms |
| 随机丢 5% / 30% 的视频包 | NACK 全部补回，0 丢帧，平均延迟 +1 ms / +7 ms |
| 300 Mbit/s 瓶颈、256 KB 缓冲，4K 大帧 | 0 丢帧，0 次关键帧请求；发送节奏自动降到约 260 Mbit/s 后不再丢包。不按节奏发送时丢 65% 的包，最后 0 fps |
| Mac 走 5 GHz Wi-Fi，AP 在 149 信道、80 MHz | 300 Mbit/s 以内 0 丢包 |

## 性能测试

### 测试环境

- Mac：Mac mini（M4），macOS 27，千兆有线 + Wi-Fi。
- PC：Ryzen 9 7845HX + RTX 4060 Laptop，Windows 11，千兆有线。
- PC 接在另一台路由器后面，和 Mac 之间隔一次 NAT。比两台机器接在同一台交换机上的条件差一些。

### 测什么，怎么测

- **分阶段延迟。** 控制端每 500 ms 回报一次遥测：采集等待、编码、采集到发出、网络、重组、排队、解码、显示，
  各自的平均值和 p95，以及丢包、NACK、丢帧。Mac 被控端把它写进 `~/Library/Logs/uulan/telemetry.jsonl`
  （每份 20 MiB，保留 3 份）。
- **端到端延迟** = 被控端采集到这一帧的时间 → 控制端显示完成的时间。两端的时钟用 ping/pong 对齐
  （和 NTP 一样的算法，取 RTT 最小的那次），不包括显示器自己的扫描和响应时间。
- **玻璃到玻璃。** 在被控端打开 `tools/latency-test.html`，在控制端通过 uulan 看它，用手机把两块屏幕拍进同一张
  照片，两个毫秒数之差就是包括显示器在内的真实延迟。
- **只收流不显示。** `uulan <IP> --password <密码> --headless --seconds 10` 打印帧率、延迟和丢包，
  加 `--dump 文件` 保存码流。Mac 上也能跑，用来单测网络和被控端。
- **注入丢包。** 设环境变量 `UULAN_DROP=5`，控制端随机丢掉 5% 的视频包，用来验证重传。
- **Windows 解码器对比。** `uulan.exe --decode-test 码流.h265 [--drop 30,31]` 用 Media Foundation 和自带解码器
  解同一段码流，逐像素比对，并打印解码耗时。
- **Windows 切屏压测。** `uulan.exe --host-switch-test [轮数] [毫秒]` 不连控制端，反复在各块屏之间开关流水线，
  结果写到 `%APPDATA%\uulan\switch-test.log`（要在交互桌面里运行，SSH 里抓不到屏幕）。

### 结果：Mac 被控，Windows 控制，日常使用

三天里 34 次会话，共 6.2 小时、70 万帧。Mac 走有线，会话中 RTT 最小值的中位数是 1.7 ms。
只统计「忙」的 0.5 秒窗口，即编码帧率达到目标的 80% 以上、屏幕在持续变化（滚动、视频、游戏）的时候。
全部是 HEVC。

| 流分辨率 | 帧率 | 窗口数 | 编码 | 采集 → 发出 | 采集 → 显示（平均） | 采集 → 显示（p95） | 解码 | 显示 |
|---|---|---|---|---|---|---|---|---|
| 约 2K（1800–2400 宽） | 100–144 | 4380 | 4.0 ms | 6.3 ms | 8.3 ms（p90 10.8） | 10.2 ms | 0.30 ms | 0.22 ms |
| 2560–3456 宽 | 72–100 | 172 | 6.3 ms | 9.7 ms | 12.8 ms（p90 20.2） | 16.6 ms | 0.36 ms | 0.22 ms |
| 4K 3840×2160 | 72–90 | 1189 | 11.9 ms | 13.7 ms | 16.0 ms（p90 21.4） | 20.5 ms | 0.31 ms | 0.19 ms |

表里都是各窗口数值的中位数。丢包：第一次发送时 0.31% 的包没到，NACK 补回之后只剩 224 帧（0.03%）
没能按时凑齐，共请求关键帧 156 次。

### 结果：Windows 被控，Mac 控制，短时测试

Mac 走 Wi-Fi。2560×1440：采集 145–198 fps，编码平均 4.0 ms，采集到发出 6.5 ms，Mac 上解码 0.5 ms，端到端 p95 15–30 ms。
切屏时新流水线约 85 ms 就绪（原来要等 260 ms 建采集设备、165 ms 开编码器，复用设备后分别是 1 ms 和 80 ms）。

### 结果：编码耗时（Mac mini M4，回环）

| 分辨率 / 编码 | 每帧 |
|---|---|
| 1080p H.264 | 5.6 ms |
| 1440p H.264 | 约 9 ms |
| 4K HEVC | 约 10.5 ms |
| 4K H.264 | 约 23 ms |

所以「自动」编码在 4K 及以上选 HEVC。码流用 ffmpeg 校验过：4K HEVC Main、H.264 High 都是 0 错误，没有 B 帧。

## 安装和使用

### 下载

在 [Releases](https://github.com/jizizr/uulan/releases) 下载：

- `uulan-macos-arm64.zip`：Apple 芯片的 Mac，macOS 14 以上。解压后把 `uulan.app` 拖进「应用程序」。
  这个包是 ad-hoc 签名，第一次打开会被拦，到「系统设置 → 隐私与安全性」里点「仍要打开」；
  或者在终端里执行 `xattr -dr com.apple.quarantine /Applications/uulan.app`。
- `uulan-windows-x64.exe`：Windows 10 / 11 x64，单文件，放哪儿都行。没有代码签名，SmartScreen 提示时点
  「更多信息 → 仍要运行」。
- `uulan-linux-x86_64.AppImage`：通用 Linux x86_64 AppImage（`chmod +x` 后直接运行）。
- `uulan-<版本>-1-x86_64.pkg.tar.zst`：Arch Linux 安装包，执行 `sudo pacman -U uulan-*.pkg.tar.zst` 安装。
  Linux 端运行时按需加载 GStreamer（VA-API / NVENC / NVDEC / 软件编解码）与 PulseAudio / PipeWire-Pulse；
  X11 下直接采集与注入键鼠，Wayland 下通过 `xdg-desktop-portal` 与 PipeWire 授权共享。

### 被控端

1. 打开 uulan，到「本机」页打开「允许被控」，页面上会显示设备名、IP 和密码。
2. **Mac**：在「系统设置 → 隐私与安全性」里给 uulan 打开「屏幕录制」和「辅助功能」（打开屏幕录制后要退出重开一次）。
   没有辅助功能权限就只能看、不能控。声音采集包含在屏幕录制权限里。
3. **Windows**：要控制以管理员身份运行的窗口（任务管理器、管理员终端、安装程序），uulan 自己也要以管理员身份运行，
   见限制第 4 条。
4. 防火墙放行 TCP 47800、UDP 47801（媒体）、UDP 47802（设备发现）。系统弹窗询问时选允许即可。

关掉主窗口后程序留在菜单栏 / 托盘里，仍然可以被连接。被控期间 Mac 的显示器不会因为闲置熄屏，
会话结束后恢复原来的设置。

### 控制端

1. 「设备」页会列出局域网里开着 uulan 的电脑，也可以直接输入 IP（非默认端口写成 `IP:端口`）。
2. 输入对方「本机」页上的密码，选分辨率、帧率、画质、编码，点连接。
3. 会话窗口的标题栏上有对方的名字、切屏标签和统计；全屏时顶部有一个贴边按钮，点开是工具面板。
   在会话里改设置会原地重连（约 0.3 s），窗口不关。

快捷键（Windows 上按住 `Ctrl+Alt+Shift`，Mac 上按住 `⌃⌥⇧`）：

| 键 | 作用 |
|---|---|
| F | 全屏 / 窗口 |
| G | 游戏模式（锁定鼠标，发相对位移） |
| O | 打开菜单 |
| T | 全屏时显示 / 隐藏贴边按钮。追求最低延迟时建议隐藏，悬浮层会让 Windows 退出独立翻转，多 1–2 帧 |
| S | 显示 / 隐藏统计 |
| M | 最小化，把键盘还给本机 |
| Q | 断开 |

Windows 控制 Mac 时默认 Ctrl 和 Win 互换，按 Windows 的习惯直接用：Ctrl → ⌘，Win → ⌃，Alt → ⌥。
会话窗口在前台时，Win 键、Alt+Tab 也会发给对方；Ctrl+Alt+Del 例外，用菜单里的「强制退出应用」。

### 命令行

带参数运行就不开主窗口，直接连接：

```bash
uulan 192.168.1.20 --password 123456 --res 4k --fps 120 --codec auto
```

常用参数：`--res native|4k|1944p|1800p|2k|1080p|720p`、`--width W --height H`、`--fps N`、`--bitrate KBPS`、
`--codec auto|h264|hevc`、`--display ID`、`--no-audio`、`--no-clipboard`、`--cursor-in-video`、`--fullscreen`、`--vsync`、
`--discover`（列出局域网里的被控端）、`--headless --seconds N --dump FILE`。没给 `--password` 时用主窗口里记住的密码。
完整说明见 `uulan --help`。

### 文件位置

| | macOS | Windows |
|---|---|---|
| 设置 | `~/Library/Application Support/uulan/config.json` | `%APPDATA%\uulan\config.json` |
| 日志 | `~/Library/Logs/uulan/host.log` | `%APPDATA%\uulan\host.log`、`client.log` |
| 遥测 | `~/Library/Logs/uulan/telemetry.jsonl` | 无 |

## 编译

需要 Rust stable。Mac 版还要 Xcode（Swift 5.9 以上、macOS 14 SDK，以及 Metal 编译器：新版 Xcode 要单独装，
`xcodebuild -downloadComponent MetalToolchain`）。

### macOS

```bash
tools/package-mac.sh
```

产出 `dist/uulan.app` 和裸二进制 `dist/uulan`。脚本会用钥匙串里第一个 Apple Development 或 Developer ID 证书签名，
也可以用 `UULAN_SIGN_ID` 指定。签名固定时，更新后不用重新授权屏幕录制和辅助功能；没有证书时退回 ad-hoc 签名，
每次更新都要重新授权。

### Windows（从 Mac 交叉编译）

```bash
rustup target add x86_64-pc-windows-gnu
```

```bash
cargo install cargo-zigbuild
```

另外装好 zig（0.17）。然后：

```bash
PATH=$PWD/tools/cross:$PATH cargo zigbuild --release --target x86_64-pc-windows-gnu -p uulan
```

产出 `target/x86_64-pc-windows-gnu/release/uulan.exe`。`tools/cross` 里的 `x86_64-w64-mingw32-windres` 把 windres
的调用转给 `zig rc`；GPUI 的 Windows 着色器已经预编译在 `third_party/gpui-pre-windows` 里，升级 GPUI 时用
`tools/cross` 里的脚本重新生成，见 [tools/cross/README.md](tools/cross/README.md)。

### Linux

```bash
# 打包通用 AppImage（产出 dist/uulan-linux-x86_64.AppImage）
tools/package-appimage.sh

# 在 Arch Linux 上构建 pacman 安装包（产出 dist/uulan-*.pkg.tar.zst）
tools/package-arch.sh
```

### 测试和 CI

```bash
cargo test --workspace
```

`.github/workflows/build.yml` 在每次推送和 PR 时跑测试，打包 Mac 版、交叉编译 Windows 版，并构建 Linux AppImage 与 Arch Linux 安装包；
推送 `v*` 标签（要和 `client/Cargo.toml` 里的版本一致）时把各平台产物发布到 Releases。

## 限制和已知问题

1. **不加密。** 密码、画面、输入、剪贴板都是明文。只在可信的局域网里用，不要做端口映射暴露到公网。
   记住的密码明文保存在设置文件里。
2. 同一时间只能有一个控制端。新的连上以后，旧的会收到「已被顶替」并断开。
3. 剪贴板只同步文本，不支持传文件。
4. **Windows 被控端碰到管理员窗口。** Windows 不允许普通权限的程序往管理员窗口里注入输入，这种窗口在前台时
   远程键鼠全部失效。以管理员身份运行 uulan 可以解决（用「最高权限」的计划任务启动就不会弹 UAC）。
   UAC 确认框和登录 / 锁屏界面在安全桌面上，管理员权限也控制不了，要装成系统服务才行，目前没做。
5. **自带的 HEVC 解码器** 只覆盖 uulan 被控端发出的码流：HEVC Main 8-bit 4:2:0、Annex B、无 B 帧。
   装了「HEVC 视频扩展」时仍然优先用 Media Foundation；设 `UULAN_FORCE_D3D11VA=1` 可以强制用自带的。
6. **Mac 走 Wi-Fi 时的周期性卡顿。** AWDL（隔空投送、AirPlay、接力用的点对点 Wi-Fi）在 5 GHz 固定用 149 信道
   （中国、美国；其他地区 44）。路由器在别的信道上时，Mac 的网卡每 524 ms 离开约 90 ms，画面成串丢包
   （100 Mbit/s 时 13%）。最好的办法是把路由器 5 GHz 设成 149 信道、80 MHz。改不了路由器时，运行一次
   `tools/awdl-permission.sh`（要输管理员密码，只放行 `ifconfig awdl0 down/up` 两条命令，`--remove` 撤销），
   之后会话走 Wi-Fi 时 uulan 会自动关掉 AWDL，结束后再打开。
7. Mac 版只在 Apple 芯片上测过。Windows ↔ Mac 两个方向都在用；Windows ↔ Windows、Mac ↔ Mac 协议上支持，测得少。
8. Releases 里的 Mac 包是 ad-hoc 签名，每次更新都要重新授权屏幕录制和辅助功能。自己用开发者证书编译可以避免。

## 许可

MIT，见 [LICENSE](LICENSE)。`third_party/gpui-pre-windows` 来自 [Zed](https://github.com/zed-industries/zed) 的 GPUI，
是 Apache-2.0，许可证在它的目录里。

## 社区

感谢 [LINUX DO](https://linux.do/) 社区。
