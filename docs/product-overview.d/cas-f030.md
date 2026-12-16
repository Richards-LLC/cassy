## Core Concepts

- **Worker context checkpoint** - Cassy asks a worker to checkpoint and restart on the same task when its latest call reaches `factory.context_recycle_threshold_percent` (default 80) of the harness-reported model window, or 200,000 input tokens when no window is known. After one checkpoint, the next worker on that task is asked again only once its context grows by half the limit past what it restarted with.
