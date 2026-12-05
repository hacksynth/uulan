"""Turn the fxc /Fh headers made by gpui-fxc.ps1 into third_party/gpui-pre-windows/precompiled/shaders_bytes.rs
(the same text gpui-pre-windows' build.rs writes when it runs on Windows).
usage: python3 -I gpui-shaders-to-rs.py <dir with *_vs.h/*_ps.h> <output .rs>"""
import os, sys

src, dst = sys.argv[1], sys.argv[2]
mods = ["quad", "opaque_quad", "shadow", "path_tile", "underline", "monochrome_sprite", "subpixel_sprite", "polychrome_sprite"]
out = []
for m in mods:
    for suf, kind in (("vs", "VERTEX"), ("ps", "FRAGMENT")):
        h = open(os.path.join(src, f"{m}_{suf}.h"), encoding="latin-1").read()
        g = h[h.index("const BYTE"):]
        body = g[g.index("=") + 1:].strip()
        out.append(f"const {m.upper()}_{kind}_BYTES: &[u8] = &{body.replace('{', '[').replace('}', ']')}\n")
open(dst, "w").write("".join(out))
print(f"{len(out)} shaders -> {dst}")
