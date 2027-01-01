# Contributing to CAS

Thank you for your interest in CAS.

## Contribution Model

This is the `Richards-LLC/cassy` development repository. Contributions are accepted on a **case-by-case** basis.

- **Small, high-signal fixes** (bug fixes with clean diffs, warning hygiene, regression repros) are welcome. Send a PR.
- **Larger changes** (new features, refactors, public API changes) — please open an issue first so we can talk about scope before you spend time on a diff.
- **No process** beyond that. We trust contributors to be honest about what they're sending.

## How to Participate

### Report Bugs

Open an [issue](https://github.com/Richards-LLC/cassy/issues/new) with:

- A clear description of what happened vs. what you expected
- Steps to reproduce
- Your OS, CAS version (`cas --version`), and relevant configuration

### Suggest Features

Open a [discussion](https://github.com/Richards-LLC/cassy/discussions) before writing code, especially for anything that touches the public CLI / MCP surface or the daemon protocol.

### Build from Source

```bash
git clone https://github.com/Richards-LLC/cassy.git
cd cassy
cargo build --release
```

See the [README](README.md) for full build instructions.

## Visual QA for user-visible HTML

Run the headless visual gate before merging an HTML report, Commander surface, or other user-visible
HTML artifact:

```bash
node scripts/visual-qa.mjs \
  --strict \
  docs/factory/2026-09-06-model-lane-rubric-review.html \
  hub-web/dist/index.html
```

Use `scripts/visual-qa-allowlist.json` only for intentional exceptions. Every entry must include a
finding `type`, an element `selector`, and a specific `reason`; the generated Markdown receipt keeps
the allowlisted count visible for review.

## Testing

No CI runs on a push or pull request. Run the tests that cover your change and name them
in the pull request. See [build and test policy](cas-cli/docs/CONTRIBUTING.md#build-and-test-policy).

## Code of Conduct

Be respectful and constructive in all interactions.
