### Fixed — Merge guard

- **A raw merge of a delivery PR warns while its verifier has not approved the head** — Was: `gh pr merge` or a REST merge of a factory delivery PR went through silently while the independent verifier was still pending or had rejected that head. Now: the merge still proceeds, but the pre-tool guard warns, naming the task, the verification dispatch and its state (pending, claimed or rejected); an approved head and a PR that is not a delivery draw no warning.
