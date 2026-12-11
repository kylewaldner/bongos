//! Reading the file list of a pull request from `git diff -z --raw --numstat --no-abbrev -M`.
//!
//! With both `--raw` and `--numstat`, git prints every raw record first and then every numstat
//! record, in the same order. With `-z` a raw record is `:<modes> <old oid> <new oid> <status>`
//! followed by one path (two for a rename or a copy), each ended by a NUL byte, and a numstat
//! record is `<added>\t<removed>\t<path>` ended by a NUL byte (for a rename or a copy the path is
//! empty and the old and new path follow as two more NUL-ended fields). A binary file has `-` for
//! both counts. Nothing is quoted, so a path may hold tabs and newlines.

use crate::types::{FileStatus, PrFile};

/// Why the output of `git diff` could not be read.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum DiffListError {
    #[error("the diff output ended in the middle of a record")]
    Truncated,
    #[error("a raw diff record is malformed")]
    BadRaw,
    #[error("the diff has a change of kind `{0}`, which review does not show")]
    UnknownStatus(char),
    #[error("a numstat record is malformed")]
    BadNumstat,
    #[error("the numstat records do not match the raw records")]
    Mismatch,
}

struct Raw {
    status: FileStatus,
    old_oid: String,
    new_oid: String,
    old_path: String,
    path: String,
    renamed: bool,
}

/// Reads the output of `git diff -z --raw --numstat --no-abbrev -M` into one [`PrFile`] per
/// changed file, in git's order. An empty output is an empty list.
pub fn parse_diff_list(output: &[u8]) -> Result<Vec<PrFile>, DiffListError> {
    let mut fields = output.split(|byte| *byte == 0).peekable();
    let mut raws = Vec::new();
    while let Some(field) = fields.next_if(|field| field.first() == Some(&b':')) {
        let (status, old_oid, new_oid) = parse_raw_header(field)?;
        let renamed = matches!(status, FileStatus::Renamed | FileStatus::Copied);
        let first = text(fields.next().ok_or(DiffListError::Truncated)?);
        let (old_path, path) = if renamed {
            let second = text(fields.next().ok_or(DiffListError::Truncated)?);
            (first, second)
        } else {
            (first.clone(), first)
        };
        if path.is_empty() || old_path.is_empty() {
            return Err(DiffListError::BadRaw);
        }
        raws.push(Raw {
            status,
            old_oid,
            new_oid,
            old_path,
            path,
            renamed,
        });
    }

    let mut files = Vec::with_capacity(raws.len());
    for raw in raws {
        let field = fields.next().ok_or(DiffListError::Truncated)?;
        if field.is_empty() {
            return Err(DiffListError::Truncated);
        }
        let (counts, path) = split_numstat(field)?;
        let (numstat_path, binary, added, removed) = if raw.renamed {
            if !path.is_empty() {
                return Err(DiffListError::BadNumstat);
            }
            let old = text(fields.next().ok_or(DiffListError::Truncated)?);
            let new = text(fields.next().ok_or(DiffListError::Truncated)?);
            let (binary, added, removed) = parse_counts(counts)?;
            if old != raw.old_path {
                return Err(DiffListError::Mismatch);
            }
            (new, binary, added, removed)
        } else {
            let (binary, added, removed) = parse_counts(counts)?;
            (text(path), binary, added, removed)
        };
        if numstat_path != raw.path {
            return Err(DiffListError::Mismatch);
        }
        files.push(PrFile {
            path: raw.path,
            old_path: raw.renamed.then_some(raw.old_path),
            status: raw.status,
            added,
            removed,
            old_oid: raw.old_oid,
            new_oid: raw.new_oid,
            binary,
        });
    }
    // The output ends with a NUL, so one empty field may follow the last record.
    if fields.any(|field| !field.is_empty()) {
        return Err(DiffListError::Mismatch);
    }
    Ok(files)
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// `:100644 100644 <old> <new> R087` into the status and the two object ids.
fn parse_raw_header(field: &[u8]) -> Result<(FileStatus, String, String), DiffListError> {
    let header = std::str::from_utf8(field).map_err(|_| DiffListError::BadRaw)?;
    let mut parts = header.trim_start_matches(':').split(' ');
    let (_old_mode, _new_mode, old_oid, new_oid, status) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    );
    let (Some(old_oid), Some(new_oid), Some(status)) = (old_oid, new_oid, status) else {
        return Err(DiffListError::BadRaw);
    };
    if parts.next().is_some() || !is_oid(old_oid) || !is_oid(new_oid) {
        return Err(DiffListError::BadRaw);
    }
    let letter = status.chars().next().ok_or(DiffListError::BadRaw)?;
    let status = match letter {
        'A' => FileStatus::Added,
        'M' => FileStatus::Modified,
        'D' => FileStatus::Deleted,
        'R' => FileStatus::Renamed,
        'C' => FileStatus::Copied,
        'T' => FileStatus::TypeChanged,
        other => return Err(DiffListError::UnknownStatus(other)),
    };
    Ok((status, old_oid.to_string(), new_oid.to_string()))
}

fn is_oid(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// `<added>\t<removed>\t<path>` into the two counts (as text) and the path.
fn split_numstat(field: &[u8]) -> Result<((&[u8], &[u8]), &[u8]), DiffListError> {
    let mut parts = field.splitn(3, |byte| *byte == b'\t');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(added), Some(removed), Some(path)) => Ok(((added, removed), path)),
        _ => Err(DiffListError::BadNumstat),
    }
}

/// Whether the file is binary, and its counts (0 for a binary file).
fn parse_counts((added, removed): (&[u8], &[u8])) -> Result<(bool, u64, u64), DiffListError> {
    if added == b"-" && removed == b"-" {
        return Ok((true, 0, 0));
    }
    let number = |digits: &[u8]| {
        std::str::from_utf8(digits)
            .ok()
            .and_then(|digits| digits.parse::<u64>().ok())
            .ok_or(DiffListError::BadNumstat)
    };
    Ok((false, number(added)?, number(removed)?))
}
