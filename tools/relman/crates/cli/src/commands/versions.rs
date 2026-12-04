use clap::Args as ClapArgs;

use relman_core::ports::DeriveError;

use crate::context::Ctx;
use crate::format;

/// `relman versions` — derive and print the per-crate version bump table,
/// then check the release rules.
#[derive(ClapArgs)]
pub struct Args {}

/// What can go wrong running `relman versions`.
#[derive(Debug, thiserror::Error)]
pub enum VersionsCommandError {
    /// The derivation itself failed (bad changeset, unknown target, workspace
    /// or store I/O).
    #[error("version derivation failed")]
    Derive(#[from] DeriveError),
    /// The table was printed, but the repository breaks a release rule. The
    /// per-rule diagnostics were already written to stderr.
    #[error("{count} release rule(s) broken")]
    Guards {
        /// How many were reported.
        count: usize,
    },
}

pub fn run(_args: &Args, ctx: &Ctx) -> Result<(), VersionsCommandError> {
    crate::warn::unfilled_templates(ctx);
    let table = ctx.versions.derive()?;
    print!("{}", format::bump_table(&table));

    // After the table, not instead of it: the table says what `relman bump`
    // would write, which is how a manifest behind its release is put right.
    match crate::warn::guard_violations(ctx)? {
        0 => Ok(()),
        count => Err(VersionsCommandError::Guards { count }),
    }
}
