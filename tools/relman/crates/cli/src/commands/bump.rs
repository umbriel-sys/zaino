use clap::Args as ClapArgs;

use relman_core::ports::{ApplyError, DeriveError};
use relman_core::types::BumpTable;

use crate::context::Ctx;
use crate::format;

/// `relman bump [--rc <N>] [--dry-run]` — derive each crate's next version
/// from the release baseline and write it to the workspace manifests.
///
/// Every target's manifest is written: a releasing crate takes its next
/// version, any other the version it was last released at. Nothing is counted
/// from what a manifest already carries, so running it twice, or after a
/// release candidate, gives the same versions.
#[derive(ClapArgs)]
pub struct Args {
    /// Cut release candidate <N>: write each next version as `<next>-rc.<N>`.
    /// Consumes no changeset and is repeated, with a higher number, for each
    /// further candidate. Without it the final versions are written.
    #[arg(long, value_name = "N")]
    rc: Option<u32>,
    /// Print the derived bump table without editing any files.
    #[arg(long)]
    dry_run: bool,
}

/// What can go wrong running `relman bump`.
#[derive(Debug, thiserror::Error)]
pub enum BumpCommandError {
    /// Deriving the table failed (bad changeset, unknown target, workspace or
    /// store I/O).
    #[error("version derivation failed")]
    Derive(#[from] DeriveError),
    /// Applying the table to the manifests failed.
    #[error("applying the bump failed")]
    Apply(#[from] ApplyError),
}

pub fn run(args: &Args, ctx: &Ctx) -> Result<(), BumpCommandError> {
    crate::warn::unfilled_templates(ctx);
    let table = ctx.versions.derive()?;
    let table = match args.rc {
        Some(number) => BumpTable::new(
            table
                .bumps()
                .iter()
                .cloned()
                .map(|bump| bump.release_candidate(number))
                .collect(),
        ),
        None => table,
    };
    print!("{}", format::bump_table(&table));

    // Every target, releasing or not: the manifests are written from the
    // baseline, so one left at a candidate or behind a release is put right.
    let versions = ctx.versions.release_versions(&table)?;
    let kind = match args.rc {
        Some(number) => format!("release candidate {number}"),
        None => "the final release".to_owned(),
    };

    if args.dry_run {
        println!(
            "\ndry run: would write {} crate version(s) for {kind}, {} of them released, \
             and their pins in {} — no files changed",
            versions.len(),
            table.len(),
            ctx.root_manifest.display(),
        );
        return Ok(());
    }

    ctx.apply_bump.apply(&versions)?;
    println!(
        "\napplied: wrote {} crate version(s) for {kind}, {} of them released, and their \
         pins in {}",
        versions.len(),
        table.len(),
        ctx.root_manifest.display(),
    );
    Ok(())
}
