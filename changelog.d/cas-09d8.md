### Fixed — Fixy

- **A video or zip upload to Fixy now says why it failed and what to do** — Was: `cas fixy attachment upload` of a video or zip ended in "Fixy returned HTTP 400" followed by a clipped JSON body, and the next agent had to work out that Fixy takes only PDF, Word, image, text, JSON, CSV and XML attachments. Now: the error names the file and its type, says Fixy refuses the type, and gives the route, `cas fixy asset create <item> --set kind=url --set storageKey=<https URL>`.
