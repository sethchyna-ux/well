# Copilot instructions for Well

## Repository orientation

- Read `AGENTS.md` first for the repository's current production spine and working rules.
- The primary Rust workspace is the native macOS `well-gpui` application. `crates/well-gpui` is the production entry point; `src/` is the older winit/wgpu/egui frontend retained for compatibility and not the packaged app.
- `crates/well-shell` owns the real PTY lifecycle and terminal query behavior; `PtySession` is the source of truth for interactive terminal state.
- `crates/well-render` owns terminal parsing/adaptation and Kitty graphics support. GPUI rendering is in `crates/well-gpui`; terminal parsing and GPU behavior must be kept distinct.
- `crates/well-config` owns versioned settings, profiles, local state, and persisted shortcuts. `crates/well-editor` owns Mneme primitives.
- `crates/well-ipc` and `crates/well-server` own local typed-block/Hermes IPC and headless/server primitives.
- `crates/well-llm` and GPUI integration own opt-in Pythia AI and image features. Do not make provider calls or credential persistence implicit.
- AgentOS is an independent x86_64 track: `boot/agentos` owns the loader, AgentOS owns the kernel/protocol, and `crates/well-boot` is a separate Cargo workspace because it pins a PXE dependency.
- Experimental mobile, web, remote GPU, and Kubernetes surfaces are not the primary desktop target unless the task explicitly names them.

## Build and test commands

Run workspace commands from the repository root.

```bash
cargo fmt --all -- --check
cargo check --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

For a normal development build/run:

```bash
cargo build -p well-gpui --locked
cargo run -p well-gpui --locked
```

Run one library unit test by name:

```bash
cargo test -p well-gpui test_terminal_settings_initializes_with_opendyslexic --locked -- --nocapture
cargo test -p well-shell test_name --locked -- --nocapture
```

Run one integration test target:

```bash
cargo test -p well-shell --test shell_startup --locked -- --ignored --nocapture --test-threads=1
cargo test -p well-shell --test interactive_programs --locked -- --ignored --nocapture --test-threads=1
```

Terminal PTY smoke checks:

```bash
./scripts/smoke-shell-startup.sh
./scripts/smoke-interactive-programs.sh
```

The interactive smoke scripts require host tools such as Vim, Less, SSH, tmux, and top. They are intentionally opt-in and macOS-oriented.

The AgentOS/PXE companion has its own excluded workspace:

```bash
cargo fmt --manifest-path crates/well-boot/Cargo.toml -- --check
cargo check --manifest-path crates/well-boot/Cargo.toml --locked
cargo clippy --manifest-path crates/well-boot/Cargo.toml --all-targets --locked -- -D warnings
cargo test --manifest-path crates/well-boot/Cargo.toml --locked
```

Run a named test in the companion, for example:

```bash
cargo test --manifest-path crates/well-boot/Cargo.toml --locked netboot::tests::test_http_byte_range_resolution -- --exact
```

AgentOS/QEMU transfer checks:

```bash
ruby scripts/verify-agentos-boot.rb target/debug/well-boot target/agentos-artifacts
ruby scripts/verify-agentos-services.rb target/debug/well-boot target/agentos-artifacts
```

## macOS packaging and release

```bash
./package-app.sh
./package-app.sh --archive
./package-app.sh --archive --cask
./scripts/preflight-macos-release.sh
./scripts/verify-release-candidate.sh dist/Well.app
./scripts/smoke-gui-launch.sh dist/Well.app
```

Do not install into `/Applications` unless `--install` is explicitly requested. Final notarization requires the signing and notary environment documented in `docs/RELEASE_SIGNING.md`.

## Repository conventions

- Preserve existing worktree changes and staged state. Use focused diffs instead of broad resets or rewrites.
- `Cargo.lock` and build reproducibility matter; use `--locked` for verification and do not introduce generated/native/build output into source commits.
- The `well-gpui` binary is deliberately excluded from unit-test compilation in its manifest; add headless logic and tests to `crates/well-gpui/src/lib.rs` modules rather than relying on tests in `src/main.rs`.
- GPUI modal dismissal must restore terminal focus. Shortcut bindings must use the runtime action catalog rather than adding stale or hard-coded aliases.
- Terminal behavior is grounded in `PtySession` plus `vt100` state. Avoid synthetic terminal output or placeholder implementations in production paths.
- Keep Kitty graphics handling bounded and preserve terminal/alternate-screen coordinate semantics.
- The AgentOS companion is artifact-only: serve named boot artifacts and status, and verify hashes before startup. The pinned PXE dependency revision in `crates/well-boot/Cargo.toml` is intentional; do not update it opportunistically.
- Physical PXE/DHCP, ARM64, Secure Boot, and hardware attestation are not considered qualified merely because unit or loopback checks pass.
- AI/image features are opt-in. Use existing credential and local-artifact lifecycle paths; do not log or persist credentials in plaintext.
- SSH host state and keys must use the existing local persistence and authentication abstractions. Do not present process creation as proof of a working listener or remote connection.
- Keep release and runtime paths truthful. Do not describe partial GUI qualification, experimental remoting, or loopback protocol tests as physical-hardware validation.

## Useful verification and reference docs

- `README.md`: current build/run and release entry points.
- `ARCHITECTURE.md`: subsystem boundaries and production/evolution state.
- `ROADMAP.md`: remaining work and future scope.
- `docs/TERMINAL_COMPATIBILITY.md`: PTY and interactive-program smoke coverage.
- `docs/RELEASE_QUALIFICATION.md`: packaged-app and macOS release gates.
- `docs/RELEASE_SIGNING.md`: signing, notarization, and Homebrew/Cask flow.
- `docs/RUNTIME_LOCATIONS.md`: state, logs, generated assets, and package paths.
- `docs/AI_SAFETY.md`: provider data flow and command/image safety expectations.
- `PROJECT_MEMORY.md`: append-only repository and session history; update it for substantial work or task shifts.
