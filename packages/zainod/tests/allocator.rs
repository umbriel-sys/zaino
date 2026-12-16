//! `zainod` has one allocator: the C++ runtime RocksDB runs on takes its
//! memory from the binary's own `malloc`, not from glibc's.
#![cfg(all(target_os = "linux", target_env = "gnu"))]

use std::process::Command;

#[test]
fn the_cpp_runtime_allocates_through_the_binary() {
    let zainod = env!("CARGO_BIN_EXE_zainod");
    // the loader says which file each symbol of each library resolved to
    let output = Command::new(zainod)
        .arg("--version")
        .env("LD_DEBUG", "bindings")
        .env("LD_BIND_NOW", "1")
        .output()
        .expect("zainod runs");
    assert!(output.status.success(), "{}", output.status);
    let bindings = String::from_utf8_lossy(&output.stderr);
    for function in ["malloc", "free"] {
        let symbol = format!("symbol `{function}'");
        let bound: Vec<&str> = bindings
            .lines()
            .filter(|line| line.contains(&symbol) && line.contains("binding file"))
            .collect();
        let from_cpp = bound
            .iter()
            .filter(|line| {
                let from = line.split(" to ").next().unwrap_or_default();
                from.contains("libstdc++")
            })
            .count();
        assert!(from_cpp > 0, "no {function} of libstdc++ in: {bound:#?}");
        for line in bound {
            let to = line.split(" to ").nth(1).unwrap_or_default();
            assert!(to.starts_with(zainod), "{line}");
        }
    }
}
