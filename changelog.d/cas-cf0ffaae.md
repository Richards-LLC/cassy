### Fixed — Commander

- **Theme previews with a heavy scene measure text where it is drawn** — Was:
  a slow scene could hold back the thread's last scroll and a project card's
  fade-in until after the preview had recorded where each line sits. The
  preview then refused with "did not settle into one layout", or read a
  contrast of 1.0 where there was no text. Now: the thread is at its newest
  message and the cards are shown before lines are recorded.
