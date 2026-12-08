### Fixed — Task start

- **Returned delivery start refusal always names the adoption route** — Was: when the receiving worker already had its own branch for the task, the refusal told it to `git switch` onto that branch, which can sit behind the reviewed delivery. Now: whenever the delivery is recorded on another worker's branch, the refusal names `task action=transfer adopt_branch=true`, which keeps the reviewed tip.
