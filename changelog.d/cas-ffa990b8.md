### Fixed — Factory

- **A delivery that splits a file and then moves it closes by itself** — Was:
  after landing, the close was refused as "content dropped", naming the file's
  first path, which the delivery never contained. Now: the moved file is checked
  at its final path. Work missing from the target, or lost by a merge in the
  worker's own branch, is still refused by name.
- **A refused close after an automatic landing reaches the supervisor** — Was:
  the CI retry landed the merge and said nothing about the refused close. Now:
  the supervisor gets one notice with the gate's reason.
