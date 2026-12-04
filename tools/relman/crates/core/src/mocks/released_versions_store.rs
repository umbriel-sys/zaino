use std::sync::Mutex;

use crate::ports::{ReleasedVersionsStore, ReleasedVersionsStoreError};
use crate::types::ReleasedVersions;

/// An in-memory [`ReleasedVersionsStore`]: `read` clones the held baseline,
/// `write` replaces it. Starts empty, as a missing file does.
#[derive(Default)]
pub struct MapReleasedVersionsStore {
    released: Mutex<ReleasedVersions>,
}

impl MapReleasedVersionsStore {
    /// A store holding `released`.
    pub fn with_released(released: ReleasedVersions) -> Self {
        Self {
            released: Mutex::new(released),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ReleasedVersions> {
        self.released
            .lock()
            .expect("MapReleasedVersionsStore mutex poisoned")
    }
}

impl ReleasedVersionsStore for MapReleasedVersionsStore {
    fn read(&self) -> Result<ReleasedVersions, ReleasedVersionsStoreError> {
        Ok(self.lock().clone())
    }

    fn write(&self, released: &ReleasedVersions) -> Result<(), ReleasedVersionsStoreError> {
        *self.lock() = released.clone();
        Ok(())
    }
}
