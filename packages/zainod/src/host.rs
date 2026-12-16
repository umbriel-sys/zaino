//! Whether the host has the memory zainod can need.

use std::path::Path;

/// What zainod is recommended. It grows with the size of the last 1,011
/// blocks, which the chain head holds: 4.5 GiB at most over 8,000 busy Testnet
/// blocks. Full blocks take 13 to 15 MiB each (measured over 40:
/// `a_window_of_full_blocks_*` in `zaino-chain-head-service`), so a window of
/// nothing else could pass this.
const RECOMMENDED: u64 = 16 << 30;

/// Warns where the machine, or the container zainod is in, has less than
/// [`RECOMMENDED`].
pub(crate) fn check_memory() {
    let Some(memory) = memory(Path::new("/")) else {
        tracing::debug!("the host's memory is not known here");
        return;
    };
    if memory < RECOMMENDED {
        tracing::warn!(
            memory_gib = memory >> 30,
            recommended_gib = RECOMMENDED >> 30,
            "less memory than zainod can need: it runs on far less while blocks are small, and \
             would run out if hours of blocks were all full"
        );
    }
}

/// The machine's memory, or the limit of a cgroup zainod is in where that is
/// less; `None` where neither can be read. `root` is `/`.
fn memory(root: &Path) -> Option<u64> {
    let read = |path: &str| std::fs::read_to_string(root.join(path)).ok();
    let total = read("proc/meminfo").and_then(|info| {
        let line = info
            .lines()
            .find_map(|line| line.strip_prefix("MemTotal:"))?;
        let kib: u64 = line.trim().strip_suffix("kB")?.trim().parse().ok()?;
        kib.checked_mul(1_024)
    });
    // cgroup v2: the limit is the least of the group's own and its parents'
    let group = read("proc/self/cgroup")
        .and_then(|groups| {
            let group = groups.lines().find_map(|line| line.strip_prefix("0::/"));
            group.map(str::to_owned)
        })
        .unwrap_or_default();
    let limits = Path::new(&group).ancestors().filter_map(|group| {
        let path = Path::new("sys/fs/cgroup").join(group).join("memory.max");
        // "max": no limit
        read(path.to_str()?)?.trim().parse::<u64>().ok()
    });
    total.into_iter().chain(limits).min()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A root holding `files`.
    fn host(files: &[(&str, &str)]) -> tempfile::TempDir {
        let root = tempfile::tempdir().expect("a directory");
        for (path, contents) in files {
            let path = root.path().join(path);
            std::fs::create_dir_all(path.parent().expect("a parent")).expect("created");
            std::fs::write(path, contents).expect("written");
        }
        root
    }

    #[test]
    fn the_least_of_the_machine_and_its_cgroups_is_the_memory() {
        const MACHINE: (&str, &str) = (
            "proc/meminfo",
            "MemTotal:       65536 kB\nMemFree:        1024 kB\n",
        );
        const GROUP: (&str, &str) = ("proc/self/cgroup", "0::/system.slice/zainod.service\n");
        type Files = &'static [(&'static str, &'static str)];
        const OWN: &str = "sys/fs/cgroup/system.slice/zainod.service/memory.max";
        const PARENT: &str = "sys/fs/cgroup/system.slice/memory.max";
        let cases: [(Files, Option<u64>); 6] = [
            (&[], None),
            (&[MACHINE], Some(65_536 << 10)),
            (&[MACHINE, GROUP, (OWN, "max\n")], Some(65_536 << 10)),
            (&[MACHINE, GROUP, (OWN, "4096\n")], Some(4_096)),
            (
                &[MACHINE, GROUP, (OWN, "max\n"), (PARENT, "8192\n")],
                Some(8_192),
            ),
            // a container sees its own group as the root
            (
                &[
                    MACHINE,
                    ("proc/self/cgroup", "0::/\n"),
                    ("sys/fs/cgroup/memory.max", "2048\n"),
                ],
                Some(2_048),
            ),
        ];
        for (files, expected) in cases {
            assert_eq!(memory(host(files).path()), expected, "{files:?}");
        }
    }
}
