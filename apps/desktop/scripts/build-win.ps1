# Builds dist-win\MeshDrop-Setup-<version>.exe, the Windows 11 installer (x64). Run on Windows:
#   pnpm --filter @meshdrop/desktop dist:win
# electron-builder works in a scratch directory, like build-deb.sh.
# The Rust engine: built here when this PC has Rust (rustup.rs, with the Visual Studio C++ build tools), else
# build\core-win as scripts/build-core-win.sh left it on Linux. Without either, the TypeScript engine runs.
$ErrorActionPreference = 'Stop'
Set-Location (Join-Path $PSScriptRoot '..')
$core = Join-Path $PWD 'build\core-win'
if (Get-Command cargo -ErrorAction SilentlyContinue) {
  $target = Join-Path $PWD '..\..\packages\core-rs\target'
  cargo build --release --manifest-path ..\..\packages\core-rs\Cargo.toml --target-dir $target
  if ($LASTEXITCODE -ne 0) { throw 'building the Rust engine failed' }
  New-Item -ItemType Directory -Force $core | Out-Null
  Copy-Item (Join-Path $target 'release\meshdrop_core.dll') (Join-Path $core 'meshdrop_core.node') -Force
  Copy-Item (Join-Path $target 'release\meshdrop.exe') $core -Force
} elseif (-not (Test-Path (Join-Path $core 'meshdrop_core.node'))) {
  Write-Warning 'No Rust engine in build\core-win and no cargo here: this installer runs the TypeScript engine.'
}
pnpm build
if ($LASTEXITCODE -ne 0) { throw 'pnpm build failed' }
$out = Join-Path ([IO.Path]::GetTempPath()) ("meshdrop-win-" + [Guid]::NewGuid().ToString('N').Substring(0, 8))
try {
  pnpm exec electron-builder --win nsis --x64 --config electron-builder.yml --publish never "-c.directories.output=$out"
  if ($LASTEXITCODE -ne 0) { throw 'electron-builder failed' }
  New-Item -ItemType Directory -Force dist-win | Out-Null
  Copy-Item (Join-Path $out '*.exe') dist-win -Force
  Get-ChildItem dist-win\*.exe | Format-Table Name, Length -AutoSize
} finally {
  Remove-Item -Recurse -Force $out -ErrorAction SilentlyContinue
}
