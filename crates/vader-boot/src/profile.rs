//! Distro boot profiles: choose kernel/initrd paths, build the kernel command
//! line, and generate the files appended to the initrd.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use vader_iso::{Error as IsoError, IsoImage, ReadAt};

use crate::deb;
use crate::squashfs;

/// Permission bits for generated configuration files.
pub(crate) const FILE_MODE: u32 = 0o644;
/// Permission bits for generated scripts and binaries.
pub(crate) const SCRIPT_MODE: u32 = 0o755;
/// Permission bits for directories created in the initramfs.
pub(crate) const DIR_MODE: u32 = 0o755;

/// Mapping device exposed by the injected initramfs scripts.
pub const MAPPED_ISO: &str = "/dev/mapper/vader";

/// A file or directory appended to the initrd.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InjectedFile {
    /// Path inside the initramfs, without a leading slash.
    pub path: String,
    /// Permission bits; the file type is implied by `is_dir`.
    pub mode: u32,
    /// True to create a directory instead of a regular file.
    pub is_dir: bool,
    /// File contents. Ignored for directories.
    pub data: Vec<u8>,
}

impl InjectedFile {
    pub(crate) fn file(path: impl Into<String>, mode: u32, data: Vec<u8>) -> Self {
        Self {
            path: path.into(),
            mode,
            is_dir: false,
            data,
        }
    }

    pub(crate) fn dir(path: impl Into<String>, mode: u32) -> Self {
        Self {
            path: path.into(),
            mode,
            is_dir: true,
            data: Vec::new(),
        }
    }
}

/// Boot family whose initramfs knows how to mount an ISO from a block device.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Family {
    /// Ubuntu, elementary OS and other casper-based live systems.
    Casper,
    /// Fedora and other dracut live images using `root=live:CDLABEL=`.
    DracutLive,
    /// Arch Linux install media using the archiso initramfs hooks.
    Archiso,
    /// CentOS Stream, RHEL and derived installer DVDs using anaconda.
    Anaconda,
    /// Debian installer images using `cdrom-detect`.
    Debian,
    /// Kali Linux installer images built with simple-cdd.
    Kali,
    /// Proxmox VE installer images using a custom initrd that scans for a
    /// matching ISO volume.
    Proxmox,
    /// Debian live images (live-boot) with a `/live` directory.
    DebianLive,
    /// Alpine Linux standard install media using mkinitfs and a modloop.
    Alpine,
    /// Generic fallback discovered from boot loader configuration or common
    /// kernel/initrd naming conventions when no specific profile matched.
    Guess,
}

/// Host-side inputs needed to describe how the ISO is exposed to the kernel.
#[derive(Clone, Copy, Debug)]
pub struct ProfileContext<'a> {
    /// NTFS volume UUID (uppercase 16-digit hex) holding the ISO file.
    pub ntfs_uuid: &'a str,
    /// Device-mapper table lines mapping the ISO file's extents.
    pub dm_table: &'a str,
    /// File name of the selected ISO in the NTFS root.
    pub iso_name: &'a str,
}

/// A complete plan for booting one ISO image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BootPlan {
    pub family: Family,
    /// Kernel path inside the ISO, starting with `/`.
    pub kernel: String,
    /// Initrd path inside the ISO, starting with `/`.
    pub initrd: String,
    /// ASCII kernel command line.
    pub cmdline: String,
    /// Files to append to the initrd through a `newc` cpio archive.
    pub files: Vec<InjectedFile>,
}

/// Why an ISO cannot be booted.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum PlanError {
    /// The ISO is readable but uses a boot mechanism Vader cannot drive yet.
    Unsupported(&'static str),
    /// Reading the ISO filesystem failed.
    Iso(IsoError),
    /// Reading a helper package from the ISO's package pool failed.
    Package(deb::Error),
    /// Reading a helper file from an embedded SquashFS image failed.
    Squashfs(squashfs::Error),
}

impl From<IsoError> for PlanError {
    fn from(err: IsoError) -> Self {
        PlanError::Iso(err)
    }
}

impl From<deb::Error> for PlanError {
    fn from(err: deb::Error) -> Self {
        PlanError::Package(err)
    }
}

impl From<squashfs::Error> for PlanError {
    fn from(err: squashfs::Error) -> Self {
        PlanError::Squashfs(err)
    }
}

/// Minimal view of an ISO volume needed for profile detection.
pub trait IsoView {
    /// Volume label from the primary volume descriptor.
    fn volume_label(&self) -> &str;
    /// True when `path` names a regular file in the image.
    fn has_file(&mut self, path: &str) -> Result<bool, IsoError>;
    /// Names of entries directly inside directory `path`; empty when absent.
    fn list_dir(&mut self, path: &str) -> Result<Vec<String>, IsoError>;
    /// Read a regular file into memory.
    fn read_file(&mut self, path: &str) -> Result<Vec<u8>, IsoError>;
    /// Read `len` bytes of a regular file starting at `offset`.
    ///
    /// Implementations backed by a real ISO override this to avoid loading
    /// large files such as Alpine's modloop into memory as a whole.
    fn read_file_range(
        &mut self,
        path: &str,
        offset: u64,
        len: usize,
    ) -> Result<Vec<u8>, IsoError> {
        let data = self.read_file(path)?;
        let start = usize::try_from(offset).map_err(|_| IsoError::InvalidArgument)?;
        let end = start.checked_add(len).ok_or(IsoError::InvalidArgument)?;
        data.get(start..end)
            .map(|slice| slice.to_vec())
            .ok_or(IsoError::InvalidArgument)
    }
}

impl<R: ReadAt> IsoView for IsoImage<R> {
    fn volume_label(&self) -> &str {
        IsoImage::volume_label(self)
    }

    fn has_file(&mut self, path: &str) -> Result<bool, IsoError> {
        Ok(self.lookup(path)?.is_some_and(|entry| !entry.is_dir))
    }

    fn list_dir(&mut self, path: &str) -> Result<Vec<String>, IsoError> {
        let Some(dir) = self.lookup(path)? else {
            return Ok(Vec::new());
        };
        if !dir.is_dir {
            return Ok(Vec::new());
        }
        Ok(self
            .list(&dir)?
            .into_iter()
            .map(|entry| entry.name)
            .collect())
    }

    fn read_file(&mut self, path: &str) -> Result<Vec<u8>, IsoError> {
        let entry = self.lookup(path)?.ok_or(IsoError::InvalidArgument)?;
        if entry.is_dir {
            return Err(IsoError::InvalidArgument);
        }
        IsoImage::read_file(self, &entry)
    }

    fn read_file_range(
        &mut self,
        path: &str,
        offset: u64,
        len: usize,
    ) -> Result<Vec<u8>, IsoError> {
        let entry = self.lookup(path)?.ok_or(IsoError::InvalidArgument)?;
        if entry.is_dir {
            return Err(IsoError::InvalidArgument);
        }
        let end = offset
            .checked_add(len as u64)
            .ok_or(IsoError::InvalidArgument)?;
        if end > entry.size {
            return Err(IsoError::InvalidArgument);
        }
        let mut data = vec![0u8; len];
        let read = self.read_file_at(&entry, offset, &mut data)?;
        if read != len {
            return Err(IsoError::Corrupt("truncated file data"));
        }
        Ok(data)
    }
}

/// Detect the distro profile of an ISO and build its boot plan.
pub fn plan<V: IsoView>(volume: &mut V, ctx: &ProfileContext<'_>) -> Result<BootPlan, PlanError> {
    if !is_valid_uuid(ctx.ntfs_uuid) {
        return Err(PlanError::Unsupported("invalid NTFS volume UUID"));
    }
    let table = ctx.dm_table.trim_end_matches('\n');
    if table.is_empty() {
        return Err(PlanError::Unsupported("empty device-mapper table"));
    }

    // casper live systems (Ubuntu, elementary OS, ...).
    if volume.has_file("/casper/vmlinuz")? {
        for initrd in ["/casper/initrd", "/casper/initrd.lz", "/casper/initrd.gz"] {
            if volume.has_file(initrd)? {
                return Ok(casper_plan(initrd, ctx, table));
            }
        }
    }

    // Fedora live images (dracut + dmsquash-live).
    if volume.has_file("/boot/x86_64/loader/linux")? {
        for initrd in [
            "/boot/x86_64/loader/initrd",
            "/boot/x86_64/loader/initrd.img",
        ] {
            if volume.has_file(initrd)? {
                let label = live_label(volume)?;
                return Ok(dracut_plan(initrd, label, ctx, table));
            }
        }
    }

    // Arch Linux install media (archiso). The initrd searches for the ISO by
    // UUID unless the device is supplied explicitly; point archiso at the
    // device-mapper mapping created by the injected udev rule.
    if volume.has_file("/arch/boot/x86_64/vmlinuz-linux")? {
        if volume.has_file("/arch/boot/x86_64/initramfs-linux.img")? {
            return Ok(archiso_plan(
                ctx,
                table,
                "/arch/boot/x86_64/vmlinuz-linux",
                "/arch/boot/x86_64/initramfs-linux.img",
                "archisobasedir=arch archisodevice=/dev/mapper/vader quiet",
            ));
        }
        return Err(PlanError::Unsupported(
            "Arch ISO initrd not found in the ISO",
        ));
    }

    // SystemRescue is built with archiso under a `sysresccd` basedir. Its
    // initrd ships ntfs3, dm-mod and dmsetup, so the same injected udev helper
    // exposes the ISO as /dev/mapper/vader; only paths and the basedir differ.
    if volume.has_file("/sysresccd/boot/x86_64/vmlinuz")? {
        if !volume.has_file("/sysresccd/boot/x86_64/sysresccd.img")? {
            return Err(PlanError::Unsupported(
                "SystemRescue initrd not found in the ISO",
            ));
        }
        return Ok(archiso_plan(
            ctx,
            table,
            "/sysresccd/boot/x86_64/vmlinuz",
            "/sysresccd/boot/x86_64/sysresccd.img",
            "archisobasedir=sysresccd archisodevice=/dev/mapper/vader iomem=relaxed quiet",
        ));
    }

    // CentOS Stream / RHEL / derived installer DVDs (anaconda stage2).
    if volume.has_file("/images/pxeboot/vmlinuz")? {
        for initrd in ["/images/pxeboot/initrd.img", "/images/pxeboot/initrd"] {
            if volume.has_file(initrd)? {
                let label = live_label(volume)?;
                return Ok(anaconda_plan(initrd, label, ctx, table));
            }
        }
    }

    // Alpine Linux standard install media (mkinitfs + modloop). The initrd
    // has no ntfs3 module, so Vader extracts it from the ISO's modloop and uses
    // an injected rdinit wrapper to attach the ISO to a loop device before
    // Alpine's own init script scans for its boot repository.
    if volume.has_file("/.alpine-release")? && volume.has_file("/boot/vmlinuz-lts")? {
        if !volume.has_file("/boot/initramfs-lts")? {
            return Err(PlanError::Unsupported("Alpine initrd not found in the ISO"));
        }
        if !volume.has_file("/boot/modloop-lts")? {
            return Err(PlanError::Unsupported(
                "Alpine modloop not found in the ISO",
            ));
        }
        return alpine_plan(volume, ctx);
    }

    // Proxmox VE installer images. Their initrd has no dmsetup, so the
    // injected init mounts the NTFS volume with the kernel's ntfs3 driver,
    // attaches the ISO to a loop device, and lets Proxmox's own init script
    // find and mount it as the installer medium.
    if volume.has_file("/.pve-cd-id.txt")? && volume.has_file("/boot/linux26")? {
        if volume.has_file("/boot/initrd.img")? {
            return Ok(proxmox_plan(ctx));
        }
        return Err(PlanError::Unsupported(
            "Proxmox installer initrd not found in the ISO",
        ));
    }

    // Debian live images (live-boot), such as GParted Live. live-boot only
    // scans physical block devices and skips device-mapper devices during the
    // automatic scan, so the mapping is passed explicitly via live-media=.
    if volume.has_file("/live/vmlinuz")?
        && volume.has_file("/live/initrd.img")?
        && volume.has_file("/live/filesystem.squashfs")?
    {
        return Ok(debian_live_plan(ctx, table));
    }

    // Debian installer images (netinst and full CDs) and Kali's simple-cdd
    // installer, which shares the same initrd machinery but needs its own
    // preseed and profile selection on the kernel command line.
    if volume.has_file("/install.amd/vmlinuz")? {
        for initrd in ["/install.amd/initrd.gz", "/install.amd/initrd"] {
            if volume.has_file(initrd)? {
                if volume.has_file("/simple-cdd/default.preseed")?
                    && volume.has_file("/simple-cdd/kali.preseed")?
                {
                    return debian_plan(
                        volume,
                        initrd,
                        ctx,
                        table,
                        Family::Kali,
                        "net.ifnames=0 preseed/file=/cdrom/simple-cdd/default.preseed \
                         simple-cdd/profiles=kali,offline desktop=xfce vga=788 --- quiet",
                    );
                }
                return debian_plan(
                    volume,
                    initrd,
                    ctx,
                    table,
                    Family::Debian,
                    "vga=788 --- quiet",
                );
            }
        }
        return Err(PlanError::Unsupported(
            "Debian installer initrd not found in the ISO",
        ));
    }
    if volume.has_file("/sources/boot.wim")? || volume.has_file("/sources/install.wim")? {
        return Err(PlanError::Unsupported(
            "Windows images are not supported yet",
        ));
    }

    // No specific profile matched. Try one generic guess based on the ISO's
    // own boot loader configuration first, then on common kernel/initrd names.
    crate::guess::plan(volume, ctx)
}

fn is_valid_uuid(uuid: &str) -> bool {
    uuid.len() == 16 && uuid.bytes().all(|b| b.is_ascii_hexdigit())
}

fn live_label<V: IsoView>(volume: &mut V) -> Result<&str, PlanError> {
    let label = volume.volume_label().trim();
    if label.is_empty()
        || label
            .chars()
            .any(|c| c.is_whitespace() || c == '/' || c == '"' || c == '\'')
    {
        return Err(PlanError::Unsupported(
            "ISO volume label cannot be used in a kernel command line",
        ));
    }
    Ok(label)
}

fn casper_plan(initrd: &str, ctx: &ProfileContext<'_>, table: &str) -> BootPlan {
    let uuid = ctx.ntfs_uuid;
    let cmdline = format!("boot=casper quiet splash live-media={MAPPED_ISO}");
    let param = format!("LIVEMEDIA={MAPPED_ISO}\n");
    let scan = format!(
        r#"#!/bin/sh
# Generated by Vader: expose the booted ISO image as {MAPPED_ISO}.
# This replaces casper's 20iso_scan hook so the mapping is ready before casper
# looks for its live media.

PREREQ=""

prereqs()
{{
    echo "$PREREQ"
}}

case $1 in
    prereqs)
        prereqs
        exit 0
        ;;
esac

PATH=/usr/sbin:/usr/bin:/sbin:/bin
export PATH

ISO={MAPPED_ISO}
PART=/dev/disk/by-uuid/{uuid}
[ -e "$ISO" ] && exit 0

modprobe dm_mod 2>/dev/null || true
i=0
while [ ! -e "$PART" ] && [ "$i" -lt 15 ]; do
    i=$((i + 1))
    sleep 1
done
if [ ! -e /dev/mapper/control ]; then
    mkdir -p /dev/mapper
    mknod /dev/mapper/control c 10 236 2>/dev/null || true
fi
if [ -e "$PART" ]; then
    dmsetup create vader 2>/dev/null <<'VADER_DM' || true
{table}
VADER_DM
    udevadm settle 2>/dev/null || true
    i=0
    while [ ! -e "$ISO" ] && [ "$i" -lt 15 ]; do
        i=$((i + 1))
        sleep 1
    done
fi
"#
    );
    BootPlan {
        family: Family::Casper,
        kernel: String::from("/casper/vmlinuz"),
        initrd: String::from(initrd),
        cmdline,
        files: vec![
            InjectedFile::file("conf/param.conf", FILE_MODE, param.into_bytes()),
            InjectedFile::file(
                "scripts/casper-premount/20iso_scan",
                SCRIPT_MODE,
                scan.into_bytes(),
            ),
        ],
    }
}

fn dracut_plan(initrd: &str, label: &str, ctx: &ProfileContext<'_>, table: &str) -> BootPlan {
    BootPlan {
        family: Family::DracutLive,
        kernel: String::from("/boot/x86_64/loader/linux"),
        initrd: String::from(initrd),
        cmdline: format!("quiet rhgb root=live:CDLABEL={label} rd.live.image"),
        files: udev_dm_files(ctx, table),
    }
}

fn archiso_plan(
    ctx: &ProfileContext<'_>,
    table: &str,
    kernel: &str,
    initrd: &str,
    cmdline: &str,
) -> BootPlan {
    BootPlan {
        family: Family::Archiso,
        kernel: String::from(kernel),
        initrd: String::from(initrd),
        cmdline: String::from(cmdline),
        files: udev_dm_files(ctx, table),
    }
}

fn anaconda_plan(initrd: &str, label: &str, ctx: &ProfileContext<'_>, table: &str) -> BootPlan {
    BootPlan {
        family: Family::Anaconda,
        kernel: String::from("/images/pxeboot/vmlinuz"),
        initrd: String::from(initrd),
        cmdline: format!("inst.stage2=hd:LABEL={label} quiet"),
        files: udev_dm_files(ctx, table),
    }
}

/// Files used by udev-based initramfs images (Fedora, anaconda and Arch).
///
/// systemd-udevd runs after the initramfs command-line hooks, so Vader reacts
/// to the NTFS partition's udev event: a rule runs a helper that creates the
/// `/dev/mapper/vader` mapping with `dmsetup`. udev then probes the mapped
/// device as ISO 9660, publishes `/dev/disk/by-label/<label>`, and the
/// distro's own rules start the live/installer boot. The helper is installed
/// in `/usr/bin`, which is a real directory in Fedora, anaconda and Arch
/// initrds (`/usr/sbin` is a symlink to `bin` on Fedora and Arch).
fn udev_dm_files(ctx: &ProfileContext<'_>, table: &str) -> Vec<InjectedFile> {
    udev_dm_files_with(
        ctx,
        table,
        &["usr/lib/udev/rules.d/99-vader.rules"],
        "usr/bin/vader-dm",
    )
}

/// Build the udev rule(s) and helper script for a udev-based initramfs.
pub(crate) fn udev_dm_files_with(
    ctx: &ProfileContext<'_>,
    table: &str,
    rule_paths: &[&str],
    helper_path: &str,
) -> Vec<InjectedFile> {
    let uuid = ctx.ntfs_uuid;
    let rules = format!(
        "# Generated by Vader: map the NTFS-backed ISO image when its partition appears.\n\
         SUBSYSTEM==\"block\", ACTION!=\"remove\", ENV{{ID_FS_TYPE}}==\"ntfs\", \
         ENV{{ID_FS_UUID}}==\"{uuid}\", RUN+=\"/{helper_path}\"\n"
    );
    let helper = format!(
        r#"#!/bin/sh
# Generated by Vader: attach the booted ISO image as device-mapper device "vader".
# Triggered by udev when the NTFS partition holding the ISO appears.

PATH=/usr/sbin:/usr/bin:/sbin:/bin
export PATH

[ -e {MAPPED_ISO} ] && exit 0
if [ ! -e /dev/mapper/control ]; then
    modprobe dm_mod 2>/dev/null || true
    mkdir -p /dev/mapper
    [ -e /dev/mapper/control ] || mknod /dev/mapper/control c 10 236 2>/dev/null || true
fi

PART=/dev/disk/by-uuid/{uuid}
i=0
while [ ! -e "$PART" ] && [ "$i" -lt 5 ]; do
    i=$((i + 1))
    sleep 1
done
[ -e "$PART" ] || exit 0

dmsetup create vader 2>/dev/null <<'VADER_DM' || true
{table}
VADER_DM
"#
    );
    let mut files: Vec<InjectedFile> = rule_paths
        .iter()
        .map(|path| InjectedFile::file(*path, FILE_MODE, rules.as_bytes().to_vec()))
        .collect();
    files.push(InjectedFile::file(
        helper_path,
        SCRIPT_MODE,
        helper.into_bytes(),
    ));
    files
}

/// Plan for Debian installer images.
///
/// Debian's installer initrd has neither `dm_mod` nor `dmsetup`, so Vader
/// extracts both from the matching packages in the ISO's own pool: the
/// `dm-mod.ko` module from `md-modules-*-di`, `dmsetup` and
/// `libdevmapper.so` from their udebs. A startup hook loads the module and
/// creates the mapping before the installer menu runs, and a udev rule marks
/// the mapped device as a CD-ROM so `cdrom-detect` picks it automatically.
fn debian_plan<V: IsoView>(
    volume: &mut V,
    initrd: &str,
    ctx: &ProfileContext<'_>,
    table: &str,
    family: Family,
    cmdline: &str,
) -> Result<BootPlan, PlanError> {
    let md_udeb = find_udeb(
        volume,
        &["/pool/main/l/linux-signed-amd64", "/pool/main/l/linux"],
        &|name| name.starts_with("md-modules-") && name.ends_with(".udeb"),
    )?
    .ok_or(PlanError::Unsupported(
        "Debian ISO pool has no md-modules package",
    ))?;
    let package = volume.read_file(&md_udeb)?;
    let (module_path, module_data) = deb::package_file(&package, &|path| {
        let base = basename(path);
        base == "dm-mod.ko" || base == "dm-mod.ko.xz"
    })?
    .ok_or(PlanError::Unsupported(
        "md-modules package does not contain dm-mod.ko",
    ))?;
    let dm_mod = if basename(&module_path) == "dm-mod.ko.xz" {
        deb::xz_decompress(&module_data)?
    } else {
        module_data
    };

    let dmsetup_udeb = find_udeb(volume, &["/pool/main/l/lvm2"], &|name| {
        name.starts_with("dmsetup-udeb_") && name.ends_with(".udeb")
    })?
    .ok_or(PlanError::Unsupported(
        "Debian ISO pool has no dmsetup-udeb package",
    ))?;
    let package = volume.read_file(&dmsetup_udeb)?;
    let (_, dmsetup) = deb::package_file(&package, &|path| basename(path) == "dmsetup")?.ok_or(
        PlanError::Unsupported("dmsetup-udeb package does not contain dmsetup"),
    )?;

    let lib_udeb = find_udeb(volume, &["/pool/main/l/lvm2"], &|name| {
        name.starts_with("libdevmapper") && name.contains("-udeb_") && name.ends_with(".udeb")
    })?
    .ok_or(PlanError::Unsupported(
        "Debian ISO pool has no libdevmapper udeb package",
    ))?;
    let package = volume.read_file(&lib_udeb)?;
    let (lib_path, lib_data) = deb::package_file(&package, &|path| {
        basename(path).starts_with("libdevmapper.so.")
    })?
    .ok_or(PlanError::Unsupported(
        "libdevmapper udeb package does not contain libdevmapper.so",
    ))?;
    let lib_name = String::from(basename(&lib_path));

    let startup = debian_startup(ctx, table);
    let rules = format!(
        "# Generated by Vader: advertise the mapped ISO image as a CD-ROM so the Debian\n\
         # installer's cdrom-detect finds and mounts it automatically. This udev does\n\
         # not pass DM_NAME to rules, so match the kernel-provided dm/name attribute.\n\
         SUBSYSTEM==\"block\", KERNEL==\"dm-*\", ATTR{{dm/name}}==\"vader\", ENV{{ID_CDROM}}=\"1\", ENV{{SYSTEMD_READY}}=\"1\"\n"
    );
    let files = vec![
        InjectedFile::dir("vader", DIR_MODE),
        InjectedFile::file("vader/dm-mod.ko", FILE_MODE, dm_mod),
        InjectedFile::file("vader/dmsetup", SCRIPT_MODE, dmsetup),
        InjectedFile::file(format!("vader/{lib_name}"), FILE_MODE, lib_data),
        InjectedFile::file(
            "etc/udev/rules.d/99-vader.rules",
            FILE_MODE,
            rules.into_bytes(),
        ),
        // Debian 12 keeps the startup directory under /lib, Debian 13 uses
        // the merged-/usr location. Only the existing directory is read.
        InjectedFile::file(
            "lib/debian-installer-startup.d/S70vader",
            SCRIPT_MODE,
            startup.as_bytes().to_vec(),
        ),
        InjectedFile::file(
            "usr/lib/debian-installer-startup.d/S70vader",
            SCRIPT_MODE,
            startup.into_bytes(),
        ),
    ];
    Ok(BootPlan {
        family,
        kernel: String::from("/install.amd/vmlinuz"),
        initrd: String::from(initrd),
        cmdline: String::from(cmdline),
        files,
    })
}

/// Plan for Debian live images using live-boot (for example GParted Live).
///
/// The initrd already ships `dmsetup` and the `dm-mod` module (or the module
/// tree merged from its first cpio archive). A hook sourced by live-boot at
/// startup creates the `vader` mapping, and `live-media=/dev/mapper/vader`
/// makes live-boot check that device directly, because its automatic scan
/// deliberately ignores `loop` and `dm-*` devices.
fn debian_live_plan(ctx: &ProfileContext<'_>, table: &str) -> BootPlan {
    let uuid = ctx.ntfs_uuid;
    let hook = format!(
        r#"# Generated by Vader: expose the booted ISO image as device-mapper device "vader".
# live-boot sources this file from /usr/bin/live-boot after udev has started.

(
PATH=/usr/sbin:/usr/bin:/sbin:/bin
export PATH

[ -e {MAPPED_ISO} ] && exit 0

modprobe -q dm-mod 2>/dev/null || true
if [ ! -e /dev/mapper/control ]; then
    mkdir -p /dev/mapper
    mknod /dev/mapper/control c 10 236 2>/dev/null || true
fi

PART=/dev/disk/by-uuid/{uuid}
i=0
while [ ! -e "$PART" ] && [ "$i" -lt 30 ]; do
    i=$((i + 1))
    sleep 1
done
[ -e "$PART" ] || exit 0

dmsetup create vader >/dev/null 2>&1 <<'VADER_DM' || true
{table}
VADER_DM

DEV=
i=0
while [ -z "$DEV" ] && [ "$i" -lt 15 ]; do
    for d in /sys/block/dm-*; do
        [ -f "$d/dm/name" ] || continue
        if [ "$(cat "$d/dm/name")" = "vader" ]; then
            DEV="/dev/${{d##*/}}"
        fi
    done
    [ -n "$DEV" ] || sleep 1
    i=$((i + 1))
done
if [ -n "$DEV" ]; then
    mkdir -p /dev/mapper
    ln -sf "../${{DEV##*/}}" {MAPPED_ISO}
    udevadm settle 2>/dev/null || true
fi
)
"#
    );
    BootPlan {
        family: Family::DebianLive,
        kernel: String::from("/live/vmlinuz"),
        initrd: String::from("/live/initrd.img"),
        cmdline: format!(
            "boot=live union=overlay username=user config components loglevel=3 noswap net.ifnames=0 nosplash ocs_1_cpu_udev scsi_mod.use_blk_mq=0 nvme.poll_queues=1 live-media={MAPPED_ISO}"
        ),
        files: vec![InjectedFile::file(
            "usr/lib/live/boot/0009-vader",
            FILE_MODE,
            hook.into_bytes(),
        )],
    }
}

/// Plan for Alpine Linux standard install media.
///
/// Alpine's initrd uses mdev and `nlplug-findfs` instead of udev, and ships
/// neither `dmsetup` nor `ntfs3`. Vader therefore extracts `ntfs3.ko` from the
/// ISO's `modloop-lts` SquashFS image and injects an `rdinit` wrapper that
/// mounts the NTFS volume, attaches the ISO to `/dev/loop0`, and then hands
/// control to Alpine's original `/init`.
fn alpine_plan<V: IsoView>(
    volume: &mut V,
    ctx: &ProfileContext<'_>,
) -> Result<BootPlan, PlanError> {
    let version = alpine_kernel_version(volume)?;
    let module_path = format!("modules/{version}/kernel/fs/ntfs3/ntfs3.ko");
    let ntfs3 = squashfs::extract_file(volume, "/boot/modloop-lts", &module_path)?;

    let script = r#"#!/bin/sh
# Generated by Vader: expose the selected ISO as a loop block device so Alpine's
# own initrd finds its boot repository and modloop.
PATH=/bin:/sbin:/usr/bin:/usr/sbin
export PATH
BB=/bin/busybox

$BB mkdir -p /vader-dev /vader-ntfs /vader-sys
$BB mount -t devtmpfs devtmpfs /vader-dev
if [ ! -c /vader-dev/null ]; then
    echo "Vader: cannot mount devtmpfs"
    exec /bin/sh
fi
$BB mount -t sysfs sysfs /vader-sys 2>/dev/null || true

if ! $BB insmod /vader/ntfs3.ko; then
    echo "Vader: cannot load ntfs3 from the Alpine modloop"
    exec /bin/sh
fi

# Alpine's /init normally loads these from the initrd after starting; do it
# early so the USB/NVMe/SATA volume containing the data partition exists.
$BB modprobe -a loop xhci-pci ehci-pci ohci-pci uhci-hcd usb-storage uas sd_mod scsi_mod ahci nvme 2>/dev/null || true
i=0
while [ ! -b /vader-dev/loop0 ] && [ "$i" -lt 10 ]; do
    i=$((i + 1))
    $BB sleep 1
done
if [ ! -b /vader-dev/loop0 ]; then
    echo "Vader: loop device is not available"
    exec /bin/sh
fi

UUID=$($BB cat /vader.uuid)
ISO=$($BB cat /vader.iso)
NTFS=
try=0
while [ -z "$NTFS" ] && [ "$try" -lt 30 ]; do
    for dev in /vader-dev/hd* /vader-dev/sd* /vader-dev/vd* /vader-dev/xvd* /vader-dev/nvme* /vader-dev/mmcblk*; do
        [ -b "$dev" ] || continue
        case "$dev" in
            *[0-9]) ;;
            *) continue ;;
        esac
        if $BB mount -t ntfs3 -o ro "$dev" /vader-ntfs 2>/dev/null ||
           $BB mount -t ntfs3 -o ro,force "$dev" /vader-ntfs 2>/dev/null; then
            if [ -f "/vader-ntfs/$ISO" ]; then
                NTFS="$dev"
                break
            fi
            $BB umount /vader-ntfs 2>/dev/null || true
        fi
    done
    [ -n "$NTFS" ] || { try=$((try + 1)); $BB sleep 1; }
done

if [ -z "$NTFS" ]; then
    echo "Vader: NTFS volume $UUID containing $ISO was not found"
    exec /bin/sh
fi

if ! $BB losetup /vader-dev/loop0 "/vader-ntfs/$ISO"; then
    echo "Vader: cannot attach $ISO to /dev/loop0"
    exec /bin/sh
fi

$BB umount /vader-ntfs 2>/dev/null || true
$BB umount /vader-sys 2>/dev/null || true
$BB umount /vader-dev 2>/dev/null || true
exec /init
"#;

    Ok(BootPlan {
        family: Family::Alpine,
        kernel: String::from("/boot/vmlinuz-lts"),
        initrd: String::from("/boot/initramfs-lts"),
        cmdline: String::from("modules=loop,squashfs,sd-mod,usb-storage quiet rdinit=/vader-init"),
        files: vec![
            InjectedFile::dir("vader", DIR_MODE),
            InjectedFile::file("vader/ntfs3.ko", FILE_MODE, ntfs3),
            InjectedFile::file("vader-init", SCRIPT_MODE, script.as_bytes().to_vec()),
            InjectedFile::file(
                "vader.uuid",
                FILE_MODE,
                format!("{}\n", ctx.ntfs_uuid).into_bytes(),
            ),
            InjectedFile::file(
                "vader.iso",
                FILE_MODE,
                format!("{}\n", ctx.iso_name).into_bytes(),
            ),
        ],
    })
}

/// Read the Alpine kernel version from the boot directory's System.map or
/// config file, which matches the versioned directory inside modloop.
fn alpine_kernel_version<V: IsoView>(volume: &mut V) -> Result<String, PlanError> {
    let mut names = volume.list_dir("/boot")?;
    names.sort();
    for prefix in ["System.map-", "config-"] {
        for name in &names {
            if let Some(version) = name.strip_prefix(prefix) {
                let valid = !version.is_empty()
                    && version.bytes().all(|b| {
                        b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'+')
                    });
                if valid {
                    return Ok(String::from(version));
                }
            }
        }
    }
    Err(PlanError::Unsupported(
        "Alpine ISO has no kernel version file in /boot",
    ))
}

/// Plan for Proxmox VE installer images.
///
/// Proxmox's initrd has neither `dmsetup` nor the Debian installer hooks, but
/// it ships the `ntfs3` kernel module and its init script scans block devices
/// for an ISO containing a matching `.pve-cd-id.txt`. Vader replaces the
/// initial `/init` with a wrapper (`rdinit=`) that mounts the NTFS volume,
/// attaches the ISO to `/dev/loop0`, adds loop devices to the init script's
/// scan list, and then executes the original init script.
fn proxmox_plan(ctx: &ProfileContext<'_>) -> BootPlan {
    let script = r#"#!/bin/sh
# Generated by Vader: expose the selected ISO as a loop block device so the
# Proxmox installer's own init script finds and mounts it.
PATH=/sbin:/bin:/usr/sbin:/usr/bin
export PATH

mkdir -p /vader-dev /vader-ntfs /vader-sys
mount -t devtmpfs devtmpfs /vader-dev 2>/dev/null || true
mount -t sysfs sysfs /vader-sys 2>/dev/null || true

for mod in xhci-pci ehci-pci ohci-pci uhci-hcd usb-storage uas ahci libahci nvme nvme-core mmc-block sdhci-pci usbhid hid-generic usbkbd ntfs3 ntfs isofs; do
    modprobe -q "$mod" 2>/dev/null || true
done

UUID="$(cat /vader.uuid)"
ISO="$(cat /vader.iso)"
NTFS=
try=0
while [ -z "$NTFS" ] && [ "$try" -lt 30 ]; do
    for dev in /vader-dev/hd* /vader-dev/sd* /vader-dev/vd* /vader-dev/xvd* /vader-dev/nvme* /vader-dev/mmcblk*; do
        [ -b "$dev" ] || continue
        case "$dev" in
            *[0-9]) ;;
            *) continue ;;
        esac
        if mount -t ntfs3 -o ro "$dev" /vader-ntfs 2>/dev/null ||
           mount -t ntfs3 -o ro,force "$dev" /vader-ntfs 2>/dev/null ||
           mount -t ntfs -o ro "$dev" /vader-ntfs 2>/dev/null; then
            if [ -f "/vader-ntfs/$ISO" ]; then
                NTFS="$dev"
                break
            fi
            umount /vader-ntfs 2>/dev/null || true
        fi
    done
    [ -n "$NTFS" ] || { try=$((try + 1)); sleep 1; }
done

if [ -z "$NTFS" ]; then
    echo "Vader: NTFS volume $UUID containing $ISO was not found"
    exec /bin/sh
fi

[ -e /vader-dev/loop-control ] || mknod /vader-dev/loop-control c 10 237 2>/dev/null || true
[ -e /vader-dev/loop0 ] || mknod /vader-dev/loop0 b 7 0 2>/dev/null || true
if ! losetup /vader-dev/loop0 "/vader-ntfs/$ISO"; then
    echo "Vader: cannot attach $ISO to /dev/loop0"
    exec /bin/sh
fi

# Make the Proxmox init script consider loop devices when searching for the ISO.
sed -i 's#/sys/block/hd\*#/sys/block/hd* /sys/block/loop*#' /init
if ! grep -q '/sys/block/loop\*' /init; then
    sed -i '/for i in .*\/sys\/block\//s#for i in #for i in /sys/block/loop* #' /init
fi
exec /init
"#;
    BootPlan {
        family: Family::Proxmox,
        kernel: String::from("/boot/linux26"),
        initrd: String::from("/boot/initrd.img"),
        cmdline: String::from("ro ramdisk_size=16777216 rw quiet splash=silent rdinit=/vader-init"),
        files: vec![
            InjectedFile::file("vader-init", SCRIPT_MODE, script.as_bytes().to_vec()),
            InjectedFile::file(
                "vader.uuid",
                FILE_MODE,
                format!("{}\n", ctx.ntfs_uuid).into_bytes(),
            ),
            InjectedFile::file(
                "vader.iso",
                FILE_MODE,
                format!("{}\n", ctx.iso_name).into_bytes(),
            ),
        ],
    }
}

/// Find a package in the first pool directory that contains a matching file.
fn find_udeb<V: IsoView>(
    volume: &mut V,
    dirs: &[&str],
    matches: &dyn Fn(&str) -> bool,
) -> Result<Option<String>, PlanError> {
    for dir in dirs {
        let mut names = volume.list_dir(dir)?;
        names.sort();
        if let Some(name) = names.iter().find(|name| matches(name)) {
            return Ok(Some(format!("{dir}/{name}")));
        }
    }
    Ok(None)
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn debian_startup(ctx: &ProfileContext<'_>, table: &str) -> String {
    let uuid = ctx.ntfs_uuid;
    format!(
        r#"#!/bin/sh
# Generated by Vader: expose the booted ISO image as device-mapper device "vader".
# The Debian installer's cdrom-detect then finds it as a CD-ROM and mounts it.

PATH=/usr/sbin:/usr/bin:/sbin:/bin
export PATH

[ -e {MAPPED_ISO} ] && exit 0

insmod /vader/dm-mod.ko 2>/dev/null || true
if [ ! -e /dev/mapper/control ]; then
    mkdir -p /dev/mapper
    mknod /dev/mapper/control c 10 236 2>/dev/null || true
fi

PART=/dev/disk/by-uuid/{uuid}
i=0
while [ ! -e "$PART" ] && [ "$i" -lt 15 ]; do
    i=$((i + 1))
    sleep 1
done
[ -e "$PART" ] || exit 0

LD_LIBRARY_PATH=/vader /vader/dmsetup create vader 2>/dev/null <<'VADER_DM' || true
{table}
VADER_DM

DEV=
i=0
while [ -z "$DEV" ] && [ "$i" -lt 15 ]; do
    for d in /sys/block/dm-*; do
        [ -f "$d/dm/name" ] || continue
        if [ "$(cat "$d/dm/name")" = "vader" ]; then
            DEV="/dev/${{d##*/}}"
        fi
    done
    [ -n "$DEV" ] || sleep 1
    i=$((i + 1))
done
if [ -n "$DEV" ]; then
    mkdir -p /dev/mapper
    ln -sf "../${{DEV##*/}}" {MAPPED_ISO}
    udevadm settle 2>/dev/null || true
fi
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deb::test_util::{ar_archive, tar_archive};
    use std::collections::{BTreeMap, BTreeSet};

    /// Mock ISO tree backed by files and their contents.
    struct MockTree {
        label: String,
        files: BTreeMap<&'static str, Vec<u8>>,
    }

    impl MockTree {
        fn new(label: &str, files: &[&'static str]) -> Self {
            let mut tree = Self {
                label: String::from(label),
                files: BTreeMap::new(),
            };
            for path in files {
                tree.files.insert(path, Vec::new());
            }
            tree
        }

        fn add(&mut self, path: &'static str, data: Vec<u8>) {
            self.files.insert(path, data);
        }
    }

    impl IsoView for MockTree {
        fn volume_label(&self) -> &str {
            &self.label
        }

        fn has_file(&mut self, path: &str) -> Result<bool, IsoError> {
            Ok(self.files.contains_key(path))
        }

        fn list_dir(&mut self, path: &str) -> Result<Vec<String>, IsoError> {
            let prefix = format!("{}/", path.trim_end_matches('/'));
            let mut names = BTreeSet::new();
            for key in self.files.keys() {
                if let Some(rest) = key.strip_prefix(&prefix) {
                    if let Some((first, _)) = rest.split_once('/') {
                        names.insert(String::from(first));
                    } else if !rest.is_empty() {
                        names.insert(String::from(rest));
                    }
                }
            }
            Ok(names.into_iter().collect())
        }

        fn read_file(&mut self, path: &str) -> Result<Vec<u8>, IsoError> {
            self.files
                .get(path)
                .cloned()
                .ok_or(IsoError::InvalidArgument)
        }
    }

    const UUID: &str = "088EA7E0469FBE94";
    const TABLE: &str = "0 12288476 linear /dev/disk/by-uuid/088EA7E0469FBE94 8";

    fn ctx() -> ProfileContext<'static> {
        ProfileContext {
            ntfs_uuid: UUID,
            dm_table: TABLE,
            iso_name: "test.iso",
        }
    }

    fn file<'a>(plan: &'a BootPlan, path: &str) -> &'a InjectedFile {
        plan.files
            .iter()
            .find(|f| f.path == path)
            .unwrap_or_else(|| panic!("missing injected file {path}"))
    }

    #[test]
    fn plans_casper_images_with_either_initrd_name() {
        for initrd in ["/casper/initrd", "/casper/initrd.lz"] {
            let mut tree = MockTree::new(
                "elementary OS",
                &[
                    "/casper/vmlinuz",
                    "/casper/initrd",
                    "/casper/initrd.lz",
                    "/casper/initrd.gz",
                ],
            );
            // Hide the other candidates to select the requested one.
            tree.files = ["/casper/vmlinuz", initrd]
                .into_iter()
                .map(|path| (path, Vec::new()))
                .collect();
            let plan = plan(&mut tree, &ctx()).unwrap();
            assert_eq!(plan.family, Family::Casper);
            assert_eq!(plan.kernel, "/casper/vmlinuz");
            assert_eq!(plan.initrd, initrd);
            assert_eq!(
                plan.cmdline,
                "boot=casper quiet splash live-media=/dev/mapper/vader"
            );
            assert_eq!(plan.files.len(), 2);
            assert!(plan.files.iter().all(|f| !f.path.starts_with('/')));

            let param = file(&plan, "conf/param.conf");
            assert_eq!(param.mode, 0o644);
            assert_eq!(param.data, b"LIVEMEDIA=/dev/mapper/vader\n");

            let scan = file(&plan, "scripts/casper-premount/20iso_scan");
            assert_eq!(scan.mode, 0o755);
            let script = String::from_utf8(scan.data.clone()).unwrap();
            assert!(script.starts_with("#!/bin/sh\n"));
            assert!(script.contains(&format!("PART=/dev/disk/by-uuid/{UUID}")));
            assert!(script.contains(TABLE));
            assert!(script.contains("dmsetup create vader"));
            assert!(script.contains("<<'VADER_DM'"));
            assert!(script.contains("VADER_DM\n    udevadm settle"));
            assert!(script.ends_with("fi\n"));
        }
    }

    #[test]
    fn casper_initrd_candidates_follow_priority() {
        let mut tree = MockTree::new(
            "Ubuntu",
            &["/casper/vmlinuz", "/casper/initrd", "/casper/initrd.lz"],
        );
        let plan = plan(&mut tree, &ctx()).unwrap();
        assert_eq!(plan.initrd, "/casper/initrd");
    }

    #[test]
    fn plans_fedora_dracut_live_images() {
        let mut tree = MockTree::new(
            "Fedora-WS-Live-45",
            &["/boot/x86_64/loader/linux", "/boot/x86_64/loader/initrd"],
        );
        let plan = plan(&mut tree, &ctx()).unwrap();
        assert_eq!(plan.family, Family::DracutLive);
        assert_eq!(plan.kernel, "/boot/x86_64/loader/linux");
        assert_eq!(plan.initrd, "/boot/x86_64/loader/initrd");
        assert_eq!(
            plan.cmdline,
            "quiet rhgb root=live:CDLABEL=Fedora-WS-Live-45 rd.live.image"
        );
        assert_eq!(plan.files.len(), 2);

        let rules = file(&plan, "usr/lib/udev/rules.d/99-vader.rules");
        assert_eq!(rules.mode, 0o644);
        let rules = String::from_utf8(rules.data.clone()).unwrap();
        assert!(rules.contains("SUBSYSTEM==\"block\""));
        assert!(rules.contains("ENV{ID_FS_TYPE}==\"ntfs\""));
        assert!(rules.contains(&format!("ENV{{ID_FS_UUID}}==\"{UUID}\"")));
        assert!(rules.contains("RUN+=\"/usr/bin/vader-dm\""));
        assert!(rules.ends_with('\n'));

        let helper = file(&plan, "usr/bin/vader-dm");
        assert_eq!(helper.mode, 0o755);
        let helper = String::from_utf8(helper.data.clone()).unwrap();
        assert!(helper.starts_with("#!/bin/sh\n"));
        assert!(helper.contains("modprobe dm_mod"));
        assert!(helper.contains(TABLE));
        assert!(helper.contains("dmsetup create vader"));
        assert!(helper.contains("<<'VADER_DM'"));
        assert!(!helper.contains("udevadm settle"));
    }

    #[test]
    fn plans_archiso_images() {
        let mut tree = MockTree::new(
            "ARCH_202612",
            &[
                "/arch/boot/x86_64/vmlinuz-linux",
                "/arch/boot/x86_64/initramfs-linux.img",
            ],
        );
        let plan = plan(&mut tree, &ctx()).unwrap();
        assert_eq!(plan.family, Family::Archiso);
        assert_eq!(plan.kernel, "/arch/boot/x86_64/vmlinuz-linux");
        assert_eq!(plan.initrd, "/arch/boot/x86_64/initramfs-linux.img");
        assert_eq!(
            plan.cmdline,
            "archisobasedir=arch archisodevice=/dev/mapper/vader quiet"
        );
        assert_eq!(plan.files.len(), 2);

        let rules = file(&plan, "usr/lib/udev/rules.d/99-vader.rules");
        assert_eq!(rules.mode, 0o644);
        let rules = String::from_utf8(rules.data.clone()).unwrap();
        assert!(rules.contains("SUBSYSTEM==\"block\""));
        assert!(rules.contains(&format!("ENV{{ID_FS_UUID}}==\"{UUID}\"")));
        assert!(rules.contains("RUN+=\"/usr/bin/vader-dm\""));

        let helper = file(&plan, "usr/bin/vader-dm");
        assert_eq!(helper.mode, 0o755);
        let helper = String::from_utf8(helper.data.clone()).unwrap();
        assert!(helper.contains(TABLE));
        assert!(helper.contains("dmsetup create vader"));
    }

    #[test]
    fn plans_systemrescue_archiso_images() {
        let mut tree = MockTree::new(
            "RESCUE1304",
            &[
                "/sysresccd/.imageinfo",
                "/sysresccd/VERSION",
                "/sysresccd/boot/x86_64/vmlinuz",
                "/sysresccd/boot/x86_64/sysresccd.img",
                "/sysresccd/boot/intel_ucode.img",
                "/sysresccd/boot/amd_ucode.img",
            ],
        );
        let plan = plan(&mut tree, &ctx()).unwrap();
        assert_eq!(plan.family, Family::Archiso);
        assert_eq!(plan.kernel, "/sysresccd/boot/x86_64/vmlinuz");
        assert_eq!(plan.initrd, "/sysresccd/boot/x86_64/sysresccd.img");
        assert_eq!(
            plan.cmdline,
            "archisobasedir=sysresccd archisodevice=/dev/mapper/vader iomem=relaxed quiet"
        );
        assert_eq!(plan.files.len(), 2);

        let rules = file(&plan, "usr/lib/udev/rules.d/99-vader.rules");
        assert_eq!(rules.mode, 0o644);
        let rules = String::from_utf8(rules.data.clone()).unwrap();
        assert!(rules.contains("SUBSYSTEM==\"block\""));
        assert!(rules.contains(&format!("ENV{{ID_FS_UUID}}==\"{UUID}\"")));
        assert!(rules.contains("RUN+=\"/usr/bin/vader-dm\""));

        let helper = file(&plan, "usr/bin/vader-dm");
        assert_eq!(helper.mode, 0o755);
        let helper = String::from_utf8(helper.data.clone()).unwrap();
        assert!(helper.contains(TABLE));
        assert!(helper.contains("dmsetup create vader"));
    }

    #[test]
    fn rejects_arch_iso_without_initrd() {
        let mut tree = MockTree::new("ARCH_202612", &["/arch/boot/x86_64/vmlinuz-linux"]);
        assert_eq!(
            plan(&mut tree, &ctx()),
            Err(PlanError::Unsupported(
                "Arch ISO initrd not found in the ISO"
            ))
        );
    }

    #[test]
    fn plans_anaconda_installer_images() {
        let mut tree = MockTree::new(
            "CentOS-Stream-10-BaseOS-x86_64",
            &["/images/pxeboot/vmlinuz", "/images/pxeboot/initrd.img"],
        );
        let plan = plan(&mut tree, &ctx()).unwrap();
        assert_eq!(plan.family, Family::Anaconda);
        assert_eq!(plan.kernel, "/images/pxeboot/vmlinuz");
        assert_eq!(plan.initrd, "/images/pxeboot/initrd.img");
        assert_eq!(
            plan.cmdline,
            "inst.stage2=hd:LABEL=CentOS-Stream-10-BaseOS-x86_64 quiet"
        );
        assert_eq!(plan.files.len(), 2);
        assert!(plan.files.iter().any(|f| f.path == "usr/bin/vader-dm"));
        assert!(plan
            .files
            .iter()
            .any(|f| f.path == "usr/lib/udev/rules.d/99-vader.rules"));
    }

    fn deb_tree(module_path: &'static str, module_data: &[u8]) -> MockTree {
        let mut tree = MockTree::new(
            "Debian 13.8.0 amd64 n",
            &[
                "/install.amd/vmlinuz",
                "/install.amd/initrd.gz",
                "/boot/grub/grub.cfg",
            ],
        );
        let md_mod = ar_archive(&[
            ("debian-binary", b"2.0\n"),
            ("data.tar", &tar_archive(&[(module_path, module_data)])),
        ]);
        tree.add(
            "/pool/main/l/linux-signed-amd64/md-modules-6.12.117+deb13-amd64-di_6.12.117-1_amd64.udeb",
            md_mod,
        );
        let dmsetup = ar_archive(&[
            ("debian-binary", b"2.0\n"),
            (
                "data.tar",
                &tar_archive(&[("./usr/sbin/dmsetup", b"dmsetup-binary")]),
            ),
        ]);
        tree.add(
            "/pool/main/l/lvm2/dmsetup-udeb_1.02.205-2_amd64.udeb",
            dmsetup,
        );
        let libdevmapper = ar_archive(&[
            ("debian-binary", b"2.0\n"),
            (
                "data.tar",
                &tar_archive(&[(
                    "./usr/lib/x86_64-linux-gnu/libdevmapper.so.1.02.1",
                    b"libdevmapper-binary",
                )]),
            ),
        ]);
        tree.add(
            "/pool/main/l/lvm2/libdevmapper1.02.1-udeb_1.02.205-2_amd64.udeb",
            libdevmapper,
        );
        tree
    }

    #[test]
    fn plans_debian_installer_images() {
        let mut tree = deb_tree(
            "./lib/modules/6.12.117+deb13-amd64/kernel/drivers/md/dm-mod.ko",
            b"module-bytes",
        );
        let plan = plan(&mut tree, &ctx()).unwrap();
        assert_eq!(plan.family, Family::Debian);
        assert_eq!(plan.kernel, "/install.amd/vmlinuz");
        assert_eq!(plan.initrd, "/install.amd/initrd.gz");
        assert_eq!(plan.cmdline, "vga=788 --- quiet");

        let dir = file(&plan, "vader");
        assert!(dir.is_dir);
        assert_eq!(dir.mode, 0o755);
        assert!(dir.data.is_empty());

        let module = file(&plan, "vader/dm-mod.ko");
        assert!(!module.is_dir);
        assert_eq!(module.mode, 0o644);
        assert_eq!(module.data, b"module-bytes");

        let dmsetup = file(&plan, "vader/dmsetup");
        assert_eq!(dmsetup.mode, 0o755);
        assert_eq!(dmsetup.data, b"dmsetup-binary");

        let lib = file(&plan, "vader/libdevmapper.so.1.02.1");
        assert_eq!(lib.mode, 0o644);
        assert_eq!(lib.data, b"libdevmapper-binary");

        let rules = file(&plan, "etc/udev/rules.d/99-vader.rules");
        assert_eq!(rules.mode, 0o644);
        let rules = String::from_utf8(rules.data.clone()).unwrap();
        assert!(rules.contains("KERNEL==\"dm-*\""));
        assert!(rules.contains("ATTR{dm/name}==\"vader\""));
        assert!(rules.contains("ENV{ID_CDROM}=\"1\""));
        assert!(rules.contains("ENV{SYSTEMD_READY}=\"1\""));
        assert!(rules.ends_with('\n'));

        for path in [
            "lib/debian-installer-startup.d/S70vader",
            "usr/lib/debian-installer-startup.d/S70vader",
        ] {
            let hook = file(&plan, path);
            assert_eq!(hook.mode, 0o755);
            let script = String::from_utf8(hook.data.clone()).unwrap();
            assert!(script.starts_with("#!/bin/sh\n"));
            assert!(script.contains("insmod /vader/dm-mod.ko"));
            assert!(script.contains(&format!("PART=/dev/disk/by-uuid/{UUID}")));
            assert!(script.contains(TABLE));
            assert!(script.contains("LD_LIBRARY_PATH=/vader /vader/dmsetup create vader"));
            assert!(script.contains("<<'VADER_DM'"));
            assert!(script.contains("/sys/block/dm-*"));
            assert!(script.contains("ln -sf \"../${DEV##*/}\" /dev/mapper/vader"));
            assert!(script.contains("udevadm settle"));
        }
    }

    #[test]
    fn plans_kali_installer_images() {
        let mut tree = deb_tree(
            "./lib/modules/6.12.117+kali-amd64/kernel/drivers/md/dm-mod.ko",
            b"module-bytes",
        );
        tree.label = String::from("Kali Linux amd64 1");
        tree.add("/simple-cdd/default.preseed", b"preseed\n".to_vec());
        tree.add("/simple-cdd/kali.preseed", b"kali preseed\n".to_vec());

        let plan = plan(&mut tree, &ctx()).unwrap();
        assert_eq!(plan.family, Family::Kali);
        assert_eq!(plan.kernel, "/install.amd/vmlinuz");
        assert_eq!(plan.initrd, "/install.amd/initrd.gz");
        assert_eq!(
            plan.cmdline,
            "net.ifnames=0 preseed/file=/cdrom/simple-cdd/default.preseed \
             simple-cdd/profiles=kali,offline desktop=xfce vga=788 --- quiet"
        );
        assert_eq!(file(&plan, "vader/dm-mod.ko").data, b"module-bytes");
        assert!(file(&plan, "usr/lib/debian-installer-startup.d/S70vader")
            .data
            .starts_with(b"#!/bin/sh\n"));
    }

    #[test]
    fn decompresses_xz_debian_dm_module() {
        let mut tree = deb_tree(
            "./lib/modules/6.12.117+deb13-amd64/kernel/drivers/md/dm-mod.ko.xz",
            crate::deb::XZ_FIXTURE,
        );
        let plan = plan(&mut tree, &ctx()).unwrap();
        assert_eq!(file(&plan, "vader/dm-mod.ko").data, b"vader-dm-mod");
    }

    #[test]
    fn rejects_debian_iso_without_helper_packages() {
        let mut tree = MockTree::new(
            "Debian 13.8.0 amd64 n",
            &["/install.amd/vmlinuz", "/install.amd/initrd.gz"],
        );
        assert_eq!(
            plan(&mut tree, &ctx()),
            Err(PlanError::Unsupported(
                "Debian ISO pool has no md-modules package"
            ))
        );
    }

    #[test]
    fn plans_debian_live_images() {
        let mut tree = MockTree::new(
            "GParted-live",
            &[
                "/live/vmlinuz",
                "/live/initrd.img",
                "/live/filesystem.squashfs",
            ],
        );
        let plan = plan(&mut tree, &ctx()).unwrap();
        assert_eq!(plan.family, Family::DebianLive);
        assert_eq!(plan.kernel, "/live/vmlinuz");
        assert_eq!(plan.initrd, "/live/initrd.img");
        assert_eq!(
            plan.cmdline,
            "boot=live union=overlay username=user config components loglevel=3 noswap net.ifnames=0 nosplash ocs_1_cpu_udev scsi_mod.use_blk_mq=0 nvme.poll_queues=1 live-media=/dev/mapper/vader"
        );

        assert_eq!(plan.files.len(), 1);
        let hook = &plan.files[0];
        assert_eq!(hook.path, "usr/lib/live/boot/0009-vader");
        assert_eq!(hook.mode, 0o644);
        let script = String::from_utf8(hook.data.clone()).unwrap();
        assert!(script.contains("modprobe -q dm-mod"));
        assert!(script.contains("dmsetup create vader"));
        assert!(script.contains(TABLE));
        assert!(script.contains(&format!("PART=/dev/disk/by-uuid/{UUID}")));
        assert!(script.contains("ln -sf \"../${DEV##*/}\" /dev/mapper/vader"));
        assert!(script.contains("udevadm settle"));
    }

    #[test]
    fn plans_alpine_standard_images() {
        let module_data: Vec<u8> = (0..5000u32).map(|i| (i % 239) as u8).collect();
        let modloop = crate::squashfs::test_util::single_file_image(&module_data, false);
        let mut tree = MockTree::new(
            "alpine-std 3.25.1 x86_64",
            &[
                "/.alpine-release",
                "/boot/vmlinuz-lts",
                "/boot/initramfs-lts",
                "/boot/modloop-lts",
                "/boot/System.map-7.3.9-0-lts",
            ],
        );
        tree.add("/boot/modloop-lts", modloop);
        let ctx = ProfileContext {
            ntfs_uuid: UUID,
            dm_table: TABLE,
            iso_name: "alpine-standard-3.25.1-x86_64.iso",
        };
        let plan = plan(&mut tree, &ctx).unwrap();
        assert_eq!(plan.family, Family::Alpine);
        assert_eq!(plan.kernel, "/boot/vmlinuz-lts");
        assert_eq!(plan.initrd, "/boot/initramfs-lts");
        assert_eq!(
            plan.cmdline,
            "modules=loop,squashfs,sd-mod,usb-storage quiet rdinit=/vader-init"
        );

        let dir = file(&plan, "vader");
        assert!(dir.is_dir);
        assert_eq!(dir.mode, 0o755);
        assert_eq!(file(&plan, "vader/ntfs3.ko").data, module_data);

        let init = file(&plan, "vader-init");
        assert_eq!(init.mode, 0o755);
        let script = String::from_utf8(init.data.clone()).unwrap();
        assert!(script.starts_with("#!/bin/sh\n"));
        assert!(script.contains("mount -t devtmpfs devtmpfs /vader-dev"));
        assert!(script.contains("insmod /vader/ntfs3.ko"));
        assert!(script.contains("modprobe -a loop xhci-pci ehci-pci"));
        assert!(script.contains("$BB umount /vader-sys"));
        assert!(script.contains("mount -t ntfs3 -o ro \"$dev\" /vader-ntfs"));
        assert!(script.contains("losetup /vader-dev/loop0 \"/vader-ntfs/$ISO\""));
        assert!(script.ends_with("exec /init\n"));

        assert_eq!(
            file(&plan, "vader.uuid").data,
            format!("{UUID}\n").into_bytes()
        );
        assert_eq!(
            file(&plan, "vader.iso").data,
            b"alpine-standard-3.25.1-x86_64.iso\n"
        );
    }

    #[test]
    fn rejects_alpine_iso_without_modloop() {
        let mut tree = MockTree::new(
            "alpine-std 3.25.1 x86_64",
            &[
                "/.alpine-release",
                "/boot/vmlinuz-lts",
                "/boot/initramfs-lts",
            ],
        );
        assert_eq!(
            plan(&mut tree, &ctx()),
            Err(PlanError::Unsupported(
                "Alpine modloop not found in the ISO"
            ))
        );
    }

    #[test]
    fn plans_proxmox_installer_images() {
        let mut tree = MockTree::new(
            "PVE",
            &["/.pve-cd-id.txt", "/boot/linux26", "/boot/initrd.img"],
        );
        let ctx = ProfileContext {
            ntfs_uuid: UUID,
            dm_table: TABLE,
            iso_name: "proxmox-ve_9.3-1.iso",
        };
        let plan = plan(&mut tree, &ctx).unwrap();
        assert_eq!(plan.family, Family::Proxmox);
        assert_eq!(plan.kernel, "/boot/linux26");
        assert_eq!(plan.initrd, "/boot/initrd.img");
        assert_eq!(
            plan.cmdline,
            "ro ramdisk_size=16777216 rw quiet splash=silent rdinit=/vader-init"
        );

        let init = file(&plan, "vader-init");
        assert_eq!(init.mode, 0o755);
        let script = String::from_utf8(init.data.clone()).unwrap();
        assert!(script.starts_with("#!/bin/sh\n"));
        assert!(script.contains("mount -t ntfs3 -o ro \"$dev\" /vader-ntfs"));
        assert!(script.contains("if [ -f \"/vader-ntfs/$ISO\" ]"));
        assert!(script.contains("losetup /vader-dev/loop0 \"/vader-ntfs/$ISO\""));
        assert!(script.contains("s#/sys/block/hd\\*#/sys/block/hd* /sys/block/loop*#"));
        assert!(script.contains("exec /init"));

        assert_eq!(
            file(&plan, "vader.uuid").data,
            format!("{UUID}\n").into_bytes()
        );
        assert_eq!(file(&plan, "vader.iso").data, b"proxmox-ve_9.3-1.iso\n");
    }

    #[test]
    fn rejects_systemrescue_iso_without_initrd() {
        let mut tree = MockTree::new("RESCUE1304", &["/sysresccd/boot/x86_64/vmlinuz"]);
        assert_eq!(
            plan(&mut tree, &ctx()),
            Err(PlanError::Unsupported(
                "SystemRescue initrd not found in the ISO"
            ))
        );
    }

    #[test]
    fn rejects_proxmox_iso_without_initrd() {
        let mut tree = MockTree::new("PVE", &["/.pve-cd-id.txt", "/boot/linux26"]);
        assert_eq!(
            plan(&mut tree, &ctx()),
            Err(PlanError::Unsupported(
                "Proxmox installer initrd not found in the ISO"
            ))
        );
    }

    #[test]
    fn rejects_unsupported_and_invalid_inputs() {
        let mut windows = MockTree::new(
            "CCCOMA_X64FRE_RU-RU_DV9",
            &["/sources/boot.wim", "/sources/install.wim"],
        );
        assert_eq!(
            plan(&mut windows, &ctx()),
            Err(PlanError::Unsupported(
                "Windows images are not supported yet"
            ))
        );

        let mut unknown = MockTree::new("DATA", &["/readme.txt"]);
        assert!(matches!(
            plan(&mut unknown, &ctx()),
            Err(PlanError::Unsupported(_))
        ));

        let mut fedora = MockTree::new(
            "Fedora WS Live",
            &["/boot/x86_64/loader/linux", "/boot/x86_64/loader/initrd"],
        );
        assert_eq!(
            plan(&mut fedora, &ctx()),
            Err(PlanError::Unsupported(
                "ISO volume label cannot be used in a kernel command line"
            ))
        );

        let mut empty_label = MockTree::new(
            "   ",
            &["/boot/x86_64/loader/linux", "/boot/x86_64/loader/initrd"],
        );
        assert!(matches!(
            plan(&mut empty_label, &ctx()),
            Err(PlanError::Unsupported(_))
        ));

        let mut casper = MockTree::new("Ubuntu", &["/casper/vmlinuz", "/casper/initrd"]);
        let bad_uuid = ProfileContext {
            ntfs_uuid: "not-a-uuid",
            dm_table: TABLE,
            iso_name: "test.iso",
        };
        assert_eq!(
            plan(&mut casper, &bad_uuid),
            Err(PlanError::Unsupported("invalid NTFS volume UUID"))
        );
        let empty_table = ProfileContext {
            ntfs_uuid: UUID,
            dm_table: "\n",
            iso_name: "test.iso",
        };
        assert_eq!(
            plan(&mut casper, &empty_table),
            Err(PlanError::Unsupported("empty device-mapper table"))
        );
    }

    #[test]
    fn table_trailing_newline_is_tolerated() {
        let mut tree = MockTree::new("Ubuntu", &["/casper/vmlinuz", "/casper/initrd"]);
        let ctx = ProfileContext {
            ntfs_uuid: UUID,
            dm_table: "0 100 linear /dev/disk/by-uuid/088EA7E0469FBE94 8\n",
            iso_name: "test.iso",
        };
        let plan = plan(&mut tree, &ctx).unwrap();
        let script = String::from_utf8(
            file(&plan, "scripts/casper-premount/20iso_scan")
                .data
                .clone(),
        )
        .unwrap();
        assert!(script.contains("0 100 linear /dev/disk/by-uuid/088EA7E0469FBE94 8\nVADER_DM\n"));
    }
}
