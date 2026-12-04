**DiskMount SFTP** mounts SFTP servers as drive letters, so you can manage their files directly in File Explorer.

## Install

1. Download and run **`DiskMountSFTP-{VERSION}-setup-windows-x64.exe`**. It installs the app and the **[WinFsp](https://winfsp.dev/)** file-system driver it needs, so there is nothing else to install. If WinFsp is already installed, the setup leaves it as is.
2. Start **DiskMount SFTP** from the Start menu, click **+ Add server**, fill in the details, then click **Mount**.

Prefer no installer? Use the portable zip or the standalone exe, and install [WinFsp](https://winfsp.dev/rel/) yourself.

Requires Windows 10 or 11, 64-bit. If something goes wrong, please attach `%APPDATA%\DiskMountSFTP\diskmountsftp.log` to your report.

## Features

- Mount any number of SFTP servers, each on its own drive letter (or the first free one).
- Password, keyboard-interactive or private-key login (OpenSSH and PuTTY `.ppk` keys, with passphrase).
- Passwords are stored in the Windows Credential Manager, not in the settings file.
- The server's host key is pinned on first connection, and a changed key blocks the connection.
- The drive reconnects automatically after a network drop or sleep.
- Options: read-only, show as network drive, mount at startup.
- Light on resources: the window only redraws when something changes, each server uses one SSH connection, and metadata is cached briefly so Explorer's constant file probing stays off the network.

## Files

| File | What it is |
| --- | --- |
| `DiskMountSFTP-{VERSION}-setup-windows-x64.exe` | **Installer** (recommended): the app plus WinFsp |
| `DiskMountSFTP-{VERSION}-windows-x64.zip` | Portable package: the app, README and install notes (WinFsp not included) |
| `diskmountsftp-{VERSION}-windows-x64.exe` | The app on its own (WinFsp not included) |
| `SHA256SUMS.txt` | Checksums for verifying the downloads |

WinFsp is made by Bill Zissimopoulos and licensed under GPLv3 with a FLOSS exception; the setup includes it unmodified. See `THIRD-PARTY-NOTICES.txt`.
