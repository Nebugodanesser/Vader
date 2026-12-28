//! Distro boot profiles: choose kernel/initrd paths, build the kernel command
//! line, and generate the files appended to the initrd.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use vader_iso::{Error as IsoError, IsoImage, ReadAt};

/// Permission bits for generated configuration files.
const FILE_MODE: u32 = 0o644;
/// Permission bits for generated scripts.
const SCRIPT_MODE: u32 = 0o755;

/// Mapping device exposed by the injected initramfs scripts.
pub const MAPPED_ISO: &str = "/dev/mapper/vader";

/// A file appended to the initrd.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InjectedFile {
    /// Path inside the initramfs, without a leading slash.
    pub path: String,
    /// Permission bits; the file type is implied.
    pub mode: u32,
    /// File contents.
    pub data: Vec<u8>,
}

/// Boot family whose initramfs knows how to mount an ISO from a block device.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Family {
    /// Ubuntu, elementary OS and other casper-based live systems.
    Casper,
    /// Fedora and other dracut live images using `root=live:CDLABEL=`.
    DracutLive,
    /// CentOS Stream, RHEL and derived installer DVDs using anaconda.
    Anaconda,
}

/// Host-side inputs needed to describe how the ISO is exposed to the kernel.
#[derive(Clone, Copy, Debug)]
pub struct ProfileContext<'a> {
    /// NTFS volume UUID (uppercase 16-digit hex) holding the ISO file.
    pub ntfs_uuid: &'a str,
    /// Device-mapper table lines mapping the ISO file's extents.
    pub dm_table: &'a str,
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
}

impl From<IsoError> for PlanError {
    fn from(err: IsoError) -> Self {
        PlanError::Iso(err)
    }
}

/// Minimal view of an ISO volume needed for profile detection.
pub trait IsoView {
    /// Volume label from the primary volume descriptor.
    fn volume_label(&self) -> &str;
    /// True when `path` names a regular file in the image.
    fn has_file(&mut self, path: &str) -> Result<bool, IsoError>;
}

impl<R: ReadAt> IsoView for IsoImage<R> {
    fn volume_label(&self) -> &str {
        IsoImage::volume_label(self)
    }

    fn has_file(&mut self, path: &str) -> Result<bool, IsoError> {
        Ok(self.lookup(path)?.is_some_and(|entry| !entry.is_dir))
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

    // CentOS Stream / RHEL / derived installer DVDs (anaconda stage2).
    if volume.has_file("/images/pxeboot/vmlinuz")? {
        for initrd in ["/images/pxeboot/initrd.img", "/images/pxeboot/initrd"] {
            if volume.has_file(initrd)? {
                let label = live_label(volume)?;
                return Ok(anaconda_plan(initrd, label, ctx, table));
            }
        }
    }

    if volume.has_file("/install.amd/vmlinuz")? || volume.has_file("/install.amd/initrd.gz")? {
        return Err(PlanError::Unsupported(
            "Debian installer images are not supported yet",
        ));
    }
    if volume.has_file("/sources/boot.wim")? || volume.has_file("/sources/install.wim")? {
        return Err(PlanError::Unsupported(
            "Windows images are not supported yet",
        ));
    }
    Err(PlanError::Unsupported(
        "no supported Linux kernel and initrd found on this ISO",
    ))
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
        files: alloc::vec![
            InjectedFile {
                path: String::from("conf/param.conf"),
                mode: FILE_MODE,
                data: param.into_bytes(),
            },
            InjectedFile {
                path: String::from("scripts/casper-premount/20iso_scan"),
                mode: SCRIPT_MODE,
                data: scan.into_bytes(),
            },
        ],
    }
}

fn dracut_plan(initrd: &str, label: &str, ctx: &ProfileContext<'_>, table: &str) -> BootPlan {
    BootPlan {
        family: Family::DracutLive,
        kernel: String::from("/boot/x86_64/loader/linux"),
        initrd: String::from(initrd),
        cmdline: format!("quiet rhgb root=live:CDLABEL={label} rd.live.image"),
        files: dracut_files(ctx, table),
    }
}

fn anaconda_plan(initrd: &str, label: &str, ctx: &ProfileContext<'_>, table: &str) -> BootPlan {
    BootPlan {
        family: Family::Anaconda,
        kernel: String::from("/images/pxeboot/vmlinuz"),
        initrd: String::from(initrd),
        cmdline: format!("inst.stage2=hd:LABEL={label} quiet"),
        files: dracut_files(ctx, table),
    }
}

/// Files used by dracut-based initramfs images (Fedora and anaconda).
///
/// systemd-udevd runs after dracut's command-line hooks, so Vader reacts to
/// the NTFS partition's udev event: a rule runs a helper that creates the
/// `/dev/mapper/vader` mapping with `dmsetup`. udev then probes the mapped
/// device as ISO 9660, publishes `/dev/disk/by-label/<label>`, and the
/// distro's own rules start the live/installer boot. The helper is installed
/// in `/usr/bin`, which is a real directory in both Fedora and anaconda
/// initrds (`/usr/sbin` is a symlink to `bin` on Fedora).
fn dracut_files(ctx: &ProfileContext<'_>, table: &str) -> Vec<InjectedFile> {
    let uuid = ctx.ntfs_uuid;
    let rules = format!(
        "# Generated by Vader: map the NTFS-backed ISO image when its partition appears.\n\
         SUBSYSTEM==\"block\", ACTION!=\"remove\", ENV{{ID_FS_TYPE}}==\"ntfs\", \
         ENV{{ID_FS_UUID}}==\"{uuid}\", RUN+=\"/usr/bin/vader-dm\"\n"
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
    alloc::vec![
        InjectedFile {
            path: String::from("etc/udev/rules.d/99-vader.rules"),
            mode: FILE_MODE,
            data: rules.into_bytes(),
        },
        InjectedFile {
            path: String::from("usr/bin/vader-dm"),
            mode: SCRIPT_MODE,
            data: helper.into_bytes(),
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    /// Mock ISO tree backed by a set of regular file paths.
    struct MockTree {
        label: String,
        files: BTreeSet<&'static str>,
    }

    impl MockTree {
        fn new(label: &str, files: &[&'static str]) -> Self {
            Self {
                label: String::from(label),
                files: files.iter().copied().collect(),
            }
        }
    }

    impl IsoView for MockTree {
        fn volume_label(&self) -> &str {
            &self.label
        }

        fn has_file(&mut self, path: &str) -> Result<bool, IsoError> {
            Ok(self.files.contains(path))
        }
    }

    const UUID: &str = "088EA7E0469FBE94";
    const TABLE: &str = "0 12288476 linear /dev/disk/by-uuid/088EA7E0469FBE94 8";

    fn ctx() -> ProfileContext<'static> {
        ProfileContext {
            ntfs_uuid: UUID,
            dm_table: TABLE,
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
            tree.files = ["/casper/vmlinuz", initrd].into_iter().collect();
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

        let rules = file(&plan, "etc/udev/rules.d/99-vader.rules");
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
            .any(|f| f.path == "etc/udev/rules.d/99-vader.rules"));
    }

    #[test]
    fn rejects_unsupported_and_invalid_inputs() {
        let mut debian = MockTree::new(
            "Debian 13.8.0 amd64 n",
            &["/install.amd/vmlinuz", "/install.amd/initrd.gz"],
        );
        assert_eq!(
            plan(&mut debian, &ctx()),
            Err(PlanError::Unsupported(
                "Debian installer images are not supported yet"
            ))
        );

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
        };
        assert_eq!(
            plan(&mut casper, &bad_uuid),
            Err(PlanError::Unsupported("invalid NTFS volume UUID"))
        );
        let empty_table = ProfileContext {
            ntfs_uuid: UUID,
            dm_table: "\n",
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
