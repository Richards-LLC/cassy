## Primary Journeys

- Factory workers' commit and push guards scope `core.hooksPath` with `includeIf "gitdir:"` includes, never `extensions.worktreeConfig`, so Antigravity (go-git) can watch git in Cassy repos. An older build's extension is retired once per repo at factory start or by `cas factory doctor --fix`, only when every checkout keeps its hooks path without it; otherwise the repo is left as is and `cas factory doctor` shows a "Git watch" warning with the manual step.
