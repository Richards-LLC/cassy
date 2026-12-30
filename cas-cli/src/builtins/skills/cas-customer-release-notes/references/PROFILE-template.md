---
customer: <<client display name, exactly as the client writes it>>
prepared_by: <<who the notes come from, as the client knows them>>
design: <<repo-relative path of brand-guide/DESIGN.md or the product DESIGN.md it inherits, e.g. apps/frontend/DESIGN.md>>
mark: <<repo-relative path of the client logo (SVG preferred), or none>>
fonts: <<repo-relative .woff2 files for the display and body faces, or none>>
customer_channel: <<where the operator sends the notes, e.g. #client-updates (CHANNEL_ID)>>
allow: <<words that are the client's own and pass hygiene, e.g. Epic, or none>>
---

# Customer deliverables profile

- `customer` and `prepared_by` appear on the notes exactly as written here.
- When the repository has a root `brand-guide/` (or `--brand-guide <dir>` is passed), `cas deliverable brand` resolves `brand-guide/README.md` and `brand-guide/DESIGN.md` first; if `design` here names a different project `DESIGN.md`, the guide wins with a warning.
