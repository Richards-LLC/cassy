### Fixed — Factory

- **Runner outages get one alert** — Was: a failed service container woke workers to fix code on every affected branch. Now: a parked merge retries failed jobs once and alerts the supervisor when two branches hit runner failures within an hour. A failed test still flags its delivery.
