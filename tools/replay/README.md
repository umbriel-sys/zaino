# replay

Serves a synced node's JSON-RPC with the chain cut at a tip that moves at a
set rate, so a `zainod` behind it follows blocks already mined: what its chain
head costs in memory and CPU on a stretch of real, full blocks. A standalone
workspace: not test code, not a production crate, and part of neither build.

## Running it

Testnet blocks 4,680,000 to 4,688,000 are a long run of busy ones. They need a Testnet zebrad synced past them, serving JSON-RPC without a cookie.

1. Sync a store that ends at the first block. Serve the node cut there, and
   run a `zainod` (`kind = "zcash_rpc"`) on it until `/readyz` answers
   `"local":true`:

   ```sh
   cd tools/replay
   cargo run --release -- --node 18232 --listen 18942 \
     --start 4680000 --end 4688000 --rate 20
   ```

   with `rpc_address = "127.0.0.1:18942"` and `[persistence] path` set to a
   scratch directory. Keep a copy of the store to run again from.

2. Move the tip: `curl http://127.0.0.1:18942/go`.

3. Watch `zainod`'s `VmRSS` and `VmHWM` in `/proc/<pid>/status`, and how far
   its `getblockcount` is behind `curl http://127.0.0.1:18942/tip`.

Measured at commit `c55898d79`, at 20 blocks a second: a peak of 4.5 GiB, 1.6 GiB a minute after the
last block, at most 342 blocks behind, and no error in its log. The mempool is served empty.
