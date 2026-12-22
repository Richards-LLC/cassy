### Removed — Factory

- **The factory daemon no longer carries a cloud live stream** — Was: the daemon shipped a WebSocket client, off by default, for a cloud endpoint that does not exist. Now: it is gone, along with the `factory_cloud_client_enabled` setting. A `cloud.json` that still has the setting loads normally, and `--no-phone-home` is still accepted but does nothing.
