### Fixed — Factory

- **Quiet threaded replies and every quarantine notice stay out of the wake path** — Was: a quiet reply sent with `in_reply_to` to a supervisor never reached its inbox digest and aged to quarantine unread, and a quarantine sweep for a departed session left its notice wake-eligible, so a later 24-hour abandonment folded into it. Now: the quiet reply appears once in the next turn's digest line, and both quarantine sweeps write inbox-only notices; a live delivery failure folded into such a notice makes it wake again.
