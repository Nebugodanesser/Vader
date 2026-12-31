//! Boot planning shared by the host tools and the UEFI boot engine.
//!
//! Vader boots an ISO image stored as a file on the NTFS data partition
//! without extracting or rewriting it:
//!
//! 1. The ISO file's physical NTFS extents are mapped into
//!    `/dev/mapper/vader` with a device-mapper linear table ([`dm`]).
//! 2. A small `newc` cpio archive ([`cpio`]) with distro-specific setup files
//!    is appended to the ISO's own initrd.
//! 3. The kernel is started with a command line pointing the distro's
//!    initramfs at `/dev/mapper/vader` ([`profile`]).
//!
//! Everything in this crate is host-testable; the UEFI loader itself lives
//! in the `vader` crate.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod cpio;
pub mod deb;
pub mod dm;
pub mod guess;
pub mod profile;
pub mod squashfs;

pub use dm::uuid_for_serial;
pub use profile::{BootPlan, Family, InjectedFile, PlanError, ProfileContext};
