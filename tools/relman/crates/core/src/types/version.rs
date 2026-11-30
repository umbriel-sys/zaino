use std::fmt;

/// A crate's semantic version.
///
/// A thin newtype over [`semver::Version`], so the rest of relman speaks in a
/// domain type rather than a foreign one. Parse-don't-validate: once you hold a
/// `Version`, the string was a well-formed semver.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Version(semver::Version);

/// Why a string was rejected as a [`Version`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid semantic version {value:?}")]
pub struct InvalidVersion {
    /// The unparseable input.
    pub value: String,
    /// The underlying semver parse error, rendered.
    pub reason: String,
}

impl Version {
    /// Parse a semantic version string (`MAJOR.MINOR.PATCH[-pre][+build]`).
    pub fn parse(raw: &str) -> Result<Self, InvalidVersion> {
        semver::Version::parse(raw)
            .map(Self)
            .map_err(|err| InvalidVersion {
                value: raw.to_owned(),
                reason: err.to_string(),
            })
    }

    /// Wrap an already-constructed [`semver::Version`] (e.g. from
    /// `cargo metadata`, which parsed it for us).
    pub fn from_semver(version: semver::Version) -> Self {
        Self(version)
    }

    /// Borrow the underlying [`semver::Version`].
    pub fn as_semver(&self) -> &semver::Version {
        &self.0
    }

    /// Whether this version is in the pre-1.0 (`0.y.z`) phase, which governs the
    /// [pre-1.0 relaxation](crate::types::Bump::from_kind) of the kind→bump map.
    pub fn is_pre_1_0(&self) -> bool {
        self.0.major == 0
    }

    /// This version as release candidate `number`: `0.11.0` is `0.11.0-rc.3`.
    /// Any pre-release or build suffix it carried is replaced.
    pub fn release_candidate(&self, number: u32) -> Self {
        let mut candidate = self.released().0;
        candidate.pre = semver::Prerelease::new(&format!("rc.{number}"))
            .expect("`rc.<digits>` is a valid pre-release identifier");
        Self(candidate)
    }

    /// This version without its pre-release and build suffixes: the release a
    /// candidate is a candidate for.
    pub fn released(&self) -> Self {
        Self(semver::Version::new(
            self.0.major,
            self.0.minor,
            self.0.patch,
        ))
    }

    /// The requirement a dependent declares on this version when it names it
    /// plainly (`dep = "0.4.0"`): every later version compatible with it.
    pub fn compatible_requirement(&self) -> semver::VersionReq {
        semver::VersionReq {
            comparators: vec![semver::Comparator {
                op: semver::Op::Caret,
                major: self.0.major,
                minor: Some(self.0.minor),
                patch: Some(self.0.patch),
                pre: semver::Prerelease::EMPTY,
            }],
        }
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_displays_round_trip() {
        for raw in ["0.3.1", "1.2.0", "0.0.0", "2.0.0-rc.1", "1.4.2+build.7"] {
            let version = Version::parse(raw).expect("valid semver");
            assert_eq!(version.to_string(), raw);
        }
    }

    #[test]
    fn rejects_non_semver() {
        for raw in ["", "1", "1.2", "not-a-version", "0.1.x"] {
            assert!(
                Version::parse(raw).is_err(),
                "expected {raw:?} to be invalid"
            );
        }
    }

    #[test]
    fn pre_1_0_detects_zero_major() {
        assert!(Version::parse("0.3.1").expect("valid").is_pre_1_0());
        assert!(Version::parse("0.0.1").expect("valid").is_pre_1_0());
        assert!(!Version::parse("1.0.0").expect("valid").is_pre_1_0());
        assert!(!Version::parse("2.3.4").expect("valid").is_pre_1_0());
    }

    #[test]
    fn a_release_candidate_carries_the_rc_suffix_and_strips_back() {
        let target = Version::parse("0.11.0").expect("valid");
        let candidate = target.release_candidate(3);
        assert_eq!(candidate.to_string(), "0.11.0-rc.3");
        assert_eq!(candidate.released(), target);
        // a later candidate replaces the suffix, it does not stack
        assert_eq!(candidate.release_candidate(4).to_string(), "0.11.0-rc.4");
    }

    #[test]
    fn the_compatible_requirement_is_the_caret_range() {
        let req = Version::parse("0.4.1")
            .expect("valid")
            .compatible_requirement();
        assert!(req.matches(&semver::Version::new(0, 4, 1)));
        assert!(req.matches(&semver::Version::new(0, 4, 9)));
        assert!(!req.matches(&semver::Version::new(0, 4, 0)));
        assert!(!req.matches(&semver::Version::new(0, 5, 0)));
    }

    #[test]
    fn ordering_is_semver_ordering() {
        let lo = Version::parse("0.3.1").expect("valid");
        let hi = Version::parse("0.4.0").expect("valid");
        assert!(lo < hi);
    }
}
