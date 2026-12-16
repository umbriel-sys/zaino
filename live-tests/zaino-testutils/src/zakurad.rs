//! `zakurad` subprocess: a [`Validator`] that serves NU8 chains.
//!
//! A binary under test, found at `ZAKURAD_BIN` or on `PATH`; Zaino links no
//! Zakura crate. Its regtest mirrors the mock validator's network: a deferred
//! lockbox stream from NU6, an FDLDF stream from NU8, the NU6.1 lockbox
//! disbursement Zakura requires, and coinbases paid to the `OP_TRUE` P2SH
//! address, which anyone can spend without a signature.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use tempfile::TempDir;
use zaino_primitives::types::{ActivationHeights, TransparentAddress};

use crate::process::{self, Process};
use crate::rpc::JsonRpcClient;
use crate::validator::{activation_heights_from_info, Launch, Network, Validator, LOCKBOX_ADDRESS};

const RPC_OPENED: &str = "zakura_rpc::server: Opened RPC endpoint at ";
const FATAL: &[&str] = &[" panicked at", "Address already in use"];
const START_TIMEOUT: Duration = Duration::from_secs(120);
const STOP_GRACE: Duration = Duration::from_secs(60);

/// The deferred lockbox's share of each subsidy from NU6, in hundredths.
pub const DEFERRED_SHARE: u64 = 12;
/// The FDLDF lockbox's share from NU8.
pub const FDLDF_SHARE: u64 = 8;
/// What the NU6.1 activation block disburses, in zatoshis.
pub const LOCKBOX_DISBURSEMENT: u64 = 1;

/// The redeem script `OP_TRUE`.
pub const OP_TRUE_REDEEM: [u8; 1] = [0x51];
/// The P2SH script paying `OP_TRUE`: `OP_HASH160 <HASH160(OP_TRUE)> OP_EQUAL`.
pub const OP_TRUE_SCRIPT: [u8; 23] = [
    0xa9, 0x14, 0xda, 0x17, 0x45, 0xe9, 0xb5, 0x49, 0xbd, 0x0b, 0xfa, 0x1a, 0x56, 0x99, 0x71, 0xc7,
    0x7e, 0xba, 0x30, 0xcd, 0x5a, 0x4b, 0x87,
];

/// The regtest address of [`OP_TRUE_SCRIPT`].
pub fn op_true_address() -> Result<String> {
    let network = zaino_primitives::types::Network::Regtest;
    TransparentAddress::from_standard_script(&OP_TRUE_SCRIPT, network)
        .map(String::from)
        .context("the OP_TRUE script is a standard P2SH script")
}

/// A regtest schedule both validators run: through NU6 at height 1, NU6.1 to
/// NU7 at 2 (NU6.1 follows the NU6 that funds its lockbox), NU8 at `nu8`.
pub fn regtest_heights(nu8: Option<u32>) -> ActivationHeights {
    ActivationHeights {
        before_overwinter: Some(1),
        overwinter: Some(1),
        sapling: Some(1),
        blossom: Some(1),
        heartwood: Some(1),
        canopy: Some(1),
        nu5: Some(1),
        nu6: Some(1),
        nu6_1: Some(2),
        nu6_2: Some(2),
        nu6_3: Some(2),
        nu7: Some(2),
        nu8,
    }
}

/// How to launch a zakurad.
#[derive(Clone, Debug)]
pub struct ZakuradConfig {
    /// The regtest schedule.
    pub heights: ActivationHeights,
    /// A state directory to start from, copied into the run directory.
    pub state_from: Option<PathBuf>,
    /// A fixed RPC port instead of an OS-assigned one, so a respawned node
    /// keeps the address an indexer already holds.
    pub port: Option<u16>,
    /// The height a restored state holds; launch waits until the node
    /// reports it.
    pub expect_height: Option<u32>,
    /// A miner address in place of the `OP_TRUE` address.
    pub miner: Option<String>,
}

impl ZakuradConfig {
    /// A fresh regtest on `heights`.
    pub fn regtest(heights: ActivationHeights) -> Self {
        Self {
            heights,
            state_from: None,
            port: None,
            expect_height: None,
            miner: None,
        }
    }

    /// Pays coinbase to `address` instead of the `OP_TRUE` address.
    pub fn mine_to_address(mut self, address: impl Into<String>) -> Self {
        self.miner = Some(address.into());
        self
    }

    /// Starts from the state directory at `dir`.
    pub fn state_from(mut self, dir: impl Into<PathBuf>) -> Self {
        self.state_from = Some(dir.into());
        self
    }

    /// Waits at launch until the node reports `height`.
    pub fn expect_height(mut self, height: u32) -> Self {
        self.expect_height = Some(height);
        self
    }
}

/// A running zakurad.
#[derive(Debug)]
pub struct Zakurad {
    process: Process,
    rpc_addr: SocketAddr,
    state_dir: PathBuf,
    rpc: JsonRpcClient,
    network: Network,
    heights: ActivationHeights,
    miner: Option<String>,
    _run_dir: TempDir,
}

impl Zakurad {
    /// The `zakurad` binary: `ZAKURAD_BIN`, else `zakurad` on `PATH`.
    pub fn binary() -> PathBuf {
        process::binary("zakurad", "ZAKURAD_BIN")
    }

    /// Launches zakurad and waits until its RPC answers. A fresh regtest is
    /// left at genesis.
    pub async fn launch(config: ZakuradConfig) -> Result<Self> {
        let bin = Self::binary();
        version(&bin).await?;
        let run_dir = tempfile::Builder::new()
            .prefix("zaino-zakurad-")
            .tempdir()?;
        let state_dir = run_dir.path().join("state");
        if let Some(src) = &config.state_from {
            process::copy_dir(src, &state_dir).with_context(|| "copy chain cache")?;
        }
        let config_path = run_dir.path().join("zakurad.toml");
        std::fs::write(&config_path, render_config(&config, &state_dir)?)?;

        let mut process = Process::spawn(
            "zakurad",
            &bin,
            ["-c", &config_path.display().to_string(), "start"],
            run_dir.path(),
            Stdio::null(),
        )?;
        let line = process
            .wait_for_line(RPC_OPENED, FATAL, START_TIMEOUT)
            .await?;
        let rpc_addr: SocketAddr = line
            .split_whitespace()
            .last()
            .and_then(|addr| addr.parse().ok())
            .with_context(|| format!("no socket address at the end of {line:?}"))?;
        let rpc = JsonRpcClient::new(rpc_addr);
        process::poll(
            "zakurad `getblocktemplate` answering",
            Duration::from_millis(50),
            START_TIMEOUT,
            || async { rpc.call_value("getblocktemplate", json!([])).await.ok() },
        )
        .await
        .with_context(|| process.log_tail())?;

        let zakurad = Self {
            process,
            rpc_addr,
            state_dir,
            rpc,
            network: Network::Regtest(config.heights),
            heights: config.heights,
            miner: config.miner.clone(),
            _run_dir: run_dir,
        };
        if let Some(expected) = config.expect_height {
            let rpc = &zakurad.rpc;
            process::poll(
                &format!("restored zakurad reaching height {expected}"),
                Duration::from_millis(100),
                START_TIMEOUT,
                || async {
                    let height = chain_height(rpc).await.ok()?;
                    (height >= expected).then_some(height)
                },
            )
            .await
            .with_context(|| zakurad.process.log_tail())?;
        }
        Ok(zakurad)
    }

    /// Stops this node and launches another on the same port from the state
    /// at `state_from`, holding `height`: an indexer that held this node's
    /// address now talks to a validator on a possibly different chain.
    pub async fn respawn_from(mut self, state_from: &Path, height: u32) -> Result<Self> {
        self.process.stop(STOP_GRACE).await?;
        let config = ZakuradConfig {
            heights: self.heights,
            state_from: Some(state_from.to_path_buf()),
            port: Some(self.rpc_addr.port()),
            expect_height: Some(height),
            miner: self.miner.clone(),
        };
        drop(self);
        Self::launch(config).await
    }

    /// The raw block at `height`, hex, as `submit_block` takes it.
    pub async fn raw_block(&self, height: u32) -> Result<String> {
        let raw = self
            .rpc
            .call_value("getblock", json!([height.to_string(), 0]))
            .await?;
        Ok(raw.as_str().context("getblock 0 returns hex")?.to_string())
    }

    /// Submits a block, which may extend a side chain; the node reorgs to it
    /// once that chain is the longest. Returns the new tip height.
    pub async fn submit_block(&self, hex: &str) -> Result<u32> {
        let reply = self.rpc.call_value("submitblock", json!([hex])).await?;
        if let Some(rejection) = reply.as_str() {
            anyhow::bail!("submitblock rejected the block: {rejection}");
        }
        self.chain_height().await
    }

    /// Sends a raw transaction to the node's mempool; returns its txid.
    pub async fn send_raw_transaction(&self, bytes: &[u8]) -> Result<String> {
        let txid = self
            .rpc
            .call_value("sendrawtransaction", json!([hex::encode(bytes)]))
            .await
            .with_context(|| self.process.log_tail())?;
        Ok(txid.as_str().context("sendrawtransaction")?.to_string())
    }

    /// The captured logs.
    pub fn log_tail(&self) -> String {
        self.process.log_tail()
    }
}

async fn chain_height(rpc: &JsonRpcClient) -> Result<u32> {
    let info = rpc.call_value("getblockchaininfo", json!([])).await?;
    let height = info
        .get("blocks")
        .and_then(Value::as_u64)
        .context("getblockchaininfo.blocks")?;
    Ok(u32::try_from(height)?)
}

impl Validator for Zakurad {
    fn network(&self) -> &Network {
        &self.network
    }

    fn rpc_addr(&self) -> SocketAddr {
        self.rpc_addr
    }

    fn rpc(&self) -> &JsonRpcClient {
        &self.rpc
    }

    async fn chain_height(&self) -> Result<u32> {
        chain_height(&self.rpc).await
    }

    async fn best_block_hash(&self) -> Result<String> {
        let hash = self.rpc.call_value("getbestblockhash", json!([])).await?;
        Ok(hash.as_str().context("getbestblockhash")?.to_string())
    }

    async fn activation_heights(&self) -> Result<ActivationHeights> {
        let info = self.rpc.call_value("getblockchaininfo", json!([])).await?;
        activation_heights_from_info(&info)
    }

    async fn generate_blocks(&self, n: u32) -> Result<u32> {
        let target = self.chain_height().await? + n;
        self.rpc
            .call_value("generate", json!([n]))
            .await
            .with_context(|| self.process.log_tail())?;
        let rpc = &self.rpc;
        process::poll(
            &format!("zakurad reaching height {target}"),
            Duration::from_millis(50),
            Duration::from_secs(30) + Duration::from_secs(u64::from(n)),
            || async {
                let height = chain_height(rpc).await.ok()?;
                (height >= target).then_some(height)
            },
        )
        .await
    }

    async fn generate_blocks_to(&self, _n: u32, address: &str) -> Result<u32> {
        // every coinbase pays the OP_TRUE address the signer spends from
        anyhow::bail!("zakurad mines to its configured miner address, not {address}")
    }

    async fn snapshot(mut self, dir: &Path) -> Result<()> {
        // the non-finalised backup is written at most every few seconds
        let tip = self.best_block_hash().await?;
        let backup = self
            .state_dir
            .join("non_finalized_state")
            .join("regtest")
            .join(&tip);
        process::poll(
            "zakurad backing up its tip",
            Duration::from_millis(250),
            Duration::from_secs(30),
            || async { backup.exists().then_some(()) },
        )
        .await?;
        self.process.stop(STOP_GRACE).await?;
        process::copy_dir(&self.state_dir, dir)
    }
}

impl Launch for Zakurad {
    const NAME: &'static str = "zakurad";
    type Config = ZakuradConfig;

    fn regtest(heights: ActivationHeights) -> ZakuradConfig {
        ZakuradConfig::regtest(heights)
    }

    fn restored(config: ZakuradConfig, dir: &Path, height: u32) -> ZakuradConfig {
        config.state_from(dir).expect_height(height)
    }

    async fn version() -> Result<String> {
        version(&Self::binary()).await
    }

    async fn launch(config: ZakuradConfig) -> Result<Self> {
        Zakurad::launch(config).await
    }
}

/// Runs `zakurad --version`.
pub async fn version(bin: &Path) -> Result<String> {
    let output = process::run(bin, &["--version".to_string()], None)
        .await
        .with_context(|| {
            format!(
                "zakurad not runnable at {} (set ZAKURAD_BIN or put zakurad on PATH)",
                bin.display()
            )
        })?;
    Ok(output.trim().to_string())
}

/// The `zakurad.toml` for `config`.
pub fn render_config(config: &ZakuradConfig, state_dir: &Path) -> Result<String> {
    let heights = &config.heights;
    let (Some(nu6), Some(nu6_1)) = (heights.nu6, heights.nu6_1) else {
        anyhow::bail!("the zakurad regtest needs NU6 and NU6.1: {heights:?}");
    };
    ensure!(
        nu6 < nu6_1,
        "NU6.1's activation block disburses from a lockbox NU6 funded: NU6 must be below it"
    );
    let state_dir = state_dir.display();
    let port = config.port.unwrap_or(0);
    let miner = match &config.miner {
        Some(address) => address.clone(),
        None => op_true_address()?,
    };
    let mut out = format!(
        "\
[network]
cache_dir = false
listen_addr = \"127.0.0.1:0\"
network = \"Regtest\"
initial_mainnet_peers = []
initial_testnet_peers = []
p2p_stack = \"legacy\"

[rpc]
enable_cookie_auth = false
listen_addr = \"127.0.0.1:{port}\"

[state]
cache_dir = \"{state_dir}\"
ephemeral = false

[tracing]
use_color = false
filter = \"info\"

[mining]
miner_address = \"{miner}\"

[network.testnet_parameters.activation_heights]
"
    );
    let entries = [
        ("Canopy", heights.canopy),
        ("NU5", heights.nu5),
        ("NU6", heights.nu6),
        ("\"NU6.1\"", heights.nu6_1),
        ("\"NU6.2\"", heights.nu6_2),
        ("\"NU6.3\"", heights.nu6_3),
        ("NU7", heights.nu7),
        ("NU8", heights.nu8),
    ];
    for (key, height) in entries {
        if let Some(height) = height {
            out.push_str(&format!("{key} = {height}\n"));
        }
    }
    out.push_str(&format!(
        "
[[network.testnet_parameters.lockbox_disbursements]]
address = \"{LOCKBOX_ADDRESS}\"
amount = {LOCKBOX_DISBURSEMENT}
"
    ));
    // the deferred stream alone until NU8, then beside the FDLDF stream
    let deferred = format!("{{ receiver = \"Deferred\", numerator = {DEFERRED_SHARE} }}");
    let fdldf = format!("{{ receiver = \"FDLDF\", numerator = {FDLDF_SHARE} }}");
    let stream = |start: u32, end: u32, recipients: &str| {
        format!(
            "
[[network.testnet_parameters.funding_streams]]
height_range = {{ start = {start}, end = {end} }}
recipients = [{recipients}]
"
        )
    };
    const STREAMS_END: u32 = 1_000_000;
    match heights.nu8 {
        Some(nu8) => {
            out.push_str(&stream(nu6, nu8, &deferred));
            out.push_str(&stream(nu8, STREAMS_END, &format!("{deferred}, {fdldf}")));
        }
        None => out.push_str(&stream(nu6, STREAMS_END, &deferred)),
    }
    Ok(out)
}
