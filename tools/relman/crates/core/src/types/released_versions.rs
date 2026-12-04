use std::collections::BTreeMap;

use crate::types::{CrateName, InvalidCrateName, InvalidVersion, Version};

/// The release baseline: the last released version of every crate that has
/// been released.
///
/// The file is one `crate = "x.y.z"` line per crate. Every next version is
/// derived from it, never from a manifest: a manifest carries what is being
/// prepared, the baseline what shipped. A crate absent from it has never been
/// released.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReleasedVersions {
    versions: BTreeMap<CrateName, Version>,
}

/// Why a [`ReleasedVersions`] file was refused.
#[derive(Debug, thiserror::Error)]
pub enum ReleasedVersionsError {
    /// The file is not TOML, or a value is not a string.
    #[error("failed to parse released-versions TOML")]
    Toml(#[source] toml::de::Error),
    /// A key is not a crate name.
    #[error("invalid crate name {value:?} in the released versions")]
    InvalidCrateName {
        /// The rejected key.
        value: String,
        /// Why it was rejected.
        #[source]
        source: InvalidCrateName,
    },
    /// A value is not a version.
    #[error("invalid version {value:?} for {crate_name:?} in the released versions")]
    InvalidVersion {
        /// The crate the version is recorded for.
        crate_name: String,
        /// The rejected value.
        value: String,
        /// Why it was rejected.
        #[source]
        source: InvalidVersion,
    },
    /// A recorded version carries a pre-release or build suffix: a release
    /// candidate is not a release.
    #[error("{crate_name:?} is recorded at {value:?}, which is not a final version")]
    NotFinal {
        /// The crate the version is recorded for.
        crate_name: String,
        /// The rejected value.
        value: String,
    },
}

impl ReleasedVersions {
    /// Parses the file; an empty document is an empty baseline.
    pub fn parse_toml(input: &str) -> Result<Self, ReleasedVersionsError> {
        let raw: BTreeMap<String, String> =
            toml::from_str(input).map_err(ReleasedVersionsError::Toml)?;
        let mut versions = BTreeMap::new();
        for (crate_name, value) in raw {
            let name = CrateName::parse(&crate_name).map_err(|source| {
                ReleasedVersionsError::InvalidCrateName {
                    value: crate_name.clone(),
                    source,
                }
            })?;
            let version =
                Version::parse(&value).map_err(|source| ReleasedVersionsError::InvalidVersion {
                    crate_name: crate_name.clone(),
                    value: value.clone(),
                    source,
                })?;
            if version != version.released() {
                return Err(ReleasedVersionsError::NotFinal { crate_name, value });
            }
            versions.insert(name, version);
        }
        Ok(Self { versions })
    }

    /// The file's text, crates in name order; [`parse_toml`](Self::parse_toml)
    /// reads it back to `self`.
    pub fn to_toml(&self) -> String {
        let mut out = String::from(
            "# The last released version of each crate. relman derives every next\n\
             # version from this file and rewrites it at each final release\n\
             # (`relman changeset consume`). Do not edit by hand.\n",
        );
        for (name, version) in &self.versions {
            out.push_str(&format!("{name} = \"{version}\"\n"));
        }
        out
    }

    /// The last released version of `name`; `None` when it was never released.
    pub fn get(&self, name: &CrateName) -> Option<&Version> {
        self.versions.get(name)
    }

    /// Records `version` as the last release of `name`.
    pub fn record(&mut self, name: CrateName, version: Version) {
        self.versions.insert(name, version);
    }

    /// Whether no crate has been released.
    pub fn is_empty(&self) -> bool {
        self.versions.is_empty()
    }
}

impl FromIterator<(CrateName, Version)> for ReleasedVersions {
    fn from_iter<I: IntoIterator<Item = (CrateName, Version)>>(iter: I) -> Self {
        Self {
            versions: iter.into_iter().collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(raw: &str) -> CrateName {
        CrateName::parse(raw).expect("valid crate name")
    }

    fn version(raw: &str) -> Version {
        Version::parse(raw).expect("valid version")
    }

    #[test]
    fn the_file_round_trips_in_name_order() {
        let mut released = ReleasedVersions::default();
        released.record(name("zainod"), version("0.10.2"));
        released.record(name("zaino-proto"), version("0.6.2"));

        let text = released.to_toml();
        let proto = text.find("zaino-proto = \"0.6.2\"").expect("proto line");
        let zainod = text.find("zainod = \"0.10.2\"").expect("zainod line");
        assert!(proto < zainod, "{text}");
        assert_eq!(
            ReleasedVersions::parse_toml(&text).expect("reads back"),
            released
        );
    }

    #[test]
    fn an_empty_file_is_an_empty_baseline() {
        let released = ReleasedVersions::parse_toml("# nothing yet\n").expect("parses");
        assert!(released.is_empty());
        assert_eq!(released.get(&name("zainod")), None);
    }

    #[test]
    fn a_release_candidate_is_not_a_released_version() {
        let error = ReleasedVersions::parse_toml("zainod = \"0.11.0-rc.3\"\n")
            .expect_err("an rc is refused");
        assert!(matches!(
            error,
            ReleasedVersionsError::NotFinal { crate_name, .. } if crate_name == "zainod"
        ));
    }

    #[test]
    fn a_bad_name_or_version_is_refused() {
        assert!(matches!(
            ReleasedVersions::parse_toml("\"not a crate\" = \"0.1.0\"\n"),
            Err(ReleasedVersionsError::InvalidCrateName { .. })
        ));
        assert!(matches!(
            ReleasedVersions::parse_toml("zainod = \"0.11\"\n"),
            Err(ReleasedVersionsError::InvalidVersion { .. })
        ));
        assert!(matches!(
            ReleasedVersions::parse_toml("zainod = 11\n"),
            Err(ReleasedVersionsError::Toml(_))
        ));
    }
}
