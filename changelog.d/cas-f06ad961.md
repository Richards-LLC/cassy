### Removed — Runner provisioning

- **CI-only runner setup is gone** — Was: the repository carried installers, service units and a probe workflow for light lanes and Mac CI slots. Now: it provisions only the Linux and Mac runners that build releases.
- **Cache pruning ignores slots that are not installed** — Was: a slot with no service unit stopped the daily prune. Now: it counts as idle and pruning continues.
