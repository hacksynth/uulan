# 从 Mac 交叉编译 Windows 版（GPUI）

```bash
PATH=$PWD/tools/cross:$PATH cargo zigbuild --release --target x86_64-pc-windows-gnu -p uulan
```

需要 zig（0.17）和 `cargo install cargo-zigbuild`。

- `x86_64-w64-mingw32-windres`：GNU windres 垫片，转成 `zig rc` 调用（gpui 的 `windows-manifest` 特性用
  embed_resource 嵌入 manifest，需要资源编译器）。
- Cargo.toml 需要 `[patch.crates-io] gpui-pre-windows = { path = "third_party/gpui-pre-windows" }`（预编译着色器，见那里的 UULAN.md）。
- `gpui-fxc.ps1` / `gpui-shaders-to-rs.py`：升级 GPUI 时重新生成着色器字节码。
