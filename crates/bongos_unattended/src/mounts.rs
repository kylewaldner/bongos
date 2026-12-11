//! Whether a drive the project profile expects is mounted, decided by the mount table and the
//! device id, never by whether a path is empty: an unmounted drive's mount point is often an
//! empty directory, which must not pass.
//!
//! On Linux the table is `/proc/self/mountinfo` (a mount point listed with its device, and the
//! `st_dev` of the path compared with it); on macOS `statfs` of the path says the mount it is on.
//! A debug build reads a test machine's table and devices instead when `BONGOS_TEST_MOUNTINFO`
//! names one (the same fake the project profile's checks read).
//!
//! A drive's expected device is the one first seen mounted with its expected label, recorded in
//! the project's state (`unattended/devices/<drive name>`); a later mount of another device at
//! the same path is [`MountCheck::WrongDevice`].

use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use bongos_project_profile::ProfileDrive;
use bongos_project_profile::machine_facts::{MountEntry, fake_device, fake_mounts};
use bongos_project_repo::StateWriter;

use crate::lane_waits::UNATTENDED_NAMESPACE;

/// The key prefix of the recorded devices, followed by the drive's name.
pub const DEVICES_PREFIX: &str = "devices/";

/// What the mount table says of an expected drive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MountCheck {
    /// Mounted, with its device and the label it was found with.
    Ok { device: u64, label: Option<String> },
    /// Not in the mount table, or its path is not on the listed mount.
    Missing,
    /// Mounted, but another device than the one first seen there.
    WrongDevice { expected: u64, found: u64 },
}

/// The mount table and the devices of paths.
pub trait MountTable {
    /// The table's entry mounted exactly at `mount`, if any.
    fn mount_at(&self, mount: &Path) -> io::Result<Option<MountEntry>>;
    /// The device (`st_dev`) of `path`.
    fn device(&self, path: &Path) -> io::Result<u64>;
    /// The label of the drive of `entry`, when it has one.
    fn label_of(&self, entry: &MountEntry) -> Option<String>;
}

/// The system's mount table (or a test machine's, see the module documentation).
pub struct SystemMounts;

impl MountTable for SystemMounts {
    fn mount_at(&self, mount: &Path) -> io::Result<Option<MountEntry>> {
        if let Some(fake) = fake_mounts() {
            return Ok(fake?.into_iter().find(|entry| entry.mount == mount));
        }
        system_mount_at(mount)
    }

    fn device(&self, path: &Path) -> io::Result<u64> {
        let metadata = std::fs::metadata(path)?;
        if let Some(device) = fake_device(path) {
            return Ok(device);
        }
        device_of(&metadata)
    }

    fn label_of(&self, entry: &MountEntry) -> Option<String> {
        if entry.label.is_some() {
            return entry.label.clone();
        }
        system_label_of(entry)
    }
}

#[cfg(target_os = "linux")]
fn system_mount_at(mount: &Path) -> io::Result<Option<MountEntry>> {
    let text = std::fs::read_to_string("/proc/self/mountinfo")?;
    // The last entry at a path is the one on top.
    Ok(
        bongos_project_profile::machine_facts::parse_mountinfo(&text)
            .into_iter()
            .rfind(|entry| entry.mount == mount),
    )
}

#[cfg(target_os = "macos")]
fn system_mount_at(mount: &Path) -> io::Result<Option<MountEntry>> {
    use std::ffi::{CStr, CString};
    use std::os::unix::ffi::OsStrExt as _;
    let path = CString::new(mount.as_os_str().as_bytes())
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
    // SAFETY: `statfs` fills the zeroed struct for a NUL-terminated path this function owns.
    let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(path.as_ptr(), &mut stat) } != 0 {
        let error = io::Error::last_os_error();
        return match error.kind() {
            io::ErrorKind::NotFound => Ok(None),
            _ => Err(error),
        };
    }
    // SAFETY: the kernel NUL-terminates both names within their arrays.
    let on = unsafe { CStr::from_ptr(stat.f_mntonname.as_ptr()) };
    let from = unsafe { CStr::from_ptr(stat.f_mntfromname.as_ptr()) };
    if Path::new(std::ffi::OsStr::from_bytes(on.to_bytes())) != mount {
        return Ok(None);
    }
    let device = device_of(&std::fs::metadata(mount)?)?;
    Ok(Some(MountEntry {
        mount: mount.to_path_buf(),
        device,
        source: from.to_string_lossy().into_owned(),
        label: None,
    }))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn system_mount_at(_mount: &Path) -> io::Result<Option<MountEntry>> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "mounts are not checked on this system",
    ))
}

#[cfg(target_os = "linux")]
fn system_label_of(entry: &MountEntry) -> Option<String> {
    let source = std::fs::canonicalize(&entry.source).ok()?;
    std::fs::read_dir("/dev/disk/by-label")
        .ok()?
        .flatten()
        .find(|link| std::fs::canonicalize(link.path()).is_ok_and(|target| target == source))
        .map(|link| link.file_name().to_string_lossy().replace("\\x20", " "))
}

#[cfg(target_os = "macos")]
fn system_label_of(entry: &MountEntry) -> Option<String> {
    entry
        .mount
        .strip_prefix("/Volumes")
        .ok()
        .and_then(|rest| rest.components().next())
        .map(|label| label.as_os_str().to_string_lossy().into_owned())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn system_label_of(_entry: &MountEntry) -> Option<String> {
    None
}

#[cfg(unix)]
fn device_of(metadata: &std::fs::Metadata) -> io::Result<u64> {
    use std::os::unix::fs::MetadataExt as _;
    Ok(metadata.dev())
}

#[cfg(not(unix))]
fn device_of(_metadata: &std::fs::Metadata) -> io::Result<u64> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "devices are not compared on this system",
    ))
}

/// The path a drive's mount is checked at: its real path when it resolves.
fn real(mount: &Path) -> PathBuf {
    mount.canonicalize().unwrap_or_else(|_| mount.to_path_buf())
}

/// Whether `drive` is mounted as expected, `recorded` being the device first seen there. The
/// mount table and the device id decide: a path not in the table, or not on the device the table
/// lists for it, is missing whatever it holds.
pub fn expected_present(
    drive: &ProfileDrive,
    table: &dyn MountTable,
    recorded: Option<u64>,
) -> MountCheck {
    let mount = real(&drive.mount);
    let entry = match table.mount_at(&mount) {
        Ok(Some(entry)) => entry,
        Ok(None) | Err(_) => return MountCheck::Missing,
    };
    let found = match table.device(&mount) {
        Ok(found) if found == entry.device => found,
        _ => return MountCheck::Missing,
    };
    if let Some(expected) = recorded
        && expected != found
    {
        return MountCheck::WrongDevice { expected, found };
    }
    MountCheck::Ok {
        device: found,
        label: table.label_of(&entry),
    }
}

/// The key of `drive`'s recorded device.
pub fn device_key(drive: &str) -> String {
    format!("{DEVICES_PREFIX}{drive}")
}

/// The device recorded for `drive`, if any.
pub fn recorded_device(writer: &StateWriter, drive: &str) -> Option<u64> {
    let read = writer.read(|read| read.kv(UNATTENDED_NAMESPACE).get(&device_key(drive)));
    match read {
        Ok(value) => value
            .and_then(|value| value.as_integer())
            .and_then(|device| u64::try_from(device).ok()),
        Err(error) => {
            log::warn!("unattended: reading the device of drive {drive}: {error:#}");
            None
        }
    }
}

/// Records `device` as `drive`'s expected one, unless one is recorded already.
pub fn record_device(writer: &StateWriter, drive: &str, device: u64) -> Result<()> {
    let value = i64::try_from(device).context("a device number past the store's integers")?;
    writer.transact(|tx| {
        let mut kv = tx.kv(UNATTENDED_NAMESPACE);
        if kv.get(&device_key(drive))?.is_none() {
            kv.put(&device_key(drive), toml::Value::Integer(value))?;
        }
        Ok(())
    })
}

/// Checks `drive` against the mount table and, the first time it is seen mounted with its
/// expected label (or with no label expected), records its device in `writer`. `None` when it is
/// mounted as expected, else what is wrong, in a person's words with the profile's hint.
pub fn check_drive(
    drive: &ProfileDrive,
    table: &dyn MountTable,
    writer: Option<&StateWriter>,
) -> Option<String> {
    let recorded = writer.and_then(|writer| recorded_device(writer, &drive.name));
    let hint = drive
        .hint
        .as_ref()
        .map(|hint| format!("; {hint}"))
        .unwrap_or_default();
    match expected_present(drive, table, recorded) {
        MountCheck::Missing => Some(format!(
            "drive {} not mounted at {}{hint}",
            drive.name,
            drive.mount.display()
        )),
        MountCheck::WrongDevice { .. } => Some(format!(
            "drive {} at {} is another device than the one first mounted there{hint}",
            drive.name,
            drive.mount.display()
        )),
        MountCheck::Ok { device, label } => {
            if let Some(expected) = &drive.label
                && label.as_ref() != Some(expected)
            {
                return Some(format!(
                    "drive {} at {} has label {}, expected {expected}{hint}",
                    drive.name,
                    drive.mount.display(),
                    label.as_deref().unwrap_or("(none)")
                ));
            }
            if recorded.is_none()
                && let Some(writer) = writer
                && let Err(error) = record_device(writer, &drive.name, device)
            {
                log::warn!(
                    "unattended: recording the device of drive {}: {error:#}",
                    drive.name
                );
            }
            None
        }
    }
}
