# Well status summary

Updated 2026-12-10 from the repository documentation and the implementation
audit dated 2026-11-14.

## Overall status

Well is an experimental Rust terminal workspace whose active production path is
the native macOS GPUI application. The core desktop terminal is in a strong
stabilization state: it has real PTY sessions, `vt100` parsing, tabs and split
panes, GPUI rendering, configuration persistence, IPC, safety controls, and
repeatable packaging and diagnostics.

This should be described as an engineering baseline rather than a public-release
certification. The packaged app is ad-hoc signed, not notarized, and several
interactive and hardware-dependent qualification gates remain open.

## Completed or verified

- Repository/build hygiene, locked builds, formatting, strict Clippy, and
  workspace regression coverage are in place.
- The desktop terminal core supports PTY lifecycle management, terminal query
  handling, shell startup, interactive-program smoke coverage, tabs, split panes,
  and Mneme editor integration.
- GPUI rendering covers terminal cells, themes, Unicode handling, bounded Kitty
  image overlays, and GPU failure policies. The legacy renderer remains for
  parity work.
- Versioned configuration, profiles, operator preferences, atomic persistence,
  and safe fallback behavior are implemented.
- Local Hermes IPC uses an authenticated/private endpoint and framed messages;
  unsupported commands return explicit errors.
- AI features are opt-in. Command execution is revalidated immediately before
  running, credentials use environment variables or OS-backed storage, and
  generated image artifacts have local history and scoped deletion controls.
- The AgentOS integration has a canonical x86_64 EFI loader, deterministic ESP
  export, QEMU/disk boot coverage, and real HTTP/TFTP transfer verification.
- The latest audit records 233 workspace tests passing, zero failures, and two
  ignored tests. Formatting, locked checks, strict all-target Clippy, shell
  smoke tests, package signature verification, clean-state diagnostics, and
  clean-home GUI startup also passed.

## Remaining work and limits

- Complete interactive GUI qualification for the AgentOS panel, shortcut
  remapping, and responsive layouts; visual runtime confirmation is still
  incomplete in places.
- Resolve remaining shortcut alias/catalog-hint issues.
- Deepen Kitty placement, scrolling, and ACK behavior qualification and finish
  legacy frontend parity before retiring the old renderer.
- Add provider-backed cancellation and live-provider qualification; image
  generation remains opt-in.
- Qualify physical DHCP/ProxyDHCP and other real hardware paths. ARM64, Secure
  Boot signing, hardware attestation, and physical network compatibility are not
  yet evidenced.
- Astraea shell-prompt replacement is deferred, remote GPU orchestration is not
  implemented, and automatic GPUI plugin activation remains experimental.
- Mobile, web, cloud/Kubernetes, FFI, and remote-execution surfaces are outside
  the current production path.

## Release recommendation

Treat Well as suitable for continued native macOS development and controlled
dogfooding. Before calling it publicly release-ready, complete the open GUI and
protocol qualification, obtain Developer ID/notarization evidence, and either
qualify or explicitly exclude the hardware/network gates from the supported
release scope.

## Sources

- [README](../README.md) — current production spine and verification commands.
- [Roadmap](../ROADMAP.md) — phase status and deferred capabilities.
- [Implementation audit](IMPLEMENTATION_AUDIT.md) — source/runtime findings and
  dated verification evidence.
- [Release qualification](RELEASE_QUALIFICATION.md) — packaged-app checks.
- [Release signing](RELEASE_SIGNING.md) — signing and notarization requirements.
