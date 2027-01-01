### Fixed — Commander

- **Pick an OpenCode profile when starting a session** — Was: New session
  offered OpenCode's models from your main setup only. Now: when a machine has
  several OpenCode profiles, you choose one and then one of its own models.
  Changing the profile, project or machine clears the model. A profile that is
  slow or broken no longer holds up the others. The supervisor and its OpenCode
  workers start on that profile, and a profile that is gone stops the launch.
