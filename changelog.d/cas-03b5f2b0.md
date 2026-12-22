### Removed — Factory

- **The factory daemon no longer carries a cloud live stream** — Was: the daemon shipped a WebSocket client, off by default, for a cloud endpoint that does not exist. Now: it is gone, along with the `factory_cloud_client_enabled` setting. A `cloud.json` that still has the setting loads normally, and `--no-phone-home` is still accepted but does nothing.
- **`cas attach --remote <factory-id>` is gone; name the device** — Was: a factory ID without a device tried to attach through the same missing cloud endpoint and could not connect. Now: it fails with one line naming the form that works, `cas attach --remote <device>:<factory-id>`. Attaching over SSH is unchanged.
