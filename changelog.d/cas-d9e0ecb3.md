### Added — Hitchhiker's Guide

- **Read deploy facts and drift from a project's repository** — Was: every Guide fact was typed by hand and went stale unnoticed. Now: the Guide scanner reads a checkout's GitHub origin, workflows, web and mobile deploy files, app IDs and `.env.op` names, and marks what it cannot confirm as uncertain. Compared with a saved entry, it reports changed workflows and deploy files, environment names missing from `.env.op`, and broken or outdated procedure links. It never returns environment values.
