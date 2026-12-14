NPN Kora · Docker

1. Open Docker Desktop on Mac or Windows. On Windows, enable WSL integration.
   On Linux use Docker Engine with the Buildx plugin. For a remote server,
   run these steps on the server in an interactive SSH terminal.

2. Extract the entire ZIP. Open the extracted folder in Terminal and run

   sh Start.command

   On Mac you can also open Start.command directly if macOS permits it.
   Use the package matching Docker's processor. Apple silicon uses arm64.
   Most Intel and AMD computers use amd64.

3. The first launch needs internet access to install Debian and Redis through
   Docker. Your operator is already compiled. Have your provider's private
   HTTPS Solana mainnet RPC URL ready. Enter it only in the operator prompt.
   Back up your wallet before funding it. Keep your wallet passphrase and
   installation passphrase separately. Neither can be reset for you.

Press q to quit. The GitHub installer checks for updates when you reopen
~/npn-kora. For a manual ZIP, open the new package on the same Docker engine.
Keep the npn-operator-home volume.
It holds your settings and encrypted wallet. Deleting it, resetting Docker
or pruning volumes can lose your wallet. Native installs use different storage.

Only use a trusted Docker host. Administrators can access running containers.
Docker cannot present desktop authentication for every withdrawal or recovery
flow. Verify your recovery plan before funding. Use a dedicated operator
wallet and review your signing limits before you join the network.

Before running a new package compare its ZIP checksum against a trusted source.
Built-in file checks detect damaged files. They cannot authenticate the ZIP.
See DOCKER-NOTICES.txt and third-party/ for sources and notices.

Language
Open Settings > Language to follow this computer’s terminal language or
choose English, Español, Français, 简体中文, 繁體中文, 日本語, Italiano, हिन्दी, Português (Brasil), Deutsch or 한국어. Press Enter to save or Esc to cancel.
On a server, System follows the SSH session locale at container startup.


If the launcher reports missing or changed storage, stop and check the Docker
engine and login you originally used. The file ~/.npn-kora/wallet-volume-v1
identifies your Docker volume. It contains no keys and cannot restore funds.
Only choose a fresh setup if you intend to start with empty storage.
