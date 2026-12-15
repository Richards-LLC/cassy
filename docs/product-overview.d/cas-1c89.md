## Core Concepts

- **Model lanes** - workers route to Claude first: Opus 5.5/xhigh for standard and supervisor work and Fable 5.2/high for taste and heavy work; light work runs on Codex gpt-6.2-sol/medium.
- **Cross-provider verifier** - the automatic pre-merge verifier runs on the provider opposite the delivery's harness: Codex gpt-6.3-astra/high reviews Claude deliveries and Claude Opus 5.5/xhigh reviews Codex deliveries.
