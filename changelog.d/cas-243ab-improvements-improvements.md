### Fixed — Error recovery hints

- **Skill-not-found hint lists every skill** — Was: the hint pointed at `skill action=list`, which shows only enabled skills. Now: it points at `skill action=list_all`, which also covers disabled, file-based and shipped skills. The relationship-not-found hint is gone because no tool shows relationship IDs.
