### Fixed — Factory

- **Approved deliveries keep their place** — When a batch loses a delivery, the remaining changes get a separate CI run ahead of new arrivals. If the same revisions need another rebuild before the target advances, the supervisor gets one warning with the wait time and the next merge step.
