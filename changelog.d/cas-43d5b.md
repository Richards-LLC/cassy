### Fixed — Factory merges

- **Your own files in the main checkout no longer block an approved merge** —
  Was: an edited, staged, untracked or ignored file in the main checkout, such
  as leftover release notes, refused an approved merge that wrote the same
  path. Now: the merge lands on origin, your file stays exactly as it was, the
  rest of the checkout follows, and the receipt names each file it left alone.
