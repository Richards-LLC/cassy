### Fixed — Factory

- **agy keeps the hub's default model** — Was: an agy worker on the home gateway with the default model and an effort tier launched with both `--effort` and the hub's `--model`, so agy ignored the model. Now: the tier moves into the model id and the launch passes no `--effort`.
