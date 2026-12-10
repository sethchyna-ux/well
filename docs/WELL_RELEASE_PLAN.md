# Well release plan

This plan addresses every open item identified in
[`WELL_STATUS_SUMMARY.md`](WELL_STATUS_SUMMARY.md) and the implementation audit.
The release candidate should not be called public-release ready until the final
gate is complete.

## Gate 0 — establish the evidence board

Create one checklist for each item with an owner, test or manual procedure,
artifact location, and pass/fail result. Record the supported scope separately
from deferred scope. Use the existing implementation audit as the baseline and
refresh it after each gate.

Exit criteria:

- Every open item below has a named acceptance test or an explicit scope decision.
- Automated, manual, and hardware-dependent evidence are clearly distinguished.
- No documentation claims exceed the available evidence.

## Gate 1 — close deterministic product defects

### GUI qualification and shortcuts

1. Add GPUI integration coverage for AgentOS-panel navigation, shortcut
   remapping, modal focus restoration, and responsive layout breakpoints.
2. Reproduce and fix fixed shortcut alias collisions and stale command-palette
   catalog hints. Verify empty bindings, equivalent modifier spellings, and
   runtime re-registration.
3. Run a manual macOS matrix covering a fresh profile, existing profile, narrow
   and wide windows, keyboard-only navigation, mouse navigation, panel open/
   close, and terminal focus recovery.
4. Retain screenshots or short recordings for the flows that cannot be proven
   by headless tests.

Exit criteria: all listed flows pass on a clean macOS user profile, and the
automated tests remain stable across two consecutive runs.

### Kitty graphics and rendering

1. Specify the supported subset: fragmented escape sequences, continuation
   chunks, bounded incomplete transfers, deletion, placement, scrolling, and
   ACK behavior.
2. Add parser and state-machine tests for every item, including malformed,
   oversized, and interrupted transfers.
3. Add a GPUI runtime fixture that verifies placement and scroll behavior in
   normal and alternate screens.
4. Exercise at least one supported Metal GPU configuration and document any
   unsupported hardware or protocol semantics.

Exit criteria: the supported Kitty subset is documented, regression-tested, and
does not claim full protocol parity without evidence.

### Provider-backed AI and image generation

1. Define cancellation, timeout, retry, unavailable-credential, and provider
   error behavior for command translation and image generation.
2. Add deterministic fake-provider tests for cancellation and artifact cleanup;
   ensure test mocks cannot appear as provider-created output in release builds.
3. Run a credentialed live-provider smoke test outside CI, recording provider,
   model, prompt metadata, latency, cancellation, and failure behavior without
   storing secrets.
4. Verify artifact selection, regeneration, reveal/open/copy, and scoped delete
   across restart and cache migration scenarios.

Exit criteria: live-provider coverage is either passed and documented or the
feature remains explicitly opt-in and excluded from the release guarantee.

## Gate 2 — establish frontend and subsystem boundaries

### Legacy frontend parity

1. Inventory user-visible behavior in the legacy renderer and classify each item
   as migrated, intentionally changed, or out of scope.
2. Add parity tests for terminal lifecycle, colors, Unicode, alternate screen,
   resize, images, tabs, panes, and settings where behavior is intended to be
   shared.
3. Migrate only the behavior that belongs in the GPUI production spine.
4. Keep the legacy renderer until the parity checklist and rollback path are
   complete; then deprecate it in a separate change.

### Explicit experimental-scope decisions

For Astraea prompt replacement, remote GPU orchestration, automatic GPUI plugin
activation, and mobile/web/cloud/FFI surfaces, choose one of:

- implement and qualify it with a dedicated acceptance test;
- mark it deferred with an owner and a follow-up milestone; or
- remove or hide it from production-facing UI and documentation.

Exit criteria: no experimental surface is presented as a supported production
capability, and deferred work has a documented trigger for resumption.

## Gate 3 — qualify AgentOS hardware and network paths

Run this work in an isolated lab network and keep it separate from ordinary
desktop release qualification.

1. Exercise physical DHCP/ProxyDHCP behavior with the supported firmware and
   record address discovery, retries, timeouts, artifact delivery, and failure
   recovery.
2. Validate HTTP and TFTP delivery on the supported physical NIC/firmware
   combinations, including missing artifacts and checksum failures.
3. Define an ARM64 plan: implement and test it, or explicitly set x86_64 as the
   supported release architecture and remove ambiguous claims.
4. Add Secure Boot signing and verification if Secure Boot is in scope; otherwise
   document it as unsupported.
5. Add hardware-attestation evidence if it is in scope; otherwise state clearly
   that software hash checking is not hardware attestation.

Exit criteria: the support matrix identifies tested hardware, firmware,
architecture, network mode, and security mode. Unsupported combinations fail
closed and are documented.

## Gate 4 — release trust and clean-machine qualification

1. Obtain and protect a Developer ID Application identity and a notarization
   profile; keep credentials out of the repository and logs.
2. Run the release preflight, locked build, bundle verification, archive and
   checksum generation.
3. Submit the app for notarization, staple the ticket, and verify Gatekeeper
   acceptance on a clean macOS machine.
4. Re-run privacy-redacted diagnostics, clean-home startup, shell smoke tests,
   and the packaged GUI matrix against the stapled artifact.
5. Publish the release manifest with versions, checksums, supported scope,
   known limitations, and reproducibility details.

Exit criteria: the exact artifact intended for users is Developer ID signed,
notarized, stapled, Gatekeeper-accepted, and passes the clean-state checklist.

## Recommended order and ownership

1. Maintainer: evidence board and scope decisions.
2. GPUI owner: GUI qualification and shortcut fixes.
3. Shell/render owner: Kitty protocol and legacy parity.
4. AI owner: provider cancellation and live-provider qualification.
5. Boot/network owner: physical lab, ARM64, Secure Boot, and attestation gates.
6. Release owner: signing, notarization, clean-machine qualification, and
   publication.

Gates 1 and 2 can proceed in parallel. Gate 3 needs a stable packaged build.
Gate 4 is last because it validates the final artifact and supported-scope
claims.

## Definition of done

Well is ready to call publicly release-ready only when:

- all in-scope automated tests pass;
- GUI, Kitty, provider, and legacy-parity acceptance evidence is recorded;
- hardware/network/security support boundaries are tested or explicitly
  excluded;
- the final artifact is notarized and Gatekeeper-accepted; and
- README, roadmap, audit, release qualification, and this plan agree.
