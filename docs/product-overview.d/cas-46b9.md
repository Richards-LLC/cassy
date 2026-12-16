## Core Concepts

- **Landing receipt** - on a branch listed in `.github/landing-receipt.json` (Cassy's own `main`), `worktree_merge` lands a delivery only on a complete CI receipt: one run at the delivery tip in which every required job passed at full scope (every suite shard), proven on the current target. Publication re-checks that the landing commit carries exactly the proven tree on that base. Lint-only, cancelled or missing shards, unreadable CI, a moved target or a different tree all refuse. Repositories without the file keep lane-CI admission.
