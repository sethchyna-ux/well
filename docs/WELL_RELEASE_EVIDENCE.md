# Well release evidence board

This board tracks the release gates from [WELL_RELEASE_PLAN.md](WELL_RELEASE_PLAN.md).
It is intentionally conservative: a documentation claim is not evidence of a
passing qualification.

| Area | Current evidence | State | Next evidence |
|---|---|---|---|
| Core workspace | Audit records 233 passed, 0 failed, 2 ignored; targeted GPUI binary check now passes after the SSH `russh` API fix | Baseline passed | Refresh after code changes |
| PTY/shell compatibility | Shell-startup and interactive-program smoke scripts passed | Baseline passed | Repeat on release candidate |
| GPUI GUI flows | Screenshots and startup smoke passed; explicit per-row Edit/Clear controls now exist, but AgentOS panel and responsive layout remain unqualified | Partial | Automated interaction matrix plus manual clean-profile run |
| Shortcut catalog | Persisted bindings now drive startup and live re-registration; invalid/empty bindings are ignored safely; 10 action tests pass | Partial | Manual remap/reset/keyboard dispatch run and remaining static-hint review |
| Kitty graphics | Bounded parser/interceptor regressions exist; full placement, scrolling, ACK, and hardware-GPU qualification remain open | Partial | Protocol matrix and Metal runtime evidence |
| AI/image providers | Offline safety and local artifact lifecycle are covered; live provider cancellation and credentialed coverage are not | Partial | Fake-provider cancellation tests and credentialed smoke record |
| Legacy renderer parity | Legacy frontend retained deliberately pending parity verification | Open | Behavior inventory and parity test matrix |
| AgentOS x86_64 | EFI loader, ESP export, QEMU/disk boot, and real HTTP/TFTP transfer checks passed | Baseline passed | Release-candidate rerun |
| Physical netboot | Physical DHCP/ProxyDHCP and router behavior are not qualified | Open | Isolated lab test with firmware/NIC matrix |
| ARM64 | Not qualified | Open / scope decision | Implement and test, or explicitly exclude |
| Secure Boot | Not qualified | Open / scope decision | Signing/verification run, or explicit exclusion |
| Hardware attestation | Not qualified; hash checking is not attestation | Open / scope decision | Hardware-backed evidence, or explicit exclusion |
| Public release trust | Ad-hoc signed app passed local verification; notarized public release is not complete | Open | Developer ID, notarization, stapling, Gatekeeper, clean machine |

## Scope decisions still required

- Astraea prompt replacement remains deferred.
- Remote GPU orchestration is not implemented.
- Automatic GPUI plugin activation remains experimental.
- Mobile, web, cloud/Kubernetes, FFI, and remote-execution surfaces are outside
  the current production path.

Each item must either receive a dedicated implementation/qualification task or
be explicitly excluded from the supported release scope before Gate 4.
