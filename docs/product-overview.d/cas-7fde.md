## Primary Journeys

- Supervisors can inspect tasks with `task show full=true` and add `include_qa_impact=true` for raw QA reports. Each predicted or delivered gate snapshot replaces the previous one of its kind. `worker_status full=true` includes past supervisor sessions and expired Cloud shutdowns.
- `coordination action=message_ack` accepts a single `notification_id` or a batch of `notification_ids`. A batch stops at the first error and reports which IDs succeeded.
- Fixy sync replaces embedded WebP images with paths under the task artifact directory. `cas fixy item list --json` shows compact rows for the mapped project. Use `--workspace` or `--filter projectId=...` to change the scope and `--full` for the original workspace JSON. Edits confirm the item ID and version.
