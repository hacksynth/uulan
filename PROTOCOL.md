# uulan 协议 v2

局域网专用，不做打洞。所有整数都是**小端**。字符串 `str8` = `u8 长度 + UTF-8 字节`。

- 被控端（macOS）监听 TCP `PORT`（默认 47800）、UDP `PORT+1`（媒体）和 UDP `PORT+2`（设备发现）。
- TCP 走控制和"必须可靠"的数据（按键、鼠标按键、滚轮、光标形状、剪贴板）。
- UDP 走视频、音频、鼠标移动、NACK、时钟同步。
- v2 和 v1 不兼容：版本不一致时 HelloAck 返回 status=2。

## TCP 帧

```
u32 len   // 后面 type + payload 的字节数（≤ 1 MiB）
u8  type
...payload
```

| type | 方向 | 内容 |
|---|---|---|
| 0x01 Hello | C→H | u16 version(=2), u16 width, u16 height（0×0 = 原生分辨率）, u16 fps, u32 bitrate_kbps, u8 codec(0=H264,1=HEVC), u8 flags, u32 display_id（0 = 主显示器）, u16 pw_len, pw(utf8)，可选尾部：u16 viewport_w, u16 viewport_h（原地重连时窗口画面区的物理像素，被控端直接按这个大小开流；旧端忽略） |
| 0x02 HelloAck | H→C | u8 status(0 ok,1 密码错,2 版本不符,3 无法开始采集)；status≠0 时只有这一个字节。成功时接着：u32 token, u16 udp_port, u16 width, u16 height, u16 fps, u32 bitrate_kbps, u8 codec, u8 granted_flags, u32 display_id, 显示器列表, str8 host_name |
| 0x03 Key | C→H | u16 scancode（PC Set-1，扩展键高字节 0xE0，如 0xE04B=←）, u8 flags(bit0=按下, bit1=自动重复) |
| 0x04 MouseButton | C→H | u8 button(0左 1右 2中 3X1 4X2), u8 flags(bit0=按下, bit1=在当前位置按，忽略 x/y——游戏模式), u16 x, u16 y（0..65535 归一化） |
| 0x05 Scroll | C→H | i16 dx, i16 dy（单位 1/120 格，dy>0 向上） |
| 0x06 RequestKeyframe | C→H | 空 |
| 0x07 CursorShape | H→C | u32 id, u16 hot_x, u16 hot_y, u16 w, u16 h, w*h*4 字节 BGRA（非预乘） |
| 0x08 CursorSet | H→C | u32 id（之前发过的形状） |
| 0x09 ReleaseAll | C→H | 空（失焦时释放所有按键） |
| 0x0A Clipboard | 双向 | u8 format(0=UTF-8 文本), 内容字节（换行用 `\n`） |
| 0x0B Bye | H→C | u8 reason（1=被另一台控制端顶替，2=在 Mac 上断开）；随后关闭连接。客户端据此决定是否自动重连 |
| 0x0C StreamTargets | H→C | 12 字节小端（协商 `F_TELEMETRY` 时发送）：`u8 schema(=1), u8 reason(0=init,1=encode,2=decode,3=network,4=probe,5=rollback), u16 fps, u32 kbps, u32 revision` |

Hello flags / granted_flags：bit0 光标画进视频，bit1 声音，bit2 剪贴板，bit3 (`0x08`, `F_TELEMETRY`) 分阶段延迟遥测与自适应流控。granted_flags 是被控端实际开启的功能（向后兼容旧端：旧端忽略未知 bit）。

显示器列表：`u8 count`，每项 `u32 id, u16 width, u16 height（像素）, u8 is_main, str8 name`。

被控端同一时间只服务一个控制端：新连接通过密码校验后，旧会话收到 Bye(1) 并被关闭；密码错误的连接不影响当前会话。

## UDP 媒体包（PORT+1）

公共头 8 字节：`u16 magic(0x4C53) | u8 type | u8 flags | u32 token`。token 来自 HelloAck，被控端只接受 TCP 已认证那台机器的 IP。

| type | 方向 | 头之后的内容 |
|---|---|---|
| 0x10 Video | H→C | u32 frame_id, u16 idx, u16 count, u64 capture_us（被控端时钟）, payload ≤ 1376 字节；flags bit0=关键帧 |
| 0x11 Hello | C→H | u32 last_frame_id（也作保活，告诉被控端 UDP 回包地址） |
| 0x12 MouseMove | C→H | u32 seq, u16 x, u16 y（绝对位置，0..65535） |
| 0x13 Nack | C→H | u32 frame_id, u16 n, n×u16 idx（n=0 表示整帧重发） |
| 0x14 Ping | C→H | u64 client_us |
| 0x15 Pong | H→C | 协商 `F_TELEMETRY` 时为 24 字节：`u64 client_us, u64 host_recv_us, u64 host_send_us`（收包后立即记 `host_recv_us`，非阻塞 `sendto` 前记 `host_send_us`）；否则向后兼容 16 字节：`u64 client_us, u64 host_us` |
| 0x16 Heartbeat | H→C | u32 last_frame_id（静止画面时约每 20ms 一次，用来发现丢了尾帧） |
| 0x17 MouseRelative | C→H | u32 seq, i16 dx, i16 dy（游戏模式的原始鼠标位移，不按 seq 丢弃） |
| 0x18 Audio | H→C | u32 seq, u64 capture_us, u32 sample_rate, u8 channels, u16 frames, 之后是 s16le 交错 PCM；目前固定 48 kHz 立体声，每包 240 帧（5 ms） |
| 0x19 Telemetry | C→H | 协商 `F_TELEMETRY` 时每 500ms 发送：schema 2 为 112 字节小端（schema 1 为 104 字节，被控端两种都接受）：见下表 |

### UDP `0x19` Telemetry 载荷（schema 2：112 字节小端）

所有时长单位为微秒（`0` 表示本周期无样本），所有计数均为 `u32` 累计值（被控端用无符号回绕减法 `new &- old` 计算增量，忽略乱序 `seq`）：

| 偏移 | 类型 | 字段 | 说明 |
|---|---|---|---|
| `0..1` | `u8` | `schema` | `2`（`1` = 没有最后两个字段） |
| `1..2` | `u8` | `flags` | `bit0=clock_valid`, `bit1=vsync`, `bit2=tearing` |
| `2..4` | `u16` | `interval_ms` | 统计周期长度（ms） |
| `4..8` | `u32` | `seq` | 单调递增序号 |
| `8..12` | `u32` | `last_frame_id` | 最近收到的帧号 |
| `12..20` | `u32×2` | `rtt_min_us`, `rtt_p95_us` | RTT 最小值与 p95 |
| `20..28` | `u32×2` | `cap_to_rx_avg_us`, `cap_to_rx_p95_us` | 采集（同步后）→ 首包到达（仅无 NACK 帧） |
| `28..36` | `u32×2` | `reasm_avg_us`, `reasm_p95_us` | 首包到达 → 整帧重组完成 |
| `36..44` | `u32×2` | `queue_avg_us`, `queue_p95_us` | 入解码队列 → 开始解码 |
| `44..52` | `u32×2` | `decode_avg_us`, `decode_p95_us` | MFT 解码耗时（按 `GetSampleTime` 精确配对） |
| `52..60` | `u32×2` | `present_avg_us`, `present_p95_us` | Blt + Present 耗时 |
| `60..68` | `u32×2` | `e2e_avg_us`, `e2e_p95_us` | 采集（同步后）→ Present 完成 |
| `68..76` | `u32×2` | `frames_rx`, `frames_rendered` | 累计收齐帧数、已呈现帧数 |
| `76..84` | `u32×2` | `drops_net`, `drops_decode` | 累计网络丢帧、解码/队列丢帧 |
| `84..92` | `u32×2` | `nacks_sent`, `keyframe_reqs` | 累计 NACK 发送数、关键帧请求数 |
| `92..100` | `u32×2` | `pkts_expected`, `pkts_missing_orig` | 累计期望分片数、首次检测缺失分片数 |
| `100..104` | `u16×2` | `mft_queued_max`, `decode_queue_max` | 周期内 MFT 内部滞留峰值、通道队列峰值 |
| `104..112` | `u32×2` | `pkts_expected_big`, `pkts_missing_big` | 同上两个计数，只统计 >48 分片的大帧（schema 2） |

"丢失"只在分片确实丢了时才计：同一帧后面的分片已经到了至少一个 tick（空洞）、更新的帧已经开始到达、或这一帧停止进展 `max(2×RTT, 3ms)`。
还在路上的分片不算丢失，也不会被 NACK（大帧按节奏发送要好几毫秒，之前 3 ms 就 NACK 整帧剩余部分，会把流量翻倍并把丢包率夸大到 50–80%）。
"更新的帧已经开始到达"不适用于正在补发的帧（补发包排在新帧后面陆续到）。

**Wi-Fi 断流**：Mac 的 Wi-Fi 网卡约每 512 TU（524 ms）离开 AP 信道约 90 ms（AWDL；AP 在 DFS 信道时尤其明显），
这期间什么都收不到，控制端自己的 NACK 也卡在网卡队列里；AP 只给它缓存约 200 KB，超过 ~15 Mbit/s 就每次丢一段。
所以两个控制端的 NACK 重试和放弃超时都按"链路存活时间"计：收包间隔里最多只算 2 ms，断流期间计时器几乎不走，
不会因为断流重复 NACK、放弃帧、再请求关键帧。重试间隔取 `max(2×RTT, 4ms, 1.5×补发耗时峰值)`（≤60 ms），
放弃超时至少留两次补发的时间。被控端对 5 ms 内重复请求的同一分片不再重发（Windows 被控端）。

**码率自适应（Windows 被控端）**：协商 `F_TELEMETRY` 时控制端每 50 ms ping 一次，被控端看每份遥测的 `rtt_min_us`
与最近 20 s 最小值之差（排队时延）：>10 ms（或 rtt_min >25 ms，或连续两份丢包 >30%）降 20%，之后 1 s 内不再降；
排队 <4 ms 连续两份、且实际用了目标的 60% 以上才升 15%（接近上次降速前的水平时升 4%）。断流只抬高部分 RTT、
不抬高最小值，所以不会被当成拥塞；起始码率不超过 100 Mbit/s，`StreamTargets`（reason 3）通知新目标。

一帧视频 = 一个 H.264/HEVC Annex-B 访问单元。关键帧前面带 SPS/PPS(/VPS)。frame_id 连续递增。
音频不重传：丢一包就是 5 ms 的静音，客户端只保留约 20–40 ms 的缓冲。

## 设备发现（UDP PORT+2）

客户端向各网卡的广播地址（以及 127.0.0.1）发：

| type | 方向 | 头之后的内容 |
|---|---|---|
| 0x30 DiscoverRequest | C→H | u16 version（token 填 0） |
| 0x31 DiscoverReply | H→C（单播回发送方） | u16 version, u16 tcp_port, str8 name, 显示器列表 |

客户端也会对已知 IP 单播发 DiscoverRequest，在连接前拿到显示器原生尺寸（用于选编码和估算码率）。

## 丢包恢复

1. 客户端发现分片确实丢了（见上：空洞、被更新的帧超越、或停止进展），就 NACK 这些分片；同一分片 `max(2×RTT, 4ms)` 内不重复 NACK。被控端从最近 32 帧的历史里重发（只重发已经发出过的分片）。
2. 队头帧**停止进展**（最后一个分片到达后，普通 P 帧 `clamp(3×RTT + 15ms, 20ms, 35ms)`；关键帧或 `>80` 分片大帧 `clamp(4×RTT + 30ms, 40ms, 60ms)`）或从第一个分片起超过 400 ms 仍未补齐：丢掉它，丢掉后续非关键帧，通过 TCP 请求关键帧（若有更新的完整关键帧已到达则立即跳转）。还在按节奏到达的大帧不会被丢。
3. 被控端发送节奏（默认 750 Mbit/s，100–900 自适应）：每秒根据 schema 2 的大帧/小帧丢包率调整，大帧丢包 >2% 且明显高于小帧时降 30%，3 秒无丢包且距上次降速 15 秒后升 15%。节奏降到 100 Mbit/s 仍丢包、或丢包是随机的，才允许码率控制器以网络原因降码率。
4. 局域网 RTT 约 1ms，NACK 一般 2~5ms 内就补齐，所以不做 FEC。

## 编码模式（被控端）

- ≤ 2560×1600 的 H.264：VideoToolbox 低延迟码控（`EnableLowLatencyRateControl`）。
- HEVC 或更大的分辨率：普通实时会话，每编一帧立刻 `CompleteFrames` 冲出（否则会缓冲约 46 ms）。
  4K 下硬件 H.264 编码比 HEVC 慢得多，所以客户端"自动"编码在 4K 时选 HEVC。
