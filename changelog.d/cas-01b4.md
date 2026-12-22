### Fixed — Factory

- **The next landing run starts within a minute** — Was: after a landing run ended, the next one waited for the daemon to finish closing the delivery that had just landed, up to 8 minutes, and a finished run was noticed 15 to 66 seconds late. Now: building the next candidate, closing landed deliveries and polling GitHub run separately, and a finished candidate run is noticed within about 10 seconds. In a test rig the next candidate was published 9 to 20 seconds after the previous run ended.
- **Returning a delivery stops its landing run** — Was: the run kept going until the next poll. Now: `task action=request_changes` cancels it in the same call, and the other deliveries are proven again without the returned one.
