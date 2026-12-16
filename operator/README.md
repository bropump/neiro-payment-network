# NPN Operator (`npn`)

Cross-platform Solana mainnet Kora operator for the Neiro Payment Network — a single lightweight binary for **macOS, Linux, and Windows** with an interactive `ratatui` terminal UI and headless daemon mode.

## Core Kora policy

**We do not modify core Kora (`vendor/kora`).** The vendored Kora crate is kept strictly unmodified. All NPN-specific functionality, hosting, relay/TPU delivery, TUI, and security/policy hardening live exclusively in `crates/npn-core`, `crates/npn-cli`, and `kora.toml`.

## Start locally

**Docker on ARM64** — Start Docker, extract the NPN Docker package, and open **Start.command** on a Mac or run `./Start.command` on Linux. It loads the bundled image and starts Redis automatically. The launcher uses a dedicated persistent volume. Existing deployments with their own volumes should [upgrade in place](docker/redis/README.md).

**Native Mac or Linux** — Open **Install.command** in the extracted build folder or run `sh install.sh` beside the archive and checksum list. Then run `~/.local/bin/npn`. The installer verifies the archive before replacing the binary. Wallets and settings stay separate.

## Terminal settings

**Settings · Language** follows the system by default. Choose English, Español, Français, 简体中文, 繁體中文, 日本語, Italiano, हिन्दी, Português (Brasil), Deutsch or 한국어 with the arrow keys or a click, then press Enter to save. Esc cancels. Changes apply immediately. This preference lives in a separate `language` file in the operator config directory and leaves the wallet, Kora policy and relay untouched.

For remote terminals, System uses the server session locale. The Docker launcher passes only a supported language code from that session when starting a container. Fallback is English. The interactive dashboard, local forms and initial setup prompts are translated. Commands, shortcuts, numeric input (decimal point), external errors, logs and some command-line messages keep their original format.

**Your listing** appears first in Settings. Open **Mainnet listing** to review setup or changes. When the operator has a published listing, **Leave network** shows its refundable rent and the maximum network fee. Fresh owner approval is required to remove the listing. Leaving returns this installation’s listing rent to its wallet. The shared NEIRO account stays open, including when empty. New listings use a separate record per installation. A matching existing wallet listing continues to work at its published URL.

Choose **NPN relay**, **Cloudflare relay**, or **Custom relay** in Settings. Each uses `<origin>/n/<installation-id>` as its public URL. A private installation key and the active payment wallet both authenticate the outbound WebSocket. The installation ID stays the same when you restore or change a wallet on this installation.

For a domain you already host on an NPN v2 relay, choose **Custom relay** and enter its origin or the full node URL. **Verify relay** checks the selected hostname, the active wallet when online, and an unsigned tunnel challenge. **Use relay** applies the route. An older wallet-address listing needs an explicit **Mainnet listing** review and approval to publish the new URL. An existing personal Worker must run relay v2; its original wallet authorizes the first installation binding.

**Direct hosting · Railway / VPS** is a separate option for a server with its own public HTTPS ingress. Your server host forwards requests to the operator’s HTTP listener.

**Price feed** selects the source of SOL and NEIRO prices. NPN uses the free `price.neiropay.app` feed. Select Jupiter to use your own key. **Check price** requests a NEIRO/SOL quote. **Manage Jupiter key** lets you verify, replace or delete the encrypted key independently of your active feed. Selecting NPN keeps the key. Deleting a key while Jupiter is active switches the operator to NPN. Changes to the active feed restart Kora.

**Fee policy** offers cost plus a percentage, a fixed NEIRO amount, or free sponsorship. Fixed pricing can require the fee to cover cost. **Sponsor limit** sets the most SOL Kora can spend on one transaction. **Request limit** controls requests per second. The terminal starts from the same Bunny TOML shipped with the Seeker. Its defaults allow all programs, up to 10 signatures and up to 0.25 SOL per transaction. Choose your markup in Fee policy or edit the fraction under `[validation.price]`.

Open **Settings → Edit kora.toml** to edit the actual Kora policy in your terminal editor. Saving a valid change there restarts the operator. To edit from a shell or over SSH, use `npn kora edit`, or open the path printed by `npn kora path` in your own editor. Run `npn kora check` and restart the operator to apply external edits. The editor follows `VISUAL`, then `EDITOR`. The terminal validates edits before saving. Keep the NPN NEIRO mint in `allowed_tokens` and as the sole entry in `allowed_spl_paid_tokens`. You can add other supported mints for sponsored operations.

**Programs** switches between All and a list of program IDs. **Mints** lets you add and remove supported mint addresses. **Max signatures** counts every signer on the transaction, including the operator. All three controls edit `kora.toml`. The fee mint in `allowed_spl_paid_tokens` and fixed pricing is always `CTg3ZgYx79zrE1MteDVkmkcGniiFrK1hJ6yiabropump`. The optional `${NPN_LISTING_ACCOUNT}` entry in `disallowed_accounts` expands to the active wallet’s own listing. Existing installations retain their fee choice and custom sponsor caps. The old 0.0001 SOL default migrates to 0.25 SOL.

Applying these controls restarts Kora with the saved policy. An encrypted portable wallet prompts for its password again. Select **Mainnet listing** to review and publish a changed public URL or fee policy. Updating the sponsor or request limit only changes local Kora enforcement.

## What the terminal caches

Each running terminal keeps up to five seconds of successful SOL and NEIRO prices in memory for its selected feed. Concurrent quotes share a fresh response. Once it expires, the next quote needs a successful price lookup. **Check price** and **Verify key** always contact the selected provider. Prices are fetched when needed.

Outside Kora’s own cache, each RPC connection keeps its cluster genesis hash for one hour and node version for one minute. Balances, token and program accounts, blockhashes, rent, simulation, fees and confirmations go to the configured RPC on each request. Changing RPC creates a fresh metadata cache.

The [Docker terminal](docker/redis/README.md) runs its own password-protected Redis 8 service. It enables Kora account and blockhash caching for both new and existing profiles. Use a separate Docker data volume per operator. The following optional setup applies to native terminals.

For multiple terminals on the same host, start each with `KORA_REDIS_URL=redis://127.0.0.1:6379 npn` to share Kora's five-second price cache. Use a trusted Redis instance. The connection accepts loopback addresses, including a local tunnel to Redis on another server. Keep any credentials in the service environment. Prices are isolated by cluster and feed. An unavailable Redis at startup leaves the in-process cache active. If Redis stops later, quotes go to the price feed. Restart to retry a Redis connection that failed at startup. [Kora cache configuration](https://solana.com/developers/docs/tools/kora/operators/configuration)

## Personal Cloudflare relay

In Settings, choose **Cloudflare relay**, press **Set up relay**, and accept Cloudflare’s terms. Automatic setup creates a separate Cloudflare account for this Worker. NPN opens a private claim link. Sign in with your usual Cloudflare login to claim the new account and keep its public address. Over SSH, open the link shown in your terminal on your own computer. NPN checks the claim automatically and verifies that the public Worker serves this installation.

Open **Cloudflare relay** to continue an unfinished setup or manage a saved Worker. Removing a personal relay forgets it on this installation. If it was active, the operator switches to the NPN relay. The Worker stays in your Cloudflare account. Review **Mainnet listing** to publish a changed URL.

For a v2 Worker already deployed in your Cloudflare account, run `npn tunnel --manual` and enter its workers.dev address or private setup link. For a manually configured personal Worker, set `OWNER_NODE` to the public installation ID printed by the command.

Cloudflare gives you about an hour to claim the temporary account. Press **Esc** to finish later and reopen Cloudflare setup on the same machine before the deadline. After the claim, your public hostname stays attached to the Worker. You can also start this flow with `npn tunnel`. The standalone terminal handles setup directly. [Cloudflare’s claim deployment guide](https://developers.cloudflare.com/workers/platform/claim-deployments/)

## Install

Use the local executable built for your operating system and CPU. On macOS and Linux, put `npn` on your `PATH`. Windows uses `npn.exe`. The current release is distributed locally.

### Build from Source

Requires Rust stable (`1.80+`):

```sh
cargo build --release --locked -p npn-cli
./target/release/npn
```

---

## Quickstart ("Add SOL & Go")

```sh
npn
```

1. **Connect your RPC.** Enter your own Solana mainnet HTTPS endpoint at first launch. The terminal checks the genesis hash and saves the URL privately in the local config. Update it from Settings or run `npn rpc` while the operator is stopped. Confirmation uses the corresponding WebSocket endpoint and falls back to the same provider over HTTPS.
2. **Choose a wallet.** Connect an existing Solana wallet with Privy, generate a new Phantom/Solflare-compatible 12-word BIP-39 wallet (`m/44'/501'/0'/0'`), import an existing macOS operator key, or restore from 12 words, Base58, or an encrypted `.npn-wallet` backup.
3. **Add SOL.** Open **Wallet** to scan the QR code, or press `c` to copy the address. On a smaller terminal, **Fund/QR** opens the code when it fits. Send SOL to that address.
4. **Join Network.** Press `j` to review the rent and fee for your own listing. Confirm to create the NEIRO token account if needed and publish the listing on mainnet. After confirmation the operator serves requests through the hosting option you selected.

The terminal subscribes to the active wallet, its NEIRO token account, and its listing at confirmed commitment. It reads a starting balance after subscribing and catches up after reconnection. While the stream is healthy, account changes come directly from the WebSocket. If the provider drops the stream, the terminal reconnects and can refresh balances over HTTPS during the outage.

**Wallet balances** shows the SOL and NEIRO the wallet currently holds. **Confirmed NEIRO fees** adds the fees received on finalized operator payments recorded here. Deposits, withdrawals and swaps affect holdings. Wallet actions and listing changes use signature subscriptions for their receipts. The terminal reads finalized transaction details once they are available to measure the fee the operator actually received.

---

Overview shows earnings, SOL available and recent client activity. Activity shows successful fee quotes for identifiable transactions and signed payments, with their purpose when available. Configuration lookups and empty fee probes are excluded.

In **Wallet → Manage wallets → Privy connection**, enter your own Privy App ID, full-access App Secret and Solana Wallet ID. Add the authorization key if the wallet requires it. **Verify** signs an off-chain challenge. Check the displayed address, then choose **Use wallet** to activate the signer and restart. macOS Keychain, Windows Credential Manager or Linux Secret Service holds the credentials under the operator's OS account. On a shared computer, use a dedicated operator account. A dedicated Privy app limits what its full-access secret can reach.

The wallet needs permission for `signMessage` for relay and listing proofs, and `signTransaction` for full Solana transactions. NPN submits the signed transactions through the operator’s configured RPC. Kora validates sponsorship requests locally. Swaps and withdrawals keep their owner approval. After switching, fund and list the displayed address. Existing wallets and their balances stay at their own addresses. Choose **Wallet → Manage wallets → Privy connection → Forget Privy** to remove the locally saved credentials and return to the local wallet. Disconnecting does not revoke the secret at Privy or change an on-chain listing.

For a headless Unix service, mount a JSON credential from your secret manager with mode 0400 or 0600, readable by the service account. Use fields `app_id`, `app_secret`, `wallet_id` and optional `auth_key`. Set `NPN_PRIVY_CREDENTIALS_FILE` to the mounted path for both setup and service startup. With systemd, use a credential delivered by `LoadCredentialEncrypted=` and `Environment=NPN_PRIVY_CREDENTIALS_FILE=%d/privy.json`. Initialize the separate relay identity with `NPN_NODE_PASSPHRASE_FILE` on a headless host. Run `npn wallet privy --expect-address <SOLANA_ADDRESS>` once, then `npn start --daemon`. NPN saves the verified address and secret source. Rotate the managed secret and restart to load it. `npn wallet local` selects the local signer for a stopped service and keeps Privy available. On Windows, run setup and the service under the same account with access to Credential Manager.

### Google Cloud KMS

Choose **Wallet → Manage wallets → Google Cloud KMS**. Paste the full version path of an enabled `EC_SIGN_ED25519` signing key, or enter project, location, ring, key and version separately. A short `project/location/ring/key/version` path also works. Press **F2** for Google authentication help. Choose **Verify** to sign a fresh off-chain challenge without spending SOL. Confirm the Solana address before choosing **Use wallet**. NPN saves the key version and public address. Your operator connects directly to your own Google Cloud project. Google signs with your key. Use a local wallet for signing without a cloud provider. Solana Keychain verifies KMS signatures before using them.

On a computer use `gcloud auth application-default login` as the operator account. On a server use an attached identity or workload identity federation with [Application Default Credentials](https://cloud.google.com/docs/authentication/application-default-credentials). Grant only `cloudkms.cryptoKeyVersions.viewPublicKey` and `cloudkms.cryptoKeyVersions.useToSign` on this key. To configure an unattended server, pin the expected address with the following command.

```sh
npn wallet gcp --key-version projects/PROJECT/locations/LOCATION/keyRings/RING/cryptoKeys/KEY/cryptoKeyVersions/1 --expect-address SOLANA_ADDRESS
```


## Interactive TUI Shortcuts

Click the tabs, wallet actions, activity filters, settings, and confirmation buttons. Moving over a control highlights it. Terminals supporting OSC 22 also show a pointing hand. Over SSH, keyboard controls work even when the terminal does not forward mouse events.

| Key | Action |
|---|---|
| `1`–`4`, `Tab`, `←`, `→` | Switch between Overview, Activity, Wallet, and Settings |
| `j` on Overview or Wallet | Review the cost of joining or updating the mainnet listing |
| `r` | Refresh balances and listing status |
| `y` | Copy the public listing URL |
| `f` in Activity | Cycle through all activity, payments, and quotes |
| `↑`, `↓`, or mouse wheel in Activity | Scroll through activity |
| `d` on Overview or Wallet | Show the funding QR code and address |
| `c` | Copy the operator wallet address |
| `x` in Wallet | Review a SOL or NEIRO withdrawal |
| `w` in Wallet | Review a NEIRO-to-SOL swap |
| `m` in Wallet | Manage saved wallets and choose the operator signer |
| `v` in Wallet | Open recovery options |
| `s`, `b`, `i` in Wallet | Reveal the recovery phrase, export an encrypted backup, or verify recovery |
| `F6`, `F7` in Wallet | Copy the latest swap or withdrawal receipt link for Orb |
| `↑`, `↓`, `Enter` in Settings | Choose and edit a setting |
| `t` in Settings | Test the configured custom RPC |
| `u` | Check the bundled engine against upstream Kora |
| `?`, `Esc` | Open help or close a dialog |
| `q`, `Ctrl+C` | Quit |


---

## Headless Daemon Mode (Mac mini / VPS / Docker)

Run 24/7 without a TTY:

```sh
npn start --daemon
```

For headless price settings, use `npn prices npn` or `npn prices jupiter` while the operator is stopped. Use `npn prices test` to check the selected feed. The `npn prices key save`, `verify` and `delete` subcommands manage your Jupiter key. Input is masked. A service can read a new key from a private file specified by `NPN_JUPITER_API_KEY_FILE`.

For unattended setup, `NPN_RPC_URL_FILE` points to a file containing the private HTTPS provider URL. A portable wallet can read its passphrase from `NPN_WALLET_PASSPHRASE_FILE`. Its independent encrypted installation key uses `NPN_NODE_PASSPHRASE_FILE`. Restrict access to each file to the service account (mode 0600 on Unix). On a desktop, the installation key uses the OS keyring by default. Keep the installation data directory and its key to retain the same public URL across updates. A wallet recovery phrase restores the funds; the installation key authenticates the relay.

The daemon prints the operator address and public relay URL. Send `SIGINT` or `SIGTERM` to stop it.

Check current wallet & configuration status anytime:

```sh
npn status
npn update
```

---

## Wallet Backup & Restore

Open **Wallet → Manage wallets** (`m`) to see the active signer and your saved wallets. Create a local wallet with `n` or import one with `i`. Creating another wallet keeps the current operator running. Select a row, choose **Use wallet**, then **Confirm switch** to restart the operator with that address. The installation keeps its relay identity. Each wallet has its own funds, mainnet listing and receipts.

Select a local wallet and choose **Recovery and export**. **Show private key** reveals its Base58 Solana keypair after fresh OS owner approval and closes after one minute. **Export encrypted backup** writes a passphrase-protected file. You can export a saved local wallet while Privy continues signing. Privy holds the remote private key. Switching to a local wallet retains the Privy connection.

CLI equivalents are `npn wallet list`, `npn wallet create`, `npn wallet local <ADDRESS>` and `npn wallet use-privy`. A terminal launched with `--wallet-file` uses that specific encrypted file as its local wallet.

In the **Wallet** tab, press `s` to show a recovery phrase for one minute. For a wallet imported from a raw key, press `b` to export an encrypted backup. The terminal and CLI require fresh owner approval for recovery. macOS uses Touch ID or the Mac login password, Windows uses Windows Hello, and Linux desktops use polkit. Signing sponsored payments continues unattended. An encrypted wallet file also requires its existing passphrase to access recovery.

Open **Wallet** to fund the operator using its address or QR code. Choose **Withdraw** to send SOL or NEIRO to another Solana wallet. Review the recipient, amount, fee, any receiving-account rent, and remaining SOL before approving with your computer. Withdrawals keep a local receipt for checking the result after a disconnect.

In **Wallet**, select **Swap NEIRO → SOL** with the mouse or press `w`. Enter a NEIRO amount, review the minimum SOL output and fee, then approve with your device. The swap uses the same Raydium pool as the Seeker. The terminal saves the signature before submission so you can reopen the swap receipt after a disconnect.

Linux desktop wallet withdrawals, swaps and recovery require a local authentication agent and the packaged NPN polkit policy. For a source install, an administrator can enable it with the following command.

```sh
sudo install -m 0644 crates/npn-core/linux/app.neiropay.npn-operator.policy /usr/share/polkit-1/actions/
```

Operator wallets use standard BIP-39 12-word mnemonics derived at `m/44'/501'/0'/0'` (compatible with Phantom and Solflare) and are stored via your OS keyring (macOS Keychain, Windows Credential Manager, Linux Secret Service) by default. On a headless server, use `--wallet-file` to select an encrypted operator wallet file.

```sh
npn wallet show
npn wallet create
npn wallet backup ./operator.npn-wallet
npn wallet restore --file ./operator.npn-wallet
npn wallet restore --mnemonic
npn wallet restore --base58
npn wallet import-mac   # macOS: migrate existing NPN Kora Mac Keychain key
```

`.npn-wallet` backups are encrypted with **Argon2id + AES-256-GCM**. Keep backups and 12-word phrases offline and outside Git.

---

## Updating a local install

Open the standalone terminal with `npn` or `npn start`. It checks for a newer signed release once at startup, before it opens the wallet. It verifies the platform, Ed25519 signature, version and SHA-256, then replaces only the executable and restarts with the same arguments. A running operator stays on its current version. An unavailable or invalid download leaves the existing executable in place. Use `npn update` for a manual check.

Keep the same user account, data directory and keychain. Back up your wallet separately. Older versions require one manual upgrade to enable this feature. Set `NPN_AUTO_UPDATE=0` for externally managed installs. Docker uses its host launcher. Replace an entire macOS app bundle as a unit.

For a private release channel, set `NPN_UPDATE_DIR` to an absolute directory containing signed release files. This overrides GitHub for native updates. [Release signing and file names](packaging/native/README.md).

The dashboard also checks two sources for notices.

- **NPN app** — The dashboard watches the private local updates folder for new builds using filesystem notifications. It checks again at startup and on manual refresh. If a network filesystem cannot send events, press **u**. The notice persists while the build is available. The file watcher never runs an incoming executable.
- **Kora engine** — The terminal checks stable releases at startup and every 15 minutes while running. It sends a conditional request when GitHub provides an ETag. An upstream release needs to be built into NPN before you can use it.

To prepare a local build on the same host for a running operator, use the same OS account and NPN data directory. Supply the digest from the trusted build output. Staging checks the digest before running the binary with `--version` and only accepts a newer stable release.

```sh
npn update --stage --from /path/to/npn --sha256 <trusted-build-digest>
```

To install the newest staged build, quit the operator and run `npn update --install --sha256 <trusted-build-digest>`. To install directly from a file, run `npn update --from /path/to/npn --sha256 <trusted-build-digest>`. Use the intended installed copy of npn to run the command. Windows uses npn.exe. The updater verifies the bytes again, then replaces only that executable. Restart the operator to load it. Treat the checksum as a trust decision. A checksum delivered by an untrusted source with its binary does not prove authenticity.

## Release Targets

Tagged releases (`v*`) automatically build and publish verified binaries via `.github/workflows/release.yml`:

- `aarch64-apple-darwin` (Apple Silicon macOS)
- `x86_64-apple-darwin` (Intel macOS)
- `x86_64-unknown-linux-gnu` (Linux x86_64)
- `aarch64-unknown-linux-gnu` (Linux ARM64)
- `x86_64-pc-windows-msvc` (Windows x86_64)
- `SHA256SUMS.txt`
