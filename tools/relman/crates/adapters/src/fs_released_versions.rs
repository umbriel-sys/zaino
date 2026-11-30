use std::path::PathBuf;

use relman_core::ports::{ReleasedVersionsStore, ReleasedVersionsStoreError};
use relman_core::types::ReleasedVersions;

/// A [`ReleasedVersionsStore`] over a single real file (the resolved
/// `released_versions` path).
///
/// `read` parses the file, treating an absent one as an empty baseline;
/// `write` renders it and creates parent directories as needed.
pub struct FsReleasedVersionsStore {
    path: PathBuf,
}

impl FsReleasedVersionsStore {
    /// Root the store at `path`. The file need not exist yet.
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    fn io_err(&self, source: std::io::Error) -> ReleasedVersionsStoreError {
        ReleasedVersionsStoreError::Io {
            path: self.path.display().to_string(),
            source,
        }
    }
}

impl ReleasedVersionsStore for FsReleasedVersionsStore {
    fn read(&self) -> Result<ReleasedVersions, ReleasedVersionsStoreError> {
        let contents = match std::fs::read_to_string(&self.path) {
            Ok(contents) => contents,
            // No file: nothing has been released.
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => {
                return Ok(ReleasedVersions::default());
            }
            Err(source) => return Err(self.io_err(source)),
        };
        ReleasedVersions::parse_toml(&contents).map_err(|source| {
            ReleasedVersionsStoreError::Parse {
                path: self.path.display().to_string(),
                source: Box::new(source),
            }
        })
    }

    fn write(&self, released: &ReleasedVersions) -> Result<(), ReleasedVersionsStoreError> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent).map_err(|source| self.io_err(source))?;
        }
        std::fs::write(&self.path, released.to_toml()).map_err(|source| self.io_err(source))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use relman_core::types::{CrateName, Version};

    #[test]
    fn read_missing_file_is_empty() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = FsReleasedVersionsStore::new(dir.path().join("nested/released-versions.toml"));
        assert!(store.read().expect("read").is_empty());
    }

    #[test]
    fn write_then_read_round_trips_and_creates_parent_dirs() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = FsReleasedVersionsStore::new(dir.path().join("nested/released-versions.toml"));

        let mut released = ReleasedVersions::default();
        released.record(
            CrateName::parse("zainod").expect("valid name"),
            Version::parse("0.10.2").expect("valid version"),
        );
        store.write(&released).expect("write into missing dir");
        assert_eq!(store.read().expect("read back"), released);
    }

    #[test]
    fn a_malformed_file_names_its_path() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("released-versions.toml");
        std::fs::write(&path, "zainod = \"0.11.0-rc.3\"\n").expect("seed");
        let error = FsReleasedVersionsStore::new(path.clone())
            .read()
            .expect_err("an rc is refused");
        assert!(matches!(
            error,
            ReleasedVersionsStoreError::Parse { path: named, .. } if named == path.display().to_string()
        ));
    }
}
