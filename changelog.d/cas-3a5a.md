### Changed — Commander

- **Distinguish chosen Markdown reply chip from unchosen options** — Was: after
  selecting a Markdown reply chip (`[Label](reply:...)`), every option in the
  reply rendered identically as `<label> · Answered` with the same muted
  disabled styling. Now: Commander reconstructs the answering settled send text
  from durable thread events (`replyTo === notificationId`, falling back to the
  first settled send after the reply in the same session), highlights the
  matching chip (`data-chosen="true"`) with an accented fill, border, and check
  cue, and retires unchosen chips quietly without repeating `· Answered` on
  every option; free-form answers that match no chip retire all options as
  unchosen.
