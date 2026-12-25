### Added — CI audit

- **CI audit shows what waiting costs** — Was: `cas ci audit` gave queue time
  only on the critical path. Now: it reports median and p90 queue and run time
  per job, peak hosted jobs beside the plan's limit (or "unknown"), and runs per
  landed change. It warns when GitHub's run list starts late or was cut, and
  ranks the queue as a top fix when jobs waited longer than they ran.
