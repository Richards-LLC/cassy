### Fixed — Factory

- **Idle alerts respect supervisor responses** — A supervisor reply could trigger another operator alert two hours later for the same backlog. The factory now keeps that backlog quiet after a response and still escalates unanswered wakes and new work.
