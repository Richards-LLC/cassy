### Fixed — CI audit

- **`cas ci audit` blames the right job for a slow run** — Was: any job that finished earlier counted as a dependency, so parallel test shards looked like a chain and a 7-minute build was named as the cause of a 110-minute lane run. Now: dependencies come only from the workflow's `needs`, sibling shards stay parallel, and the path line reports queue time apart from run time.
