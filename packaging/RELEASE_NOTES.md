**DiskMount SFTP** mounts SFTP servers as drive letters, so you can manage their files directly in File Explorer.

## Install

1. Install **[WinFsp](https://winfsp.dev/rel/)** (free) with the default options.
2. Download **`DiskMountSFTP-{VERSION}-windows-x64.zip`** and extract it, or download the standalone **`diskmountsftp-{VERSION}-windows-x64.exe`**. No installer is needed.
3. Run it, click **+ Add server**, fill in the details, then click **Mount**.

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
| `DiskMountSFTP-{VERSION}-windows-x64.zip` | Portable package: the app, README and install notes |
| `diskmountsftp-{VERSION}-windows-x64.exe` | The app on its own |
| `SHA256SUMS.txt` | Checksums for verifying the downloads |
