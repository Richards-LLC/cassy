### Fixed — Factory

- **Cargo cache cleanup under disk pressure** — Was: one large cache could consume the entire scan budget and leave later slots marked unsafe. Now: slots share scan time, incomplete measurements stay marked, and cleanup reclaims the largest verified idle caches first until free space reaches the low watermark.
