## Core Concepts

When `factory.gateway.enabled = true`, `cas accounts list`, `cas limits`, and
Commander's Accounts panel treat Home Gateway hub-hosted accounts as
authoritative and display them first with live quota meters (including fused
Antigravity `agy usage` headroom), hide local stale-login cleanup banners, and
fail clearly without direct fallback when the gateway is unreachable. `cas
factory doctor` treats a healthy Home Gateway as satisfying Claude, Codex,
Antigravity, and Grok auth readiness while keeping direct local OAuth checks
unchanged when gateway mode is off.
