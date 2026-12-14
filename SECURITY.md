# Security

Please don't report security problems in public issues.

Report them privately through GitHub instead: on the
[Security tab](https://github.com/Koimsurai/Arke/security) choose **Report a vulnerability**.
Include the Arke version (Settings › About), your Windows version and the steps to reproduce.
You'll get an answer within a few days, and a fix in a release as soon as possible.

Only the latest release is supported.

## Official downloads

Arke is published only on [GitHub Releases](https://github.com/Koimsurai/Arke/releases) and
through the [Scoop bucket](https://github.com/Koimsurai/scoop-bucket), with a mirror on
[SourceForge](https://sourceforge.net/projects/arke/). Other sites and repositories that offer
Arke aren't run by the author, and their packages don't match the official releases. The ones at
`arke-explorer.com` and `github.com/arke-file-explorer`
[contain malware](https://github.com/Koimsurai/Arke/issues/1034). Check a download against the SHA-256 on its release page, and don't run a
copy that asks for administrator rights the first time it starts: official Arke never does.
If you find a site like this, please report it on the
[Security tab](https://github.com/Koimsurai/Arke/security).

## What Arke does that matters for security

- It sends no telemetry.
- It changes the system only for what you turn on or install, and
  [What Arke changes on your system](docs/system-changes.md) lists all of it: the folder handler
  for your account ("Open folders in Arke", backed up first and put back when you turn it off or
  run `arke --restore-explorer`), and with administrator approval its COM class for all users, the
  search service, and what an all-users install writes.
- It contacts GitHub about once an hour to check for updates. With "Update automatically" on (the
  default) a new version downloads in the background and goes in when Arke isn't in use; turned
  off, only when you say so. Arke installs only downloads signed with its own key.
- The context menu extensions of other programs run in a separate `--shell-host` process, not in
  Arke. Opening a file goes through Windows (`ShellExecuteEx`) from Arke's own process, which can
  load other programs' extensions there.
- The optional search service runs as a Windows service with administrator rights. It reads the
  file system's master file table and change journal, never file contents, and answers only the
  user who is signed in, over a local named pipe.
- Passwords for SFTP and WebDAV locations are stored in Windows Credential Manager, and only
  when you tick "Remember". SFTP host keys are checked against `%APPDATA%\Arke\known_hosts`.
- Releases come with a SHA-256 checksum. The builds aren't code-signed yet.
