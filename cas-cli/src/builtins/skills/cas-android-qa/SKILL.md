---
name: cas-android-qa
description: Use when walking an Android app on a headless emulator, capturing its QA evidence, or checking that no test-only flags reach an Android release.
metadata:
  managed_by: cas
---

# Android QA walks

`cas qa android` leases a headless emulator, drives it through a compact numbered index and
writes the evidence bundle. Use it instead of raw `adb`, `uiautomator dump` or a boot script.
It needs an Android SDK (`ANDROID_HOME`) and an existing AVD; `cas qa android list` names both
the AVDs and the live leases. Evidence rules stay in [cas-qa-craft](../cas-qa-craft/SKILL.md).

## Lease

```bash
cas qa android lease --avd <avd> --snapshot <name> --task <task-id>   # prints emulator-<port>
cas qa android release emulator-5554
```

- Each lease has its own port, so several workers can share one AVD. Never drive a serial you
  did not lease.
- Pass `--task`: the emulator is reaped when that task parks, closes or is cancelled. Still
  release it yourself when the walk ends.
- Without `--snapshot` the emulator cold boots, which takes far longer. Make a warm snapshot once
  per app state, such as installed and signed in with a QA identity:

```bash
cas qa android lease --avd <avd> --writable      # alone on its AVD, and changes it
adb -s emulator-5554 install app-debug.apk
cas qa android snapshot-save emulator-5554 signed-in
cas qa android release emulator-5554
```

`snapshot-load <serial> <name>` returns a lease to that state between walks. Leases are read-only
unless `--writable`, so what a walk does to the device is discarded. Install the build under test
on every lease whose snapshot holds an older one.

## Explore

```bash
cas qa android index emulator-5554            # 3 button "Sign in" #sign_in
cas qa android act emulator-5554 tap 3        # prints only what changed: + ~ -
cas qa android act emulator-5554 type Email qa@example.test
cas qa android act emulator-5554 swipe up     # also: open <package>, key BACK
cas qa android capture emulator-5554 out.png
```

- Numbers hold across `act` calls and restart at each `index`. A label or id works in their place.
- Every command waits for the frame to stop moving, so add no `sleep`. A heading that says
  `streaming` means the screen never stopped; its index is still current.
- `all black` means the window probably sets `FLAG_SECURE`. Capture it from a debug build that
  leaves the flag off, never by editing release code.

## Walk

Commit the route as a recipe once it works by hand:

```yaml
name: Sign in and reach the inbox
package: com.example.app
build: 1.4.0-debug (abc1234)
steps:
  - open: com.example.app
  - tap: Sign in
  - type: {into: Email, text: qa@example.test}
  - key: ENTER
  - expect: Inbox
```

`cas qa android walk emulator-5554 recipe.yaml --out <task artifacts>/walk` writes `LEDGER.md`,
`timeline.json`, `screenshots/`, `ui/` (the numbered index at each step), `logcat-crash.txt`
and `logcat-main.txt`. Steps wait for their element. A missing element or a crash of `package`
fails the walk and keeps the bundle.

- Each `expect` becomes one ledger row, so expect the outcome the user cares about, not the tap.
- Look at the screenshots before you cite a PASS. A label on screen does not prove the layout.
- The ledger belongs to the lease's `--task`; pass `--task` to `walk` to name another.
- Run `cas qa ledger check <out>/LEDGER.md --task <task-id>`. It refuses a FAIL row until you file the defect and
  put its task id in the last column.
- Text typed by a recipe is left out of the bundle, but a field that shows it is still captured.
  Use QA identities only.

## Keep test hooks out of release

Put loopback cleartext rules, `FLAG_SECURE` opt-outs and biometric stand-ins in `src/debug/`, or
in the `debug` build type. In shared code, guard them with `if (BuildConfig.DEBUG)`. Do not patch
app sources in scratch.

```bash
cas qa android check-release android/
cas qa android check-release app-release.apk
```

Run both before you hand in Android work. The project check reads sources, manifests and Gradle
blocks; the APK check reads the merged manifest and network security config, including what a
library added. It cannot see bypass code inside an APK.
