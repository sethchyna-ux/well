# LAN peer sharing

Well's SSH host can expose a deliberately narrow file-transfer subsystem to
authenticated SSH clients. Transfers and tunnels are encrypted by OpenSSH.
Discovery never implies trust: a candidate must be explicitly paired by
comparing its live host-key fingerprint with a value verified out of band.
Paired records are stored in the versioned, owner-only
`trusted-peers.toml` settings file beside Well's settings. Private-key material
is never copied into that file; only the identity-file path is stored.

## Enable a share

1. On the receiving computer, set `WELL_SSH_SHARE_ROOT` to an existing
   directory before launching Well. The SSH host validates and canonicalizes
   it when starting. Leaving the variable unset disables file transfer. When
   set, the host is transfer-only: PTY, shell and exec requests are rejected.
2. To advertise an untrusted discovery candidate, also set
   `WELL_LAN_PEER_DISCOVERY=1` before launch. The responder listens for IPv4
   multicast discovery on UDP port `49273` only while the SSH host is running
   and answers LAN requesters with a display name and SSH port. It never
   authenticates, pairs, or accepts a connection by discovery. The optional
   `WELL_PEER_NAME` is reduced to a short ASCII label. With discovery enabled,
   bind the SSH host to a specific private/link-local IPv4 address (not loopback
   or a wildcard address); startup rejects other bind addresses.
3. In SSH Console → Server Hosting, authorize only the sending computer's SSH
   public key and choose the narrowest suitable bind address/port. The default
   bind is loopback. Well does not open firewall rules or create listeners
   beyond the SSH host the user explicitly starts. When a share root is
   enabled, Well rejects public and wildcard bind addresses.
4. On the connecting computer, use SSH Console → LAN Peer Discovery to scan.
   Candidates are untrusted. Select a candidate or enter its address, then
   provide the SSH user, private-key path, and SHA-256 host-key fingerprint
   obtained and verified out of band. Click **Verify fingerprint & trust this
   peer**. Well queries the live key, compares the fingerprint, and stores the
   matching key in an app-managed per-peer `known_hosts` file. No connection
   is authorized before this explicit step.
   The receiver can display its fingerprint with
   `ssh-keygen -lf "$HOME/.local/state/well/ssh-host/host_ed25519.pub" -E sha256`.
5. Create any required subdirectories inside the share root beforehand.
   Uploads create one new file and never overwrite an existing destination.

## Send or receive one file

In SSH Console → LAN Peer Discovery, choose a local source/destination with the
macOS file dialog or enter its path, then enter a remote relative path inside
the peer's configured share. Select **Send selected file** or **Receive
selected file** on a trusted peer. The view reports byte-level progress and
surfaces completion or errors. A local path must be selected separately for
each operation; the remote share cannot be browsed.

The CLI operations remain available:

```text
Well --peer-send 192.168.1.20 2222 alice "$HOME/.ssh/id_ed25519" "$HOME/.ssh/known_hosts" ./report.txt uploads/report.txt
Well --peer-receive 192.168.1.20 2222 alice "$HOME/.ssh/id_ed25519" "$HOME/.ssh/known_hosts" uploads/report.txt ./received-report.txt
```

The peer must be a literal private, loopback, or link-local IPv4 address, or a
private/unique-local IPv6 address (scoped IPv6 link-local is not supported).
Each operation selects one relative path; absolute paths, `.`/`..`, control/space
characters, symlinks, non-regular files, and files over 32 MiB are rejected.
Receive creates a new local file with owner-only permissions and will not
replace an existing destination. The receiving host must have enabled the
share root; no directory listing or whole-filesystem share is provided.

The same trusted-peer card exposes **Start loopback tunnel**, **Refresh tunnel
process status**, and **Stop tunnel**. A tunnel maps one user-entered peer port
to one local port bound only to `127.0.0.1`; it cannot expose a listener on the
LAN. Tunnels are never started automatically, auto-reconnected, or persisted
across app restarts.

## Current boundaries

The native path picker is macOS-only; other platforms can enter local paths
directly. The receiving share's subdirectories must be known to the user
(directory listing is not provided). A trusted peer still needs the receiving
host to opt into `WELL_SSH_SHARE_ROOT` and authorize the caller's key in
`authorized_keys`. No relay, public-cloud service, automatic reconnection,
arbitrary listener exposure, or whole-filesystem sharing is implemented.
