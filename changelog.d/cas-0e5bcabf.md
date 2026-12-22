### Fixed — Reviews

- **A finished review survives a daemon restart** — Was: a review still running when the factory daemon restarted into a new version finished with nobody reading its verdict, so the delivery waited for its deadline and was reviewed again. Now: the daemon records the finished verdict within about a minute, once, and `verification action=add` no longer says a reviewer that has ended is still running.
