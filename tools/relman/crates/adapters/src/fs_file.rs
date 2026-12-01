use std::path::Path;

/// Write `contents` to `path`, creating its parent directories as needed.
pub(crate) fn write_creating_parents(path: &Path, contents: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, contents)
}
