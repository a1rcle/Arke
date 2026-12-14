# How the numbers were measured

The table is in the [README](../README.md#performance). One PC: Intel i9-13900, 64 GB RAM, Samsung 990
PRO NVMe, Windows 11 (build 26200), with real-time antivirus scanning on, which slows every program
down. File system caches were warm.

- **Index**: Arke's search service reading the NTFS master file table, in a fresh profile; Everything
  1.4.1 Lite with its service, file size and date modified indexed (the defaults), after deleting its
  database. Arke's numbers come from `arke --bench index`, Everything's from its debug log; memory is
  the working set once indexing finished.
- **Search**: each program started in `C:\` and searched for the same file name; the timer starts when
  typing starts. File Explorer and Files rely on Windows Search for indexed folders and scan the disk
  elsewhere. The file was outside the folders Windows Search indexes; inside them, File Explorer finds
  files much faster.
- **Folder**: a folder of 100,000 generated files (`cargo run -p genfiles -- 100000`), opened from a
  cold start of each program; median of three runs after a warm-up, timed until the window stopped
  changing. File Pilot (free beta) is only in this test: it has no whole-disk search yet.
- **Recycle Bin**: the same folder (20,000 files in 20 folders, 2.48 GB) sent to the Recycle Bin from
  each program in one take, timed from Delete until the folder left the list. Arke uses its fast
  Recycle Bin (on by default for local drives); both restore from the Windows Recycle Bin as usual.

Your numbers will differ. Arke logs its own timings in `%LOCALAPPDATA%\Arke\arke.log`, and
`arke --bench index` measures the index on your machine.
