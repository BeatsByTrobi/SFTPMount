# DiskMount SFTP

Mount SFTP servers as drive letters in Windows and manage their files directly
in File Explorer. It is a native Rust app with a [GPUI](https://www.gpui.rs/) interface
and a [WinFsp](https://winfsp.dev/) file-system driver.

* Add any number of servers, each with its own drive letter (or the first free one).
* Password or private-key login (OpenSSH and PuTTY `.ppk` keys, with passphrase).
* Passwords and key passphrases are kept in the **Windows Credential Manager**,
  never in the settings file.
* The server's host key is pinned on first connection, and a changed key blocks the
  connection.
* The drive reconnects by itself after a network drop or sleep.
* Read-only mode, network-drive mode, and mount-at-startup options.

## Built to stay out of the way

The goal is that a mounted drive never makes the PC stutter:

| What | How |
| --- | --- |
| **Idle CPU ≈ 0%** | GPUI only redraws when something changes. Mount events arrive over a channel, so nothing polls or animates. |
| **Small thread budget** | Everything runs on one shared 2-thread async runtime, plus 4 WinFsp worker threads per drive. |
| **One connection per server** | All file operations share a single SSH connection. SFTP requests are multiplexed by id, so there's no connection pool to keep alive. |
| **Few network round trips** | Metadata is cached for a few seconds, including "file not found". Explorer constantly probes for `desktop.ini`, `thumbs.db` and similar files, and those probes are answered from the cache. |
| **Kernel-side caching** | The Windows cache manager may hold file data and attributes, so re-reads come from RAM. Cached data is flushed and dropped when the last handle closes, so the next open sees server-side changes. |
| **Lazy file handles** | Explorer opens files just to read their attributes. The remote file is only opened on the first real read or write. |
| **Fast transfers** | Large reads and writes are split into chunks that are all in flight at once, which hides network latency. |
| **Network-drive mode** (default) | Windows treats the drive as remote storage. For example, scheduled Defender scans skip network drives by default. |
| **Lean binary** | Pure-Rust SSH (`russh` with `ring`). No OpenSSL and no bundled browser engine. |

## Requirements

* Windows 10 or 11 (x64).
* **[WinFsp](https://winfsp.dev/)**, the file-system driver that makes the drive
  letters work. The setup installs it for you. With the portable zip or exe, install it
  yourself from [winfsp.dev/rel](https://winfsp.dev/rel/). Without it the app starts,
  but shows a banner and cannot mount.

## Download

Get the latest version from the
[Releases page](https://github.com/BeatsByTrobi/SFTPMount/releases):

* **`DiskMountSFTP-<version>-setup-windows-x64.exe`** (recommended): one installer for
  the app and WinFsp. It adds a Start menu entry and an uninstaller. Uninstalling leaves
  WinFsp in place, because other programs may use it; remove it separately under
  *Installed apps* if you want.
* The portable zip, or the standalone `.exe`, if you don't want an installer.

`SHA256SUMS.txt` lets you verify the downloads.

## Usage

1. Start **DiskMount SFTP** from the Start menu (or run `diskmountsftp.exe`).
2. Click **+ Add server** and fill in host, port, username and password (or pick
   *Private key* and enter the key file path).
3. Optionally set a drive letter (for example `S`) and a remote folder. Empty means
   the first free letter, counting down from Z, and your home directory.
4. Click **Mount**. The drive appears in Explorer. **Open in Explorer** jumps to it.
5. Click **Unmount** to disconnect. Closing the app unmounts every drive.

Settings are stored in `%APPDATA%\DiskMountSFTP\servers.json`, and a log is written to
`%APPDATA%\DiskMountSFTP\diskmountsftp.log`. Set `DISKMOUNTSFTP_LOG=debug` for more detail.
`cache_ttl_secs` in the settings file (default 10) controls how long remote metadata
is cached.

## Building

Build on Windows with Rust (stable), the Visual Studio C++ build tools (which include the
Windows SDK; GPUI's release build uses its `fxc.exe` shader compiler), and LLVM
(bindgen needs `libclang`):

```powershell
winget install Rustlang.Rustup LLVM.LLVM
winget install Microsoft.VisualStudio.2022.BuildTools --override "--add Microsoft.VisualStudio.Workload.VCTools --includeRecommended --passive"
$env:LIBCLANG_PATH = "C:\Program Files\LLVM\bin"
cargo build --release
# -> target\release\diskmountsftp.exe
```

Every push is also built on Windows by GitHub Actions. The workflow builds the setup,
installs it on the runner, checks that the installed app loads WinFsp, and attaches the
`.exe` and the setup to the run as artifacts.

### The installer

`packaging/installer.iss` is an [Inno Setup 6](https://jrsoftware.org/isinfo.php)
script. `packaging/build-installer.ps1` downloads the pinned WinFsp MSI, checks its
SHA256 and compiles the setup (it installs Inno Setup with Chocolatey if needed):

```powershell
./packaging/build-installer.ps1 -Version 0.1.2 -Exe target/release/diskmountsftp.exe -OutDir dist
```

To bundle a newer WinFsp, update the version, file name and hash at the top of that
script, and the version in `packaging/THIRD-PARTY-NOTICES.txt`.

### Making a release

Bump `version` in `Cargo.toml`, merge, then either push a tag (`git tag v0.2.0 && git push
origin v0.2.0`) or run the **release** workflow from the Actions tab with that version.
The workflow builds on Windows, runs the tests, builds and test-installs the setup, and
publishes a GitHub release with the setup, the zip, the standalone `.exe` and
`SHA256SUMS.txt`. A tag with a suffix, such as
`v0.2.0-beta.1`, becomes a pre-release.

### Cross-compiling from Linux

`cargo xwin` can type-check and build **debug** Windows binaries from Linux. Release
builds need `fxc.exe` and therefore a Windows machine, or the CI artifact.

```sh
rustup target add x86_64-pc-windows-msvc
cargo install cargo-xwin
cargo xwin build --target x86_64-pc-windows-msvc
```

### Tests

```sh
cargo test                       # unit tests
# Live SFTP tests against a real server:
DMS_TEST_HOST=127.0.0.1 DMS_TEST_PORT=22 DMS_TEST_USER=me DMS_TEST_PASSWORD=secret \
  cargo test -- --ignored
```

## Code layout

| File | Purpose |
| --- | --- |
| `src/remote.rs` | SSH/SFTP client: auth, host-key pinning, reconnect, pipelined I/O |
| `src/cache.rs` | Metadata cache, including negative entries |
| `src/fs.rs` | WinFsp file system (Windows only) |
| `src/mount.rs` | Mount manager: runtime, drive letters, mount/unmount lifecycle |
| `src/secrets.rs` | Windows Credential Manager storage |
| `src/config.rs` | Server profiles (`servers.json`) |
| `src/ui/` | GPUI window and text input widget |

## License

MIT, see [LICENSE](LICENSE). The setup bundles WinFsp, which is GPLv3 with a FLOSS
exception; see [packaging/THIRD-PARTY-NOTICES.txt](packaging/THIRD-PARTY-NOTICES.txt).

## Limitations

* SFTP has no Windows ACLs. Permissions are enforced by the server, and Explorer
  shows everyone as having full access.
* Files modified on the server while a file is open in Windows may show stale data
  until it is closed, as with other network file systems.
* Symlinks are shown as the file or folder they point to.
