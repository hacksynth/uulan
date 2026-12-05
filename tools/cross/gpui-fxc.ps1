$fxc = 'C:\Program Files (x86)\Windows Kits\10\bin\10.0.22621.0\x64\fxc.exe'
$src = "$env:TEMP\gpui-src\shaders.hlsl"
$out = "$env:TEMP\gpui-shaders-out"
New-Item -ItemType Directory -Force $out | Out-Null
foreach ($m in 'quad','opaque_quad','shadow','path_tile','underline','monochrome_sprite','subpixel_sprite','polychrome_sprite') {
  foreach ($k in @(@('vertex','vs','VERTEX'), @('fragment','ps','FRAGMENT'))) {
    $name = "$($m.ToUpper())_$($k[2])_BYTES"
    & $fxc /nologo /T "$($k[1])_4_1" /E "${m}_$($k[0])" /Fh "$out\${m}_$($k[1]).h" /Vn $name /O3 $src | Out-Null
    if ($LASTEXITCODE -ne 0) { "FAIL $m $($k[0])"; exit 1 }
  }
}
"ok " + (Get-ChildItem $out).Count
