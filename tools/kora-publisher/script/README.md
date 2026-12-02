# Node.js operator listing script

Publish your Kora operator's URL and signed fee terms onchain once. No 24-hour renewal daemon is required—clients verify live availability, SOL capacity and fee terms directly against stock Kora and Solana RPC.

**[Agent operator setup](../../../AGENTS.md)** · **[Installation details](../../../docs/OPERATOR-SETUP.md)**

## Commands

Run `node runner.ts COMMAND` with the relevant options:

| Command | What it does |
|---|---|
| `protect --operator PUBLIC_KEY --config /PRIVATE/kora.toml` | Adds the derived listing to the existing deny list, with a backup. Does not restart Kora or sign. |
| `address --operator PUBLIC_KEY` | Prints the derived listing address without changing anything. |
| `publish` | Creates or updates the persistent signed `v6` listing once after verifying live Kora `getConfig` + `getPayerSigner`. |
| `check` | Checks live config and chain state without loading a signer or submitting. |
| `discover` | Scans and verifies onchain listings offline through your RPC (`getGenesisHash` + `getProgramAccounts`). |
| `close` | Closes the listing and returns its rent to the operator. |

`publish` (`renew` is kept as a one-shot alias) takes the operator, URL, config, signer-config and state-directory options shown in the setup guide. `check` needs operator, URL, config and the same state directory, but no signer configuration or credentials. It takes the local lock and can reconcile/archive a previously finalized receipt; it does not sign or write to the chain.

`close` needs operator, signer config and the same state directory; it can work while Kora is offline. `--signer-name` selects a local entry, not the endpoint's pool response; see [signer compatibility](../../../docs/SIGNING.md#listing-runner-compatibility). Use `SOLANA_RPC_URL` for chain RPC and the existing private Kora signer environment for signing commands.

## Essential operating rules

- Restart every Kora instance after `protect`. The runner checks the deny entry in the file and responding service before publishing; it cannot restart or inspect every deployment for you.
- Keep one worker per signer and preserve its private state directory. Unknown transaction outcomes block another signature; do not delete state to bypass them.
- `--watch` needs a service manager to survive reboot. See [operations and recovery](../../../docs/RENEWAL.md).

The runner signs through Solana Keychain, limits transaction fees and account rent, and saves each transaction before sending it so interrupted submissions can be recovered. See the [security review and tested limits](../SECURITY-REVIEW.md).

## Development checks

```sh
npm run typecheck
npm test
npm audit --registry=https://registry.npmjs.org
```

`surfpool.mjs` is the optional local-chain integration test. It uses an ephemeral signer, rejects non-loopback RPCs, and requires `EVIDENCE_DIR`. It tests a dropped send through blockhash expiry and automatic recovery, then creation, renewal, listing expiry and rent recovery without loading production keys. Start a fresh Surfpool instance for this test: time travel in a reused instance can make its block height and blockhash lifetime disagree; the runner correctly refuses conflicting expiry evidence.
