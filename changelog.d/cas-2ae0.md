### Added — QA

- **Headless Android walks** — Was: each Android QA pass rebuilt its own boot
  script and drove raw `adb`, and workers took turns on one emulator. Now:
  `cas qa android` leases read-only headless emulators on separate ports,
  restores warm snapshots, reads screens as a short numbered index, and turns a
  YAML recipe into an evidence bundle that `cas qa ledger check` accepts.
- **Android release check** — Was: nothing caught a test-only flag on its way to
  release. Now: `cas qa android check-release` refuses debuggable builds,
  cleartext rules and screenshot or biometric bypasses in a project or APK.
