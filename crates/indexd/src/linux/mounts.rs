//! The system's mounts (`/proc/self/mountinfo`) and what the service makes of them: which file
//! system a root is on, whether it can follow it, and the path a changed item has where Arke sees
//! it.
//!
//! fanotify names a changed item by its folder's handle; the service opens that handle through
//! the mount it marked and reads the folder's path there. That path is turned into the item's
//! place inside the file system ([`Mount::inner`]), then into its path under the mount Arke sees
//! it through ([`Mounts::visible`]): with btrfs the mark is on the top level, mounted by the
//! service, while Arke sees subvolumes mounted elsewhere (`/` is the subvolume `/root`).

use std::ffi::OsString;
use std::io;
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::{Path, PathBuf};

/// One line of mountinfo.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Mount {
    /// The device number, `major:minor` (btrfs gives each subvolume its own).
    pub(crate) dev: String,
    /// The folder of the file system this mount shows (`/` for all of it; a subvolume or a bind
    /// mount's folder otherwise).
    pub(crate) root: PathBuf,
    /// Where it is mounted.
    pub(crate) point: PathBuf,
    pub(crate) fstype: String,
    /// What is mounted: the device for a disk.
    pub(crate) source: String,
}

impl Mount {
    /// Where `path`, which is at or below this mount's point, is inside the file system.
    pub(crate) fn inner(&self, path: &Path) -> Option<PathBuf> {
        let rest = path.strip_prefix(&self.point).ok()?;
        Some(if rest.as_os_str().is_empty() {
            self.root.clone()
        } else {
            self.root.join(rest)
        })
    }

    /// The same file system as `other`: for btrfs the same device (its subvolumes have device
    /// numbers of their own), otherwise the same device number.
    pub(crate) fn same_fs(&self, other: &Self) -> bool {
        if self.fstype == "btrfs" && other.fstype == "btrfs" {
            return self.source == other.source;
        }
        self.dev == other.dev
    }

    /// A local disk's file system, which fanotify can follow with folder handles. Network and
    /// FUSE file systems aren't (their changes happen on another machine, or in a program's
    /// answers), nor the kernel's own.
    pub(crate) fn followable(&self) -> bool {
        const LOCAL: &[&str] = &[
            "ext2", "ext3", "ext4", "xfs", "btrfs", "f2fs", "bcachefs", "jfs", "reiserfs",
            "nilfs2", "tmpfs", "ntfs3", "exfat", "vfat",
        ];
        LOCAL.contains(&self.fstype.as_str())
    }
}

/// The mounts at one moment.
#[derive(Clone, Debug, Default)]
pub(crate) struct Mounts(pub(crate) Vec<Mount>);

impl Mounts {
    /// This process's mounts now.
    pub(crate) fn read() -> io::Result<Self> {
        Ok(Self::parse(&std::fs::read("/proc/self/mountinfo")?))
    }

    /// Parses mountinfo; lines it can't read are left out.
    pub(crate) fn parse(text: &[u8]) -> Self {
        Self(text.split(|b| *b == b'\n').filter_map(parse_line).collect())
    }

    /// The mount `path` is on: the one with the longest mount point holding it (the last
    /// mounted, when several are on the same point).
    pub(crate) fn of(&self, path: &Path) -> Option<&Mount> {
        self.0
            .iter()
            .enumerate()
            .filter(|(_, m)| path.starts_with(&m.point))
            .max_by_key(|(i, m)| (m.point.as_os_str().len(), *i))
            .map(|(_, m)| m)
    }

    /// Where Arke sees the item at `inner` inside the file system of `fs`: under the mount of that
    /// file system whose root holds it most closely. `None` when no mount shows it (a btrfs
    /// snapshot nobody mounted). `ours` holds the service's own mounts, which Arke doesn't see.
    pub(crate) fn visible(
        &self,
        fs: &Mount,
        inner: &Path,
        ours: impl AsRef<Path>,
    ) -> Option<PathBuf> {
        let ours = ours.as_ref();
        let mount = self
            .0
            .iter()
            .filter(|m| m.same_fs(fs) && inner.starts_with(&m.root))
            .filter(|m| !m.point.starts_with(ours))
            .max_by_key(|m| m.root.as_os_str().len())?;
        let rest = inner.strip_prefix(&mount.root).ok()?;
        Some(if rest.as_os_str().is_empty() {
            mount.point.clone()
        } else {
            mount.point.join(rest)
        })
    }
}

fn parse_line(line: &[u8]) -> Option<Mount> {
    let mut fields = line.split(|b| *b == b' ');
    let _id = fields.next()?;
    let _parent = fields.next()?;
    let dev = String::from_utf8(fields.next()?.to_vec()).ok()?;
    let root = unescape(fields.next()?);
    let point = unescape(fields.next()?);
    // Mount options, then optional fields up to "-".
    for field in fields.by_ref() {
        if field == b"-" {
            break;
        }
    }
    let fstype = String::from_utf8(fields.next()?.to_vec()).ok()?;
    let source = String::from_utf8_lossy(fields.next()?).into_owned();
    Some(Mount {
        dev,
        root,
        point,
        fstype,
        source,
    })
}

/// mountinfo writes a space, tab, newline and backslash in a path as `\040`, `\011`, `\012`,
/// `\134`.
fn unescape(field: &[u8]) -> PathBuf {
    let mut out = Vec::with_capacity(field.len());
    let mut i = 0;
    while i < field.len() {
        if field[i] == b'\\'
            && let Some(octal) = field.get(i + 1..i + 4)
            && octal.iter().all(|b| (b'0'..=b'7').contains(b))
        {
            out.push(
                octal
                    .iter()
                    .fold(0u8, |acc, b| acc.wrapping_mul(8).wrapping_add(b - b'0')),
            );
            i += 4;
        } else {
            out.push(field[i]);
            i += 1;
        }
    }
    PathBuf::from(OsString::from_vec(out))
}

/// The file system's UUID, from `/dev/disk/by-uuid`: what names a disk across boots (device names
/// like `/dev/sdb1` can change). `None` for what has none (tmpfs).
pub(crate) fn uuid_of(source: &str) -> Option<String> {
    if !source.starts_with('/') {
        return None;
    }
    let device = std::fs::canonicalize(source).ok()?;
    std::fs::read_dir("/dev/disk/by-uuid")
        .ok()?
        .flatten()
        .find(|link| std::fs::canonicalize(link.path()).is_ok_and(|target| target == device))
        .map(|link| link.file_name().to_string_lossy().into_owned())
}

/// The name a disk's journal goes by: its file system and UUID, or, without a UUID, its device
/// number, which holds only until the next boot (fine: such a disk is gone by then).
pub(crate) fn volume_key(mount: &Mount) -> String {
    match uuid_of(&mount.source) {
        Some(uuid) => format!("{}:{uuid}", mount.fstype),
        None => format!("{}:dev:{}", mount.fstype, mount.dev),
    }
}

/// `path` with a trailing " (deleted)" readlink adds for a folder that's gone, as `None`.
pub(crate) fn live_path(link: OsString) -> Option<PathBuf> {
    let bytes = link.as_bytes();
    (!bytes.ends_with(b" (deleted)") && bytes.first() == Some(&b'/')).then(|| PathBuf::from(link))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fedora's layout: one btrfs file system, `/` the subvolume `/root` and `/home` the
    /// subvolume `/home`; a second disk with ext4; the service's own mount of the btrfs top level.
    const FEDORA: &[u8] = b"\
22 1 0:31 /root / rw,relatime shared:1 - btrfs /dev/nvme0n1p3 rw,subvol=/root
40 22 0:31 /home /home rw,relatime shared:2 - btrfs /dev/nvme0n1p3 rw,subvol=/home
45 22 259:5 / /mnt/data\\040disk rw - ext4 /dev/sdb1 rw
46 22 0:44 / /proc rw - proc proc rw
50 22 0:52 / /run/arke-indexd/top/0 ro - btrfs /dev/nvme0n1p3 ro,subvolid=5
";

    const OURS: &str = "/run/arke-indexd/top";

    fn mounts() -> Mounts {
        Mounts::parse(FEDORA)
    }

    #[test]
    fn reads_mountinfo_with_escaped_names() {
        let m = mounts();
        assert_eq!(m.0.len(), 5);
        assert_eq!(m.0[2].point, Path::new("/mnt/data disk"));
        assert_eq!(m.0[0].root, Path::new("/root"));
        assert_eq!(m.0[0].fstype, "btrfs");
        assert_eq!(m.0[2].source, "/dev/sdb1");
    }

    #[test]
    fn finds_the_mount_a_path_is_on() {
        let m = mounts();
        assert_eq!(
            m.of(Path::new("/home/me/a.txt")).unwrap().point,
            Path::new("/home")
        );
        assert_eq!(m.of(Path::new("/etc/hosts")).unwrap().point, Path::new("/"));
        assert_eq!(m.of(Path::new("/mnt/data disk/x")).unwrap().fstype, "ext4");
    }

    #[test]
    fn a_change_seen_at_the_top_level_lands_under_the_subvolume_arke_sees() {
        let m = mounts();
        let top = &m.0[4];
        // The folder's path through the service's mount, as readlink gives it.
        let inner = top
            .inner(Path::new("/run/arke-indexd/top/0/home/me/docs"))
            .unwrap();
        assert_eq!(inner, Path::new("/home/me/docs"));
        assert_eq!(
            m.visible(top, &inner, OURS).unwrap(),
            Path::new("/home/me/docs"),
            "under /home, the subvolume /home"
        );
        let inner = top
            .inner(Path::new("/run/arke-indexd/top/0/root/etc"))
            .unwrap();
        assert_eq!(m.visible(top, &inner, OURS).unwrap(), Path::new("/etc"));
        // A snapshot no one mounted isn't anywhere Arke looks.
        let inner = top
            .inner(Path::new(
                "/run/arke-indexd/top/0/.snapshots/1/snapshot/etc",
            ))
            .unwrap();
        assert_eq!(m.visible(top, &inner, OURS), None);
    }

    #[test]
    fn other_file_systems_map_to_themselves() {
        let m = mounts();
        let data = &m.0[2];
        let inner = data.inner(Path::new("/mnt/data disk/photos")).unwrap();
        assert_eq!(inner, Path::new("/photos"));
        assert_eq!(
            m.visible(data, &inner, OURS).unwrap(),
            Path::new("/mnt/data disk/photos")
        );
        assert_eq!(
            m.visible(data, Path::new("/"), OURS).unwrap(),
            Path::new("/mnt/data disk")
        );
    }

    #[test]
    fn only_local_disks_are_followed() {
        let m = mounts();
        assert!(m.0[0].followable());
        assert!(m.0[2].followable());
        assert!(!m.0[3].followable(), "proc");
        let nfs = Mount {
            fstype: "nfs4".into(),
            ..m.0[2].clone()
        };
        assert!(!nfs.followable());
    }

    #[test]
    fn a_deleted_folder_has_no_path() {
        assert_eq!(live_path(OsString::from("/home/me/gone (deleted)")), None);
        assert_eq!(live_path(OsString::from("anon_inode:[x]")), None);
        assert_eq!(
            live_path(OsString::from("/home/me/here")),
            Some(PathBuf::from("/home/me/here"))
        );
    }
}
