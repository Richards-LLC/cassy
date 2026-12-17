### Fixed — Factory

- **claim_status argument errors describe a lookup** — Was: `factory
  action=claim_status task_id=...` was refused as an "unsupported parameter
  for destructive action", although the call only reads a claim, and the error
  did not say which field it needed. Now: the refusal calls claim_status a
  read-only lookup and says to pass the claim's original `request_id`.
  Unsupported fields are still rejected, and mutating actions keep their
  existing message.
