# gpui-pre-windows 0.3.15（uulan 补丁版）

来源：crates.io `gpui-pre-windows` 0.3.15（Zed `gpui_windows`，zed@a36d485），只改了 `build.rs` 开头一段，
新增 `precompiled/shaders_bytes.rs`。

原因：release 构建要把 `src/shaders.hlsl` 用 fxc.exe 预编译成字节码，原 build.rs 只在**构建机**是 Windows
时才编译，从 Mac 交叉编译会找不到 `OUT_DIR/shaders_bytes.rs`。补丁让非 Windows 构建机直接拷贝预编译结果。

升级 gpui-kit / gpui-pre 时必须同步：
1. 用新版本的 crate 替换本目录（保留 build.rs 补丁和本文件）；
2. 把新 `src/shaders.hlsl` 和 `src/alpha_correction.hlsl` 拷到一台装了 Windows SDK 的电脑的 `%TEMP%\gpui-src\`，
   运行 `tools/cross/gpui-fxc.ps1`（只调用 Windows SDK 的 fxc.exe，输出到 `%TEMP%\gpui-shaders-out`）；
3. 把 16 个 `.h` 拷回来，`python3 -I tools/cross/gpui-shaders-to-rs.py <目录> third_party/gpui-pre-windows/precompiled/shaders_bytes.rs`。
