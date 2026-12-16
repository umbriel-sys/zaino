# Running Zaino

`zainod` is the daemon. It connects to one validator (zebrad 8.0.0 or later),
builds its indexes from it, and serves the lightwalletd gRPC protocol and a
zcash JSON-RPC subset. This page gets it running; the full configuration and
serving reference is [`zainod`'s guide](../packages/zainod/usage.md).

Give it 24 GiB of memory: it uses a few while blocks are small, and up to that
where hours of blocks in a row are full
([why](../packages/zainod/usage.md#memory)).

## Build

```sh
git clone https://github.com/umbriel-sys/zaino.git
cd zaino
cargo build --release -p zainod          # target/release/zainod
```

`zainod --version` prints the version and the commit built, as
`0.12.0+git.1a2b3c4d5`.

The Rust toolchain is pinned in `rust-toolchain.toml`. Build features:

| Feature | Effect |
| --- | --- |
| `health` (default) | the admin listener: `/livez`, `/readyz` |
| `prometheus` | `/metrics` on the admin listener |
| `no_tls_use_unencrypted_traffic` | lets gRPC bind a public address without TLS; testing or trusted networks only |
| `allow_unencrypted_public_json_rpc_bind` | lets JSON-RPC bind a public address; only where something else encrypts the link |

## Configure

```sh
zainod generate-config                   # writes $XDG_CONFIG_HOME/zaino/zainod.toml
zainod generate-config --output ./zainod.toml
```

The generated file lists every setting with a comment
([example](./example_configs/zainod.toml)): active lines are the defaults
(Mainnet, a zebrad on this host, the `lightclient` index set, the gRPC
server), optional ones are commented out. [`zainod-full.toml`](./example_configs/zainod-full.toml)
builds every index and serves JSON-RPC as well. The settings to decide:

```toml
network = "Mainnet"                 # Mainnet | PubTestnet | ConfiguredTestnet | Regtest ("Testnet" is accepted)

[validator]
kind = "zebra"                      # "zebra" | "zcash_rpc"
rpc_address = "127.0.0.1:8232"
cookie_path = "/var/cache/zebra/.cookie"

[validator.read_state]              # kind = "zebra" only
state_path = "/var/cache/zebra"
grpc_address = "127.0.0.1:8230"

[indexes]
set = "lightclient"                 # the default; lightclient | zcash_rpc | full | empty

[persistence]
path = "/var/cache/zaino"
```

- **`kind = "zebra"`** reads zebrad's state directory directly as well as
  its JSON-RPC, so zainod must run on the same host as zebrad. It is the
  faster source.
- **`kind = "zcash_rpc"`** uses JSON-RPC alone and works across hosts.
- **`[indexes].set`** chooses what Zaino answers from its own state:
  `lightclient` for wallets, `zcash_rpc` for the JSON-RPC reads, `full` for
  both, `empty` to store nothing and pass every read to the validator. A
  read whose index is not built is the validator's. `enable` adds single
  indexes to a set (`enable = ["history_tree"]`). With `delete_stale` (the
  default) an index the set no longer names is deleted from disk at start.

Every key can also come from the environment as `ZAINO_<SECTION>__<KEY>`
(for example `ZAINO_VALIDATOR__RPC_ADDRESS`). Keys ending in `password`,
`secret`, `token`, `cookie` or `private_key` are refused from the
environment: they belong in the file. A key from the pre-v2 layout is refused
at startup with an error naming its replacement.

### The validator's side

zainod needs three things from zebrad
([example](./example_configs/zebrad.toml)):

| zebrad setting | zainod setting |
| --- | --- |
| `[rpc] listen_addr` | `validator.rpc_address` |
| `[rpc] indexer_listen_addr` | `validator.read_state.grpc_address` (`zebra` kind) |
| `[state] cache_dir` | `validator.read_state.state_path` (`zebra` kind) |

zebrad enables cookie authentication by default and writes
`<cookie_dir>/.cookie`; give that path as `validator.cookie_path`, or set
`user` and `password`. With neither, zainod sends no credentials.

## Start

```sh
zainod start                             # the default config path
zainod start --config ./zainod.toml
```

zainod checks the validator is on the configured network, then serves at
once. A store that is still building does not delay serving: the validator
answers whatever the indexes do not hold yet.

Each start-up step is logged as it begins and ends, and a step still running
says so every 10 seconds:

1. `connecting to the validator`: its JSON-RPC is probed, then its network
   and activation heights are checked.
2. `opening zebra's state read-only` (`kind = "zebra"`): zebrad's database is
   opened and its write-ahead log replayed. On a large or recently synced
   node this takes a minute or more.
3. `waiting for it to reach the validator's tip`: the state and the
   JSON-RPC must name the same tip block.
4. `building the chain head`: the most recent blocks are read from the
   validator.
5. `Zaino is serving`: the listen addresses. A `Zaino status check` line
   follows at once and every 10 seconds, with each component's state, and
   `local = true` once every answer comes from Zaino's own indexes.

The store then builds in the background, which takes hours on Mainnet:

- `chain store opened` lists each index and the height it holds.
- `building the store` gives the range; `store build progress` follows every
  30 seconds with the height, percent, blocks per second and time remaining.
- `the chain head's extensions wait for the store to catch up` is expected
  during that build: recent compact blocks and tree states are answered from
  the validator until the store reaches the chain head.
- `the store is built to the chain head's floor`, then `building the chain
  head's extensions`, end it.

### Stop

SIGTERM or ctrl-c stops zainod at any point and it exits 0. While serving it
closes the servers and flushes the store. During start-up it stops the step
it is on, flushes the store if that is already open, and logs `received
shutdown signal while starting`. `docker stop` and a Kubernetes pod teardown
send SIGTERM.

## Network exposure

| Listener | Config | Rule |
| --- | --- | --- |
| gRPC | `[serve.grpc]` | a public address needs TLS (`tls = { cert_path, key_path }`); without it the bind is refused at startup |
| JSON-RPC | `[serve.jsonrpc]`; absent = not served | no transport encryption: private or loopback addresses only, a public bind is refused at startup |
| Admin | `[admin]`; absent = off | unauthenticated and unencrypted: keep it on loopback or the scraper's network |

Do not expose JSON-RPC to an untrusted network. Set
`[serve.jsonrpc].cookie_dir` to require cookie authentication.

## Logs

`RUST_LOG` sets the filter; `ZAINOLOG_FORMAT` chooses `stream`, `tree` or
`json`. See [logging](./logging.md).

## Containers

The image is built from the repository root:

```sh
podman build -f docker/Dockerfile -t zainod \
  --build-arg ZAINO_GIT_COMMIT_ID="$(git rev-parse HEAD)" \
  --build-arg ZAINO_GIT_BRANCH="$(git rev-parse --abbrev-ref HEAD)" \
  --build-arg ZAINO_GIT_COMMIT_DATE="$(git log -1 --format=%ct)" .
```

Add `--build-arg CARGO_FEATURES=prometheus` for a feature.

| Build arg | Values | Default |
| --- | --- | --- |
| `CARGO_FEATURES` | comma-separated features | none |
| `CARGO_PROFILE` | `release`, `profiling` (frame pointers and line tables) | `release` |
| `ZAINO_GIT_COMMIT_ID`, `ZAINO_GIT_BRANCH` | the commit and branch built; the commit is in `zainod --version`, both in `GetLightdInfo` | `unknown` |
| `ZAINO_GIT_COMMIT_DATE` | the commit's time in seconds since the Unix epoch: `GetLightdInfo`'s `buildDate` | `unknown` |

The build context has no `.git`, so the image knows its commit only through
these.

The container runs `zainod start` as a non-root user (UID 1000) and refuses
to start as root. It reads its config from `/app/config/zainod.toml` and
keeps its store in `/app/data`:

```sh
podman run --rm --userns=keep-id \
  -p 8137:8137 \
  -v ./zainod.toml:/app/config/zainod.toml:ro,Z \
  -v zaino-data:/app/data \
  zainod
```

`--userns=keep-id` maps the container's user to yours, so files in the data
volume stay owned by you. With the `zebra` validator kind the container also
needs zebrad's state directory mounted at `validator.read_state.state_path`.

To write a starting config with the image, mount a config directory writable
by UID 1000 and run `generate-config`; the file appears as
`./config/zainod.toml`:

```sh
mkdir -p ./config
podman run --rm --userns=keep-id -v ./config:/app/config:Z zainod generate-config
```

### Health checks

The admin listener answers two probes
([details](../packages/zainod/usage.md#the-admin-listener)):

| Path | `200` means | Use as |
| --- | --- | --- |
| `/livez` | the daemon's main loop is running | liveness: restart on failure |
| `/readyz` | the daemon answers requests now | readiness: route traffic on success |

`/livez` stays `200` while the daemon starts and fails only once the loop
has been stuck for 30 seconds. `/readyz` is `503` until the servers are up,
and its JSON body lists every component and index.

In the image the listener is always on. Its address is the
`ZAINO_ADMIN__LISTEN_ADDRESS` environment variable, default
`127.0.0.1:9137`, which takes precedence over `[admin]` in the config file.
To reach it from outside the container (a Prometheus scrape, a Kubernetes
probe), set the variable to `0.0.0.0:9137` and publish the port; it is
unauthenticated.

The image's `HEALTHCHECK` asks `/livez` at that address. Docker runs it.
Podman ignores it unless the image is built with `--format docker`, and
Kubernetes ignores it always: give the pod its own probes.

```yaml
env:
  - name: ZAINO_ADMIN__LISTEN_ADDRESS
    value: "0.0.0.0:9137"
livenessProbe:
  httpGet: { path: /livez, port: 9137 }
  periodSeconds: 30
readinessProbe:
  httpGet: { path: /readyz, port: 9137 }
  periodSeconds: 10
```

## Nix

The repository is a flake:

```sh
nix build .#zainod                       # ./result/bin/zainod
nix develop                              # a shell with the pinned toolchain and build tools
```

## Upgrading from 0.11

Upgrade before NU8 activates: block 3,685,000 on Mainnet. 0.11 cannot read an
NU8 block. It keeps running and answering, but its chain stops at the block
before.

1. Upgrade the validator first: zebrad 8.0.0 or Zakura 1.10.0, or later. With
   `validator.kind = "zebra"` let zebrad run once, so it upgrades its state
   database to format 30. That is one way: keep a copy if you may need to go
   back.
2. Start the new `zainod` on the same config and store. No key changed;
   `ConfiguredTestnet` now needs `validator.kind = "zcash_rpc"`.

The first start rebuilds the indexes whose format changed: `address_history`,
`spent`, `transparent` and `tx_out_set`, where your index set has them. The
others are kept. This can take hours on Mainnet. Until then the validator
answers the reads it can, and those only Zaino serves (`getaddressdeltas`,
`getspentinfo`, `gettxoutsetinfo`) are refused. The old directories are
deleted unless `[indexes].delete_stale` is `false`, so going back to 0.11
means building them again.

## Upgrading from 0.10

- **The validator** must be zebrad 8.0.0 or later. With
  `validator.kind = "zebra"` Zaino reads zebrad's state database, format 30:
  upgrade zebrad and let it run once first.
- **The store is new.** 0.11 does not read the 0.10 database; it builds its
  own store from the validator, and the validator answers reads until each
  index is built.
- **The old database is deleted.** With `[indexes].delete_stale = true` (the
  default) the first start deletes the 0.10 database directory,
  `<persistence.path>/<network>/v1`. Set `delete_stale = false` before that
  start to keep it; it is then left in place and logged.
- **The config layout changed.** A 0.10 file is refused at startup, naming
  the first old key and its replacement. `zainod generate-config` writes the
  new layout with every setting commented.

| 0.10 key | 0.11 key |
| --- | --- |
| `backend` | `validator.kind` |
| `validator_settings` | `validator` |
| `zebra_db_path` | `validator.read_state.state_path` |
| `storage` | `persistence` |
| `ephemeral_finalised_state` | `indexes.set = "empty"` |
| `grpc_settings` | `serve.grpc` |
| `json_server_settings` | `serve.jsonrpc` |
| `service` | `serve.stream_timeout_secs` and `serve.stream_channel_size` |
| `metrics_endpoint` | `admin.listen_address` |

## As a library

`zainodlib::indexer::launch(config, Listeners)` starts the daemon in-process
and returns its task and a handle
([details](../packages/zainod/usage.md#the-library-handle)). To build on the
service without the servers, use
[`zaino-service`](../packages/zaino-service/usage.md).
