### Changed — Factory

- **Review before full integration CI** — Parked changes used to start full
  builds before review could reject them. The landing queue now waits for
  required approvals and lets approved peers proceed while a worker repairs
  a rejected change. The full suite still runs on the exact tree that lands.
