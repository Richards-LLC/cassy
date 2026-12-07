## Core Concepts

### Scene themes in the team library

Commander scene themes save to the Cloud team library as one self-contained HTML
document with inline SVG, script, canvas code and data assets. Another machine
loads the same document and captures a local preview before applying it. Library
scenes have a measured 32 KiB payload cap, alongside the existing 64 KiB JSON spec
budget. Oversized saves report their size and cap before uploading. Local-only
scenes retain their 100,000-byte limit, and themes without scenes keep their
existing library behavior.
