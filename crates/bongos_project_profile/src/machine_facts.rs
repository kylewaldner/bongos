//! What verify asks of the machine: the mount table, the device and free space of a path, drive
//! labels, the host, the tools on `PATH` and the environment. A trait so that tests answer from
//! a fake over a temporary folder; [`RealFacts`] asks the system.
//!
//! Every call that may touch a mount is made inside a job given to [`MachineFacts::run`], which
//! the real facts start on a thread of its own: a call that hangs on a dead mount blocks only
//! that thread, which is left behind, never awaited.

use std::io;
use std::path::{Path, PathBuf};

use zeroize::Zeroizing;

/// A blocking job of a check.
pub type Job = Box<dyn FnOnce() + Send + 'static>;

/// The facts of the machine verify checks against.
pub trait MachineFacts: Send + Sync + 'static {
    /// Starts `job`, which touches `about` (empty when it touches no path), away from the
    /// caller. The caller waits for its answer only until its deadline.
    fn run(&self, about: &Path, job: Job);

    /// The mount points of the mount table.
    fn mount_points(&self) -> io::Result<Vec<PathBuf>>;

    /// The device (`st_dev`) of `path`; an error when it does not exist.
    fn device(&self, path: &Path) -> io::Result<u64>;

    /// The free bytes of the disk holding `path`; `None` when that cannot be told.
    fn free_bytes(&self, path: &Path) -> io::Result<Option<u64>>;

    /// The label of the drive mounted at `mount`, when it has one.
    fn label_of(&self, mount: &Path) -> io::Result<Option<String>>;

    /// The labels of the drives present.
    fn labels(&self) -> Vec<String>;

    fn host_name(&self) -> String;

    /// `linux` or `macos` (`std::env::consts::OS`).
    fn os(&self) -> String;

    /// Whether `tool` is found on `PATH`.
    fn which(&self, tool: &str) -> bool;

    /// The variable `name` of this process's environment, read into a buffer zeroed on drop.
    fn env_var(&self, name: &str) -> Option<Zeroizing<Vec<u8>>>;
}

/// The facts of this machine.
pub struct RealFacts;

impl MachineFacts for RealFacts {
    fn run(&self, about: &Path, job: Job) {
        let spawned = std::thread::Builder::new()
            .name("project-profile-check".to_string())
            .spawn(job);
        if let Err(error) = spawned {
            log::warn!(
                "project profile: a check of {} could not start: {error}",
                about.display()
            );
        }
    }

    fn mount_points(&self) -> io::Result<Vec<PathBuf>> {
        if let Some(fake) = fake_mounts() {
            return Ok(fake?.into_iter().map(|entry| entry.mount).collect());
        }
        let disks = sysinfo::Disks::new_with_refreshed_list();
        Ok(disks
            .list()
            .iter()
            .map(|disk| disk.mount_point().to_path_buf())
            .collect())
    }

    fn device(&self, path: &Path) -> io::Result<u64> {
        let metadata = std::fs::metadata(path)?;
        if let Some(device) = fake_device(path) {
            return Ok(device);
        }
        device_of(&metadata)
    }

    fn free_bytes(&self, path: &Path) -> io::Result<Option<u64>> {
        if let Some(free) = fake_free_bytes() {
            return Ok(Some(free));
        }
        let existing = path
            .ancestors()
            .find(|ancestor| ancestor.exists())
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no ancestor exists"))?
            .canonicalize()?;
        let disks = sysinfo::Disks::new_with_refreshed_list();
        Ok(disks
            .list()
            .iter()
            .filter(|disk| existing.starts_with(disk.mount_point()))
            .max_by_key(|disk| disk.mount_point().as_os_str().len())
            .map(|disk| disk.available_space()))
    }

    fn label_of(&self, mount: &Path) -> io::Result<Option<String>> {
        if let Some(fake) = fake_mounts() {
            return Ok(fake?
                .into_iter()
                .find(|entry| entry.mount == mount)
                .and_then(|entry| entry.label));
        }
        if cfg!(target_os = "macos") {
            return Ok(mount
                .strip_prefix("/Volumes")
                .ok()
                .and_then(|rest| rest.components().next())
                .map(|label| label.as_os_str().to_string_lossy().into_owned()));
        }
        let device = self.device(mount)?;
        let entries = match std::fs::read_dir(BY_LABEL) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        for entry in entries.flatten() {
            let Ok(metadata) = std::fs::metadata(entry.path()) else {
                continue;
            };
            if special_device_of(&metadata) == Some(device) {
                return Ok(Some(decode_label(&entry.file_name().to_string_lossy())));
            }
        }
        Ok(None)
    }

    fn labels(&self) -> Vec<String> {
        let folder = if cfg!(target_os = "macos") {
            "/Volumes"
        } else {
            BY_LABEL
        };
        std::fs::read_dir(folder)
            .map(|entries| {
                entries
                    .flatten()
                    .map(|entry| decode_label(&entry.file_name().to_string_lossy()))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn host_name(&self) -> String {
        sysinfo::System::host_name().unwrap_or_default()
    }

    fn os(&self) -> String {
        std::env::consts::OS.to_string()
    }

    fn which(&self, tool: &str) -> bool {
        which::which(tool).is_ok()
    }

    fn env_var(&self, name: &str) -> Option<Zeroizing<Vec<u8>>> {
        let value = std::env::var_os(name)?;
        Some(Zeroizing::new(os_bytes(value)))
    }
}

const BY_LABEL: &str = "/dev/disk/by-label";

/// One line of a mount table (`/proc/self/mountinfo`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MountEntry {
    /// Where it is mounted.
    pub mount: PathBuf,
    /// The device of the mount (`st_dev` of its root), from the line's `major:minor`.
    pub device: u64,
    /// What is mounted (`/dev/sdb1`).
    pub source: String,
    /// The `label=` of its super options, which a test machine's table gives.
    pub label: Option<String>,
}

/// The device number Linux gives `major:minor` (`makedev`).
pub fn device_number(major: u64, minor: u64) -> u64 {
    ((major & 0xffff_f000) << 32)
        | ((major & 0x0fff) << 8)
        | ((minor & 0xffff_ff00) << 12)
        | (minor & 0x00ff)
}

/// A mountinfo field with its octal escapes (`\040` for a space) decoded.
fn unescape_mount_field(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'\\'
            && let Some(code) = field
                .get(at + 1..at + 4)
                .and_then(|octal| u8::from_str_radix(octal, 8).ok())
        {
            out.push(code);
            at += 4;
            continue;
        }
        out.push(bytes[at]);
        at += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The entries of a mountinfo text, one per line that reads as one; other lines are skipped.
pub fn parse_mountinfo(text: &str) -> Vec<MountEntry> {
    text.lines()
        .filter_map(|line| {
            let (before, after) = line.split_once(" - ")?;
            let fields: Vec<&str> = before.split_whitespace().collect();
            let (major, minor) = fields.get(2)?.split_once(':')?;
            let device = device_number(major.parse().ok()?, minor.parse().ok()?);
            let mount = PathBuf::from(unescape_mount_field(fields.get(4)?));
            let rest: Vec<&str> = after.split_whitespace().collect();
            let source = rest.get(1).map(|source| unescape_mount_field(source))?;
            let label = rest.iter().skip(2).find_map(|options| {
                options
                    .split(',')
                    .find_map(|option| option.strip_prefix("label="))
                    .map(str::to_string)
            });
            Some(MountEntry {
                mount,
                device,
                source,
                label,
            })
        })
        .collect()
}

/// The variable naming a test machine's mount table file, read in debug builds only.
pub const TEST_MOUNTINFO_VAR: &str = "BONGOS_TEST_MOUNTINFO";
/// The variable naming a file holding a test machine's free bytes, for every path; debug builds
/// only.
pub const TEST_FREE_BYTES_VAR: &str = "BONGOS_TEST_FREE_BYTES";

fn test_file(var: &str) -> Option<PathBuf> {
    if !cfg!(debug_assertions) {
        return None;
    }
    std::env::var_os(var)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// The mount table of a test machine (`BONGOS_TEST_MOUNTINFO`, debug builds only), when one is
/// named: what the machine's checks read instead of the system's.
pub fn fake_mounts() -> Option<io::Result<Vec<MountEntry>>> {
    let path = test_file(TEST_MOUNTINFO_VAR)?;
    Some(std::fs::read_to_string(path).map(|text| parse_mountinfo(&text)))
}

/// On a test machine, the device of `path`: that of the test table's longest mount holding it;
/// `None` for a path under none of them, or with no test machine.
pub fn fake_device(path: &Path) -> Option<u64> {
    let entries = fake_mounts()?.ok()?;
    let real = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    entries
        .into_iter()
        .filter(|entry| real.starts_with(&entry.mount))
        .max_by_key(|entry| entry.mount.as_os_str().len())
        .map(|entry| entry.device)
}

/// The free bytes of a test machine (`BONGOS_TEST_FREE_BYTES`, debug builds only), the same for
/// every path, when one is named and reads as a number.
pub fn fake_free_bytes() -> Option<u64> {
    let path = test_file(TEST_FREE_BYTES_VAR)?;
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

/// A label as udev names its link: `\x20` for a space and so on.
fn decode_label(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut rest = name;
    while let Some(at) = rest.find("\\x") {
        out.push_str(&rest[..at]);
        let code = rest
            .get(at + 2..at + 4)
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match code {
            Some(byte) => {
                out.push(char::from(byte));
                rest = &rest[at + 4..];
            }
            None => {
                out.push_str("\\x");
                rest = &rest[at + 2..];
            }
        }
    }
    out.push_str(rest);
    out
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

#[cfg(unix)]
fn special_device_of(metadata: &std::fs::Metadata) -> Option<u64> {
    use std::os::unix::fs::MetadataExt as _;
    Some(metadata.rdev())
}

#[cfg(not(unix))]
fn special_device_of(_metadata: &std::fs::Metadata) -> Option<u64> {
    None
}

#[cfg(unix)]
fn os_bytes(value: std::ffi::OsString) -> Vec<u8> {
    use std::os::unix::ffi::OsStringExt as _;
    value.into_vec()
}

#[cfg(not(unix))]
fn os_bytes(value: std::ffi::OsString) -> Vec<u8> {
    value.to_string_lossy().into_owned().into_bytes()
}
