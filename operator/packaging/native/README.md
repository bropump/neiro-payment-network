# Native release signing

Only the publisher signs releases. End users need no signing credentials.
The standalone executable pins the Ed25519 public key in `publisher.pub`.
The corresponding signing key stays in the publishing Mac’s login Keychain
under **NPN Native Release Signing v1**. It is separate from wallet keys and
Android app signing. Keep the original publishing Mac available. Loss of
this key requires a manually verified upgrade to trust a replacement.

For a release, verify the OS, processor, version and build provenance of
each final executable before signing. Keep the publisher binary private.
Build the tool with `swiftc publisher.swift -o publisher` in this directory.
The existing publisher can sign with the installed helper. A rebuilt helper
may require Keychain approval. The init command is for first provisioning
only. Never overwrite the pinned public key during a routine release.

For example, to sign an already reviewed Apple Silicon release, run from
the workspace root

```sh
packaging/native/publisher 0.10.5 aarch64-apple-darwin target/release/npn /path/to/private-channel
```

The helper signs the version, exact Rust target and digest of the final
executable. Use the same version as the binary. Copy the versioned .bin
first and the corresponding .json last. A local operator can point
`NPN_UPDATE_DIR` at this directory or receive the two files in its private
data directory under `updates`. A target manifest there overrides GitHub.
Remove the local manifest to resume GitHub checks. Only signed releases
are eligible for automatic installation. Files staged with a manual digest
continue to require explicit installation.

When public native distribution is enabled, attach both files to the
matching stable vVERSION release in bropump/npn-operator for each supported
target. The ordinary CI archives alone are insufficient for automatic
updates. Publish the release after uploading the assets. The private key
never goes into a repository, package or CI job.
