# NPN Kora for Apple Silicon

Unzip the local build, drag **NPN Kora** to Applications and double-click it.
The app launches the bundled operator in macOS Terminal. It uses the same
operator profile and Keychain as the native command. Quit any other running
operator for that profile first. On first run, press Return at the empty RPC
prompt to cancel. No shell configuration or command installation is needed.

Quit the operator and replace the entire app to update it. Replacing the binary
inside the app invalidates the app signature. Removing the app leaves the
operator profile in place. Local builds use an ad hoc signature and lack Apple
notarization. Gatekeeper can block downloaded copies.

## Build and verify locally

Use an Apple Silicon Mac with Python 3 and the Xcode command line tools.
Start with a trusted local release directory containing the operator tarball
and its SHA256SUMS.txt. The adjacent checksum catches accidental corruption.
Verify the origin separately before running any build.

```sh
python3 package.py /path/to/NPN-Mac-0.10.3 0.10.3 NPN-Kora-Mac-0.10.3.zip
python3 -B smoke.py /path/to/NPN-Mac-0.10.3 NPN-Kora-Mac-0.10.3.zip
```

The build preserves the signed operator executable byte for byte. It compiles
only a C launcher and packages the same coin artwork used by the Android app.
The smoke check verifies the extracted app and runs its launcher in a fresh
pseudo-terminal with isolated HOME, config and data directories. It submits
a blank URL before wallet creation. Finder opens a separate Terminal window
and is outside this automated check.
