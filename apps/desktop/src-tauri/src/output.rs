//! Allocate names in queue order before starting the workers. Reservations arbitrate
//! between jobs in this batch. The filesystem arbitrates with other processes at publish.
use crate::models::{Job, Location, OnExists, OutputOptions};
use crate::pattern::output_name;
use std::collections::HashSet;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub enum Outcome {
    Done(PathBuf),
    Skipped,
    Failed(&'static str),
}

// Match existing files by identity too: this covers hard links, symlinks and volumes
// whose case or Unicode normalization rules differ from the host's default.
#[cfg(unix)]
type FileId = (u64, u64);
#[cfg(unix)]
fn file_id(path: &Path) -> Option<FileId> {
    use std::os::unix::fs::MetadataExt;
    fs::metadata(path).ok().map(|m| (m.dev(), m.ino()))
}
// Keep the volume and file index, not an open handle: Windows can't replace a file that is
// still open, so a held handle would break Overwrite.
#[cfg(windows)]
type FileId = (u64, u64);
#[cfg(windows)]
fn file_id(path: &Path) -> Option<FileId> {
    let handle = winapi_util::Handle::from_path_any(path).ok()?;
    let info = winapi_util::file::information(&handle).ok()?;
    Some((info.volume_serial_number(), info.file_index()))
}

// The last component may not exist yet. Canonicalize only its directory so two
// spellings of the same output folder still share all of their reservations.
fn path_key(path: &Path) -> PathBuf {
    let path = match (path.parent(), path.file_name()) {
        (Some(dir), Some(name)) => fs::canonicalize(dir)
            .map(|p| p.join(name))
            .unwrap_or_else(|_| path.to_owned()),
        _ => path.to_owned(),
    };
    if cfg!(any(windows, target_os = "macos")) {
        PathBuf::from(path.to_string_lossy().to_lowercase())
    } else {
        path
    }
}

#[derive(Default)]
struct Paths {
    names: HashSet<PathBuf>,
    ids: HashSet<FileId>,
}

impl Paths {
    fn insert(&mut self, path: &Path) {
        if self.names.insert(path_key(path)) {
            self.ids.extend(file_id(path));
        }
    }

    fn contains(&self, path: &Path) -> bool {
        self.names.contains(&path_key(path))
            || file_id(path).is_some_and(|id| self.ids.contains(&id))
    }
}

#[derive(Default)]
pub struct Reservations {
    sources: Paths,
    outputs: Paths,
}

impl Reservations {
    pub fn new(jobs: &[Job], protected: &[String]) -> Self {
        let mut batch = Self::default();
        for path in protected.iter().chain(jobs.iter().map(|j| &j.path)) {
            batch.sources.insert(Path::new(path));
        }
        batch
    }

    fn reserved(&self, path: &Path) -> bool {
        let key = path_key(path);
        self.sources.names.contains(&key) || self.outputs.names.contains(&key)
    }

    pub fn allocate(&mut self, job: &Job, options: &OutputOptions) -> Result<Destination, Outcome> {
        let source = Path::new(&job.path);
        let name = source.file_name().ok_or(Outcome::Failed("unreadable"))?;
        let dir = match &options.location {
            Location::Folder { folder } => Path::new(folder),
            Location::Keyword(_) => source.parent().ok_or(Outcome::Failed("unreadable"))?,
        };
        let mut dest = Destination {
            wanted: dir.join(output_name(
                &options.pattern,
                &name.to_string_lossy(),
                2000 + job.target,
            )),
            number: 1,
            replace: false,
        };
        match options.on_exists {
            OnExists::Skip => {
                if self.reserved(&dest.wanted) || occupied(&dest.wanted)? {
                    return Err(Outcome::Skipped);
                }
            }
            OnExists::Rename => {
                while self.reserved(&dest.path()) || occupied(&dest.path())? {
                    dest.number += 1;
                }
            }
            OnExists::Overwrite => {
                if self.sources.contains(&dest.wanted) {
                    return Err(Outcome::Failed("would-overwrite-source"));
                }
                if self.outputs.contains(&dest.wanted) {
                    return Err(Outcome::Failed("output-conflict"));
                }
                // A new name never needs replacement, even under overwrite. This also
                // catches unexpected aliases on a case-insensitive shared drive.
                dest.replace = occupied(&dest.wanted)?;
            }
        }
        self.outputs.insert(&dest.path());
        Ok(dest)
    }
}

/// A dangling symlink occupies a name. On other metadata errors fail closed.
fn occupied(path: &Path) -> Result<bool, Outcome> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(Outcome::Failed("write-failed")),
    }
}

pub struct Destination {
    wanted: PathBuf,
    number: u64,
    replace: bool,
}

impl Destination {
    fn path(&self) -> PathBuf {
        if self.number == 1 {
            return self.wanted.clone();
        }
        let stem = self
            .wanted
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy();
        let ext = self
            .wanted
            .extension()
            .map(|e| format!(".{}", e.to_string_lossy()))
            .unwrap_or_default();
        self.wanted
            .with_file_name(format!("{stem} ({}){ext}", self.number))
    }

    pub fn write(mut self, batch: &Reservations, policy: &OnExists, bytes: &[u8]) -> Outcome {
        let dir = self.wanted.parent().unwrap_or(Path::new("."));
        let Ok(mut staged) = stage(dir, |file| file.write_all(bytes)) else {
            return Outcome::Failed("write-failed");
        };
        if self.replace {
            if batch.sources.contains(&self.wanted) {
                return Outcome::Failed("would-overwrite-source");
            }
            return match staged.persist(&self.wanted) {
                Ok(_) => Outcome::Done(self.wanted),
                Err(_) => Outcome::Failed("write-failed"),
            };
        }
        loop {
            let path = self.path();
            let e = match staged.persist_noclobber(&path) {
                Ok(_) => return Outcome::Done(path),
                Err(e) => e,
            };
            // ponytail: volumes without an exclusive rename or hard links (exFAT, FAT and SMB
            // on macOS, some FUSE mounts) fall back to check-then-rename, so a file created
            // in between by another program can be replaced. Upgrade: exclusive create per OS.
            if e.error.kind() != io::ErrorKind::AlreadyExists {
                match occupied(&path) {
                    Ok(false) => {
                        return match e.file.persist(&path) {
                            Ok(_) => Outcome::Done(path),
                            Err(_) => Outcome::Failed("write-failed"),
                        }
                    }
                    Ok(true) => {}
                    Err(outcome) => return outcome,
                }
            }
            match policy {
                OnExists::Skip => return Outcome::Skipped,
                OnExists::Overwrite => return Outcome::Failed("output-conflict"),
                OnExists::Rename => {
                    // Another writer won the race. Keep the staged bytes and
                    // never take a name allocated to a slower worker.
                    staged = e.file;
                    self.number += 1;
                    while batch.reserved(&self.path()) {
                        self.number += 1;
                    }
                }
            }
        }
    }
}

fn stage(
    dir: &Path,
    write: impl FnOnce(&mut fs::File) -> io::Result<()>,
) -> io::Result<tempfile::NamedTempFile> {
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = tempfile::Builder::new();
    // Published copies inherit the same umask as ordinary new files in this folder.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o666));
    }
    let mut staged = builder.tempfile_in(dir)?;
    write(staged.as_file_mut())?;
    staged.as_file().sync_all()?;
    Ok(staged)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_write_then_full_disk_cleans_up_our_incomplete_file_only() {
        let dir = tempfile::tempdir().unwrap();
        let other = dir.path().join("existing.aep");
        fs::write(&other, "unchanged").unwrap();
        let result = stage(dir.path(), |f| {
            f.write_all(b"partial")?;
            Err(io::ErrorKind::StorageFull.into())
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::StorageFull);
        assert_eq!(fs::read(&other).unwrap(), b"unchanged");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn published_copies_keep_normal_file_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let other = dir.path().join("regular-file");
        fs::write(&other, "test").unwrap();
        let staged = stage(dir.path(), |f| f.write_all(b"copy")).unwrap();
        let copy = staged
            .persist_noclobber(dir.path().join("copy.aep"))
            .unwrap();
        assert_eq!(
            copy.metadata().unwrap().permissions().mode(),
            fs::metadata(other).unwrap().permissions().mode()
        );
    }
}
