### Added — Factory

- **DeepSeek Flash can run an OpenCode worker** — `deepseek/deepseek-flash` passed the live worker check on OpenCode 2.6.7, so a spawn that names it starts, and Commander's New session and `cas factory doctor` show it as checked. Without a DeepSeek login a new worker can use, all three say so and how to add it. It is no one's default, and project code sent to it leaves the machine.

### Fixed — Factory

- **Cassy's OpenCode model list follows your logins** — each listing starts from a new OpenCode database and deletes it. A kept one missed logins added later and held a copy of the key.
