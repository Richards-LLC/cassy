### Added — CLI

- **`cas ci audit` judges every red job on every branch** — Was: only red
  pushes to the default branch got a verdict, and a failed `Initialize
  containers` step was not counted as infrastructure. Now: every failed,
  cancelled or timed-out job in the window is infra, cancelled or code by its
  failing step, in `.findings.job_reds` and the text report, with counts for
  the default branch and the others, infra outages that hit several runs
  within an hour with their run IDs, and compile or lint failures off the
  default branch. The cas-ci-audit red-triage reference reads this field.
