### Fixed — Factory

- **Remote deliveries after supervisor adoption** — When a restarted supervisor adopts an epic in the same Cloud factory slot, remote worker hosts re-seal their held deliveries for the new owner, so they enter normal review once with unchanged tips and evidence. Adoption by any other supervisor is still refused.
