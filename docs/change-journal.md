# The NTFS change journal and Arke

> **Note:** Production builds of this branch use **Everything (`Everything64.dll`)** as the search backend instead of Arke's built-in local index and `arke-indexd` service (see [docs/search-everything.md](search-everything.md)). The notes below are kept as background reference for the NTFS USN journal and legacy `arke-indexd` behavior.

(Linux: see [On Linux](#on-linux).)

Every NTFS drive keeps a change journal (the USN journal): a running list of the files and folders
that were created, renamed, changed or deleted on it. Windows keeps it, not Arke, and one journal is
shared by every program that reads it, such as Windows Search, backup tools and Everything.

## How Arke uses it

Only with the optional search service (Settings › Search › Live updates (background service)). Arke stores how far it
had read along with its index; when it starts again, it reads what changed while it was closed and
the index is current at once. Without the service, Arke doesn't read the journal at all and keeps
the index current with folder watching instead.

Arke only reads the journal. It never changes its size and never deletes it.

## When the journal doesn't reach back far enough

The journal has a maximum size, 32 MB by default on most drives: roughly a day of normal use, a few
hours on a very busy drive. Once it is full, the oldest entries are dropped. If Arke was closed
longer than that, or the journal was deleted or replaced, Arke can't tell what changed and rebuilds
that index instead: with the search service it reads the drive's file table directly, which takes
about 10 to 40 seconds for a few million files. The previous index keeps answering searches
meanwhile. This is expected and not an error; the log says why it happened
(`global search: rebuilding C:\: ...`).

Leaving Arke running in the tray (Settings › General › Keep running after closing windows) means it
keeps reading as changes happen, so this rarely comes up.

## Why Arke no longer offers to make the journal larger

Earlier versions let you raise the journal size in Settings. Windows can make an existing journal
larger, but it never makes one smaller again: asked for a smaller size, it keeps the current one
and still reports success. This was checked on Windows 11 by asking for 32 MB on a 128 MB journal,
waiting, filling the journal until Windows trimmed it, and remounting the drive; the journal stayed
at its larger size every time (see [#150](https://github.com/Koimsurai/Arke/issues/150)).

Since the journal is shared, a larger one is a change to your system that other programs see too,
and since rebuilding Arke's index takes seconds, Arke doesn't need it.

## Going back to the default size

A larger journal does no harm besides the disk space it takes. If you want that space back, the
only way is to delete the journal and let a new one be created, which needs an administrator
command prompt:

```bat
fsutil usn queryjournal C:
fsutil usn deletejournal /n C:
```

On the system drive (usually `C:`), Windows creates a new journal of the default size within a few
seconds. On other drives, create it yourself; `m=0 a=0` means "the default size for this drive":

```bat
fsutil usn createjournal m=0 a=0 D:
```

What this does to other programs: every program that reads the journal sees a new one and has to
look through the drive again to know what changed. Windows Search re-indexes the folders it
covers, backup tools that use the journal may compare files on their next run instead of using the
journal, and Everything and Arke rebuild their indexes. Your files and settings are not touched.
Don't do this on a server that uses DFS Replication: it resynchronizes the replicated folders.

## On Linux

Linux file systems keep no such journal, so on Linux the search service keeps one itself. It's
the same switch (Settings › Search › Live updates (background service)), approved with your
administrator password.

- **What it is.** A systemd service, `arke-indexd.service`, that starts at boot and follows each
  disk Arke indexes as a whole with fanotify: one mark per file system, however many folders it
  has. Without it Arke watches folders with inotify, which needs one watch per folder and runs out
  on large disks (Arke then says some folders update only daily).
- **What it records.** Only the paths that changed, never what's in the files, in
  `/var/lib/arke-indexd`. The newest 262,144 changes per disk are kept, about a day of a busy
  disk; when Arke was closed longer than that, it walks that disk again, as on Windows.
- **Who sees what.** It answers only the users who installed it (each user who turns it on is
  added), and each of them hears only of changes in folders they can open themselves: another
  user's private home folder stays private.
- **btrfs.** Subvolumes (Fedora's and openSUSE's `/` and `/home`) are followed through the file
  system's top level, which the service mounts read-only where only it sees it.
- **When it starts over.** A disk's journal is saved when the service stops and taken up at the
  next start. After a crash or power loss, or for a disk that was unmounted, the journal starts
  anew and Arke walks that disk once. Changes made while the service isn't running (the last
  moments of a shutdown, another system on the same disk) aren't recorded; Arke's daily check
  catches them.
- **Which program it runs.** A package's `/usr/bin/arke`, where it is, so updating the package
  updates the service. Arke run from anywhere else (the tarball in a home folder, `/opt`) is
  copied to `/usr/local/sbin/arke-indexd` first: what runs as root must be something only root
  can change, and under SELinux (Fedora, RHEL) only a program in a folder of programs may run
  unconfined, as the service needs to follow whole file systems.
- **Disks mounted later** (USB drives, `nofail` and automounted disks) are followed from the
  first time Arke asks about them: Arke walks such a disk once, then follows it. When a disk at a
  folder Arke indexes is unmounted, or another is mounted there, Arke walks that folder again.
- **Network and FUSE file systems** aren't followed: Arke watches those itself.
- **NixOS** builds `/etc` from its configuration, so the switch can't add the service there.
  Import the NixOS module of Arke's flake and turn it on in the configuration instead:

  ```nix
  # flake.nix: inputs.arke-packages.url = "github:Koimsurai/arke-packages";
  imports = [ inputs.arke-packages.nixosModules.default ];
  programs.arke.enable = true;
  programs.arke.searchService.enable = true;  # every normal user; or set .users
  ```
- **Removing it.** Turn the switch off again, or run `sudo arke --indexd uninstall`. Removing
  Arke's package without doing so leaves a service that no longer starts; the command above, run
  with a copy of Arke, removes it.
