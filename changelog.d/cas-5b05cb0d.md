### Fixed — Factory

- **Commander deliveries can close when the merge restores the bundle.** If the
  handoff reset only the generated files, Cassy now checks that the merge
  restored the exact Commander source and bundle from before the reset.
  Missing source or a different bundle still blocks closure.
