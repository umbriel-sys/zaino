# Served RPCs

Every method `zainod` serves, and where its answer comes from. Parameters,
results, error codes and limits are in
[`zainod`'s guide](../packages/zainod/usage.md#serving).

Where an answer comes from:

- **Zaino**: Zaino's own state. For a chain read that means the indexes of
  the chain store and the chain head. Without the index that serves it (see
  `[indexes]`), or at a height the store has not built yet, the validator
  answers instead; nothing is refused for being unbuilt.
- **Mempool**: Zaino's mirror of the validator's mempool.
- **Validator**: passed through; Zaino keeps nothing for it.

## gRPC: `cash.z.wallet.sdk.rpc.CompactTxStreamer`

The [lightwallet protocol](https://github.com/zcash/lightwallet-protocol),
v0.7.0 (`LightdInfo.lightwalletProtocolVersion`), which adds PQ transparent
data. See [NU8](#nu8-v7-transactions-and-pq-transparent-coins).

| Method | From |
| --- | --- |
| `GetLatestBlock` | Zaino |
| `GetBlock`, `GetBlockNullifiers` | Zaino |
| `GetBlockRange`, `GetBlockRangeNullifiers` | Zaino, as encoded frames shared between clients |
| `GetTransaction` | Zaino places the transaction (chain or mempool); bytes from the mempool, else the validator |
| `SendTransaction` | Validator |
| `GetTaddressTxids`, `GetTaddressTransactions` | Zaino for the txids; each transaction as `GetTransaction` |
| `GetTaddressBalance`, `GetTaddressBalanceStream` | Zaino |
| `GetAddressUtxos`, `GetAddressUtxosStream` | Zaino |
| `GetMempoolTx`, `GetMempoolStream` | Mempool |
| `GetTreeState`, `GetLatestTreeState` | Zaino |
| `GetSubtreeRoots` | Zaino |
| `GetLightdInfo` | Validator, with Zaino's tip and build |
| `GetStandardFee` | Validator; `UNIMPLEMENTED` when it lacks `getstandardfee` |
| `Ping` | never enabled: `FAILED_PRECONDITION`, as lightwalletd answers when it is off |

## gRPC: Zaino's own services

| Method | From |
| --- | --- |
| `zaino.lightclient.v1.LightClientService/GetBlockHeaders` | Zaino |
| `zaino.lightclient.v1.LightClientService/GetHistoryProof` | Zaino (the `history_tree` index; `UNIMPLEMENTED` without it) |
| `zaino.index.v1.IndexedTipService/SubscribeIndexedTips` | Zaino |

## JSON-RPC

Shapes and codes follow zebrad 8.

| Method | From |
| --- | --- |
| `getbestblockhash`, `getblockcount`, `getchaintips` | Zaino |
| `getblockhash`, `getblockhashes` | Zaino |
| `getblockheader` | Zaino |
| `getblock` | Validator, at the hash Zaino holds for the block asked |
| `getblockdeltas` | Zaino; the validator where previous outputs are not local |
| `getrawtransaction` | Validator, only for a transaction Zaino places (chain or mempool); raw bytes from the mempool where it holds them |
| `gettxout` | Validator |
| `getspentinfo` | Zaino, then the mempool, then the validator |
| `gettxoutsetinfo` | Zaino (the `tx_out_set` index; −32601 without it) |
| `getaddressbalance`, `getaddresstxids`, `getaddressutxos`, `getaddressdeltas` | Zaino |
| `z_gettreestate`, `z_getsubtreesbyindex` | Zaino |
| `getrawmempool`, `getmempoolinfo` | Mempool |
| `getrawmempool true` | Validator: its own mempool, which can be a moment ahead of or behind the txids Zaino lists |
| `sendrawtransaction` | Validator |
| `validateaddress`, `z_validateaddress` | Zaino (no chain data) |
| `getblockchaininfo` | Validator, with Zaino's chainwork where it holds the block |
| `getinfo`, `getnetworkinfo`, `getpeerinfo`, `ping` | Validator |
| `getmininginfo`, `getnetworksolps`, `getdifficulty`, `getblocksubsidy`, `getstandardfee` | Validator |

A method the validator does not answer is −32601.

Where Zaino answers differently from the validator, by design:

- `chainwork` (`getblockchaininfo`, `getblockheader`): Zaino's own
  cumulative work. zebrad and Zakura report a placeholder `0` in
  `getblockchaininfo` and none in `getblockheader`.
- `getmempoolinfo.usage`: the memory of Zaino's own mempool.
- `z_validateaddress` on Regtest: a `texregtest` address is valid. zebrad and
  Zakura refuse it there, though their `validateaddress` accepts it. They
  agree with Zaino on Mainnet and Testnet.
- `getchaintips`, `getblockhashes`, `getblockdeltas`, `getaddressdeltas`,
  `getspentinfo`, `gettxoutsetinfo`: served by Zaino where the validator has
  no such method.

## NU8: v7 transactions and PQ transparent coins

NU8 activates at 3,685,000 on Mainnet and 4,726,000 on Testnet (ZIP 280). It
adds v7 transactions (ZIP 248) and PQ transparent coins (ZIP 273). A client that names no PQ address and no PQ pool sees what it saw before.

**PQ lookup addresses.** A PQ coin has no script and no legacy address. Its
address is a unified `tu` / `tutest` / `turegtest` string holding one PQ
receiver. Every transparent address method, on both transports, takes one
wherever it takes a `t` address, in either case, mixed freely with legacy
addresses; answers carry its canonical (lower-case) spelling. One for another
network is refused as a legacy address for another network is.
`z_validateaddress` answers it as a valid `unified` address, echoed as sent,
as zebrad 8.0.0 and Zakura do; `validateaddress` answers
`isvalid: false`, since it is not a transparent address.

**Address reading.** Zaino reads addresses with `zcash_address
0.15.0`, as zebrad 8.0.0 does, so `validateaddress` and
`z_validateaddress` accept an all-uppercase Sapling or Unified Address
and a Revision 0 Unified Address holding a PQ receiver beside an Orchard
one, and refuse a Sapling, TEX or Unified Address whose Bech32 padding is
invalid. Zakura (1.10.1) answers `isvalid: false` for an uppercase Unified
Address and for that Revision 0 address, and `true` for a Unified Address
with invalid padding; Zaino answers as zebrad whichever validator it runs on.

**One outpoint space.** A transaction's PQ outputs are numbered after its
legacy outputs: PQ output `j` is index `vout.len() + j`. A legacy input
spends only a legacy output, a PQ input only a PQ output.

**JSON-RPC.**

| Method | With PQ coins and v7 transactions |
| --- | --- |
| `getblock` (verbosity 2), `getrawtransaction` | The validator's fields: `pqvin` (`txid`, `vout`, `scriptSig.hex`, `sequence`; no `asm`) and `pqvout` (`value`, `valueZat`, `n`, `parameterSet`, `format`, `scheme`, `commitment`), both omitted when empty; `valuePoolDeltas` on every v7 transaction; `coinbase` on a v7 coinbase, whose `vin` is empty |
| `getblock` `trees` | The pools the validator listed: zebrad leaves out an empty tree, Zakura lists Ironwood's from its activation |
| `getaddressutxos` | A PQ coin under its lookup address, with an empty `script` and its index in the outpoint space |
| `getaddressbalance`, `getaddresstxids` | PQ coins counted and listed as legacy coins are |
| `getaddressdeltas` (Zaino's own past NU8) | `address` is the lookup address; a receive's `index` is the output's index in the outpoint space, a spend's its place in `pqvin` |
| `getblockdeltas` (Zaino's own) | `pqinputs` (`address`, `satoshis`, `index` in `pqvin`, `prevtxid`, `prevout`) and `pqoutputs` (`address`, `satoshis`, `index` in the outpoint space) beside `inputs` and `outputs`, each omitted when empty |
| `getspentinfo` (Zaino's own) | `index` is the spending input's place in its own list, and `inputList: "pqvin"` says it is a PQ input; absent for a legacy spender |
| `gettxoutsetinfo` (Zaino's own) | PQ coins count in `transactions`, `txouts` and `total_amount`; each adds 78 bytes to `bytes_serialized` and is hashed under its own tag |
| `gettxout` | The validator's answer, which is `null` for every PQ output: `null` does not mean spent. Use `getspentinfo` |
| `getblockchaininfo` | The value pools the validator reports, in its order (`fdldf` last), `nsmValueBalance`, and Zakura's signed `nsmValueBalanceZat` where the validator reports it (zebrad has no such field); `shieldedPoolFreezes` where zebrad has a shielded pool freeze height set |
| `getblocksubsidy` | The validator's streams. From NU8 on Mainnet every stream pays a lockbox: `fundingstreams` is an empty list and `lockboxstreams` has two entries |
| `getblock` (verbosity 3) | The validator's `prevout` on each `pqvin` entry (`generated`, `height`, `value`, `parameterSet`, `format`, `scheme`, `commitment`), as zebra's draft serves it. Zakura serves no verbosity 3: −8 `invalid verbosity value`, from Zaino as from the node |
| `z_gettreestate` (Zaino's own) | zebrad's shape: a pool with no tree at the block is left out. Zakura lists Ironwood with empty `commitments` before its activation; Zaino does not |

No validator serves `getaddressdeltas`, `getblockdeltas`, `getspentinfo` or
`gettxoutsetinfo` past NU8, so these four have no validator to fall back to
there: without their index they are −32601.

**gRPC.**

- `LightdInfo.pqTransparentSupport` and `pqCompactSupport` are both true.
- `GetBlock` always carries `CompactTx.pqVin` and `pqVout`. `GetBlockRange`
  and `GetMempoolTx` carry them only when `PoolType.PQ_TRANSPARENT` is named;
  it selects nothing else, and `TRANSPARENT` does not select PQ data. With no
  pool named, the shielded pools are served, as before. The nullifier
  requests ignore it.
- `CompactPqTxOut.index` is the output's index in the outpoint space.
- `GetAddressUtxos` answers a PQ coin with `pq` set (format, scheme,
  commitment), an empty `script`, and the canonical lookup address.
- `CompactTx.fee` of a v7 transaction is the fee it states.

**Backends.** Both backends serve an NU8 chain: over JSON-RPC whatever the
validator serves, and from zebrad's state (zebrad 8.0.0 or later) with
the zebra crates Zaino links. With `validator.kind = "zebra"`, an operator's
`preciousblock` on zebrad is not followed until the next block; see
[the crate's guide](../packages/zaino-source-zebra/usage.md#preciousblock-is-not-followed).
