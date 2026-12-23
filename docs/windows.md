# MeshDrop on Windows 11: the Rust engine

The Windows installer carries the Rust engine (`resources\core\meshdrop_core.node`) and the Rust command line
(`resources\core\meshdrop.exe`). If the engine does not load, MeshDrop runs the TypeScript engine instead.

## Build

**The engine and the command line, on Linux** (into `apps/desktop/build/core-win`):

```bash
sudo apt install gcc-mingw-w64-x86-64         # once, and: rustup target add x86_64-pc-windows-gnu
bash apps/desktop/scripts/build-core-win.sh
```

**The installer, on Windows**, in a copy of the project of its own (`node_modules` from Linux do not work there):

```powershell
pnpm install
pnpm --filter @meshdrop/desktop dist:win      # apps\desktop\dist-win\MeshDrop-Setup-<version>.exe
```

`dist:win` builds the engine too when the computer has Rust with the Visual Studio C++ build tools. Otherwise it takes
`apps\desktop\build\core-win` as Linux left it, so copy that folder along.

`apps/desktop/scripts/build-win.sh` makes the installer on Linux instead, but only on a computer that already has Wine.
MeshDrop's own PC does not and will not have it.

## What was tried in Wine

With the Windows Electron as Node and the Windows engine: the engine tests of `packages/core/test` (`engine*`, `rust-*`),
the core's own tests, the calls of the app for settings, the Drive queue, cut files and watched folders, and
`meshdrop.exe` against the Linux command line in both directions. The installer ran, the installed app opened on the Rust
engine, paired with a Linux PC and received a folder from it unchanged, and the uninstaller removed it.

Six tests cannot pass there: three need the `openssl` program, three send Unix signals that Windows does not have.

Wine could not show these, so they need Windows 11:

- the app's window and tray in daily use, the firewall rules, `meshdrop` on PATH and the terminal's Ctrl+C
- changes in a subfolder of a watched folder (Wine reports only those at the top)
- the internet link with an own domain name (its test needs `openssl`)
- Google Drive with a real account

## Before the first try

Shut Linux and Windows down fully when you change between them (in Windows: hold Shift and click Shut down). With
Windows' fast startup the shared drive stays half open, and files written from the other system can be lost.

## Check on Windows 11

1. Which engine runs. In a new terminal:

   ```powershell
   meshdrop id
   $env:ELECTRON_RUN_AS_NODE = 1
   & "$env:ProgramFiles\MeshDrop\MeshDrop.exe" -e "const m=require(process.env.ProgramFiles+'/MeshDrop/resources/core/meshdrop_core.node'); console.log(Object.keys(m))"
   Remove-Item Env:ELECTRON_RUN_AS_NODE
   ```

   The last command prints `[ 'call', 'callAsync', 'onEvent' ]` when the engine loads.
2. The PC keeps its name and its paired devices after the update.
3. Send a file and a folder in both directions, one of them larger than 1 GB. Open a received file with its button.
4. Browse the PC's files from a phone, and a phone's files from the PC. Copy one in each direction.
5. Sync a folder: change, rename and delete a file on each side.
6. Google Drive: sign in, upload a folder, turn on Live Sync, cut and paste a file.
7. A guest link, an internet link and a watch party.
8. `meshdrop peers`, `meshdrop send` and `meshdrop listen` (ended with Ctrl+C) in a terminal.
9. Quit MeshDrop from the tray and start it again.

If something fails, start MeshDrop with the old engine and compare:

```powershell
$env:MESHDROP_ENGINE = 'ts'
& "$env:ProgramFiles\MeshDrop\MeshDrop.exe"
```

## Tests on Windows

```powershell
cd packages\core-rs
cargo test
```
