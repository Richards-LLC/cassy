### Changed — Factory

- **Reviews report everything in one pass** — A rejected review now says which acceptance criteria and risk areas it checked, each clean or with findings. Cassy refuses a rejection that leaves one out. `verification action=review_prompt` writes the full prompt for an independent reviewer, including earlier findings, so nobody has to write or shorten one by hand. The repair message names the failure class and asks the worker to fix its sibling cases.
