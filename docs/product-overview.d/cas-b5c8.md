## Core Concepts

- **Pairing links from Commander** - Commands offers "Create a pairing link" to a verified operator device holding `pane:input`. A dialog names the address the other device opens Commander at and the exact read-only scopes; confirming sends one `POST /v1/operator/pairings` request. The hub mints only the read-only scopes, audits the request and its outcome, and returns the link and QR to that device alone, shown as a card in the conversation. `cas hub pair` keeps refusing agent contexts.
