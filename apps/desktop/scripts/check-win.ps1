# Installs dist-win\MeshDrop-Setup-*.exe on this PC, starts MeshDrop in its test mode (own folder and ports) and sends
# it a folder with the installed meshdrop command. The release workflow runs it on a throwaway Windows PC.
$ErrorActionPreference = 'Stop'
Set-Location (Join-Path $PSScriptRoot '..')
function Check($what, $ok) { if (-not $ok) { throw "FAILED: $what" }; Write-Host "ok  $what" }

$setup = (Get-ChildItem dist-win\*.exe | Select-Object -First 1).FullName
$p = Start-Process $setup -ArgumentList '/S' -Wait -PassThru
Check 'the installer ends without an error' ($p.ExitCode -eq 0)
$dir = Join-Path $env:ProgramFiles 'MeshDrop'
$cmd = Join-Path $dir 'bin\meshdrop.cmd'
Check 'the engine is installed' ((Test-Path "$dir\resources\core\meshdrop_core.node") -and (Test-Path "$dir\resources\core\meshdrop.exe"))
Check 'the firewall lets both programs in' (@(Get-NetFirewallRule -DisplayName 'MeshDrop').Count -eq 2)
Check 'meshdrop is on PATH' ([Environment]::GetEnvironmentVariable('Path', 'Machine') -like '*MeshDrop\bin*')

$t = Join-Path ([IO.Path]::GetTempPath()) ('meshdrop-check-' + [Guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory -Force "$t\src\in ner\deep" | Out-Null
Set-Content "$t\src\a.txt" 'hello'
$bytes = New-Object byte[] 9000000; (New-Object Random).NextBytes($bytes)
[IO.File]::WriteAllBytes("$t\src\in ner\deep\big $([char]0xfc).bin", $bytes)

# the app
$env:MESHDROP_TEST = '1'; $env:MESHDROP_HOME = "$t\app"; $env:MESHDROP_INBOX = "$t\inbox"; $env:MESHDROP_PORT = '54341'
$env:MESHDROP_INGRESS_PORT = '0'; $env:MESHDROP_GUEST_PORT = '0'; $env:MESHDROP_TEST_INPUT_LOG = "$t\input.log"
$app = Start-Process "$dir\MeshDrop.exe" -ArgumentList '--disable-gpu', "--user-data-dir=$t\data" -PassThru
try {
  $up = $false
  foreach ($i in 1..60) { if (Get-NetTCPConnection -LocalPort 54341 -State Listen -ErrorAction SilentlyContinue) { $up = $true; break }; Start-Sleep 1 }
  Check 'the app starts and listens' $up
  $with = Get-Process MeshDrop | Where-Object { $_.Modules.ModuleName -contains 'meshdrop_core.node' }
  Check 'the app runs on the Rust engine' ([bool]$with)

  # the command line, as another device
  Remove-Item Env:MESHDROP_HOME, Env:MESHDROP_INBOX, Env:MESHDROP_PORT
  $me = '--home', "$t\cli", '--port', '54342', '--alias', 'cli'
  $listen = Start-Process "$dir\resources\core\meshdrop.exe" -ArgumentList (@('listen', '--no-discovery', '--inbox', "$t\cli-in") + $me) -PassThru -WindowStyle Hidden
  Start-Sleep 3
  & $cmd pair 127.0.0.1:54342 cli --home "$t\app"
  Check 'the app''s side pairs' ($LASTEXITCODE -eq 0)
  Stop-Process $listen; Start-Sleep 1
  & $cmd pair 127.0.0.1:54341 app @me
  Check 'the command line pairs over IPv4' ($LASTEXITCODE -eq 0)
  & $cmd send all "$t\src" @me
  Check 'the folder is sent' ($LASTEXITCODE -eq 0)
  foreach ($f in Get-ChildItem "$t\src" -Recurse -File) {
    $there = $f.FullName.Replace("$t\src", "$t\inbox\src")
    Check "received unchanged: $($f.Name)" ((Get-FileHash $f.FullName).Hash -eq (Get-FileHash -LiteralPath $there).Hash)
  }
} finally {
  Get-Process MeshDrop, meshdrop -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
}
$p = Start-Process "$dir\Uninstall MeshDrop.exe" -ArgumentList '/S' -Wait -PassThru
foreach ($i in 1..30) { if (-not (Test-Path "$dir\MeshDrop.exe")) { break }; Start-Sleep 1 }
Check 'the uninstaller removes it' (-not (Test-Path "$dir\MeshDrop.exe"))
Check 'the firewall rules are gone' (-not (Get-NetFirewallRule -DisplayName 'MeshDrop' -ErrorAction SilentlyContinue))
