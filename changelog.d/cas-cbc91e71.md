### Added — Commander

- **Download a file from a reply** — Was: a file card offered only Open and
  Copy path, so the operator could not save a PDF a supervisor delivered.
  Now: every file card, the full-size viewer and each published attachment
  has Download, which saves the original file under its own name (#3022).
- **File cards for spreadsheets and other deliverables** — Was: a path to an
  `.xlsx`, `.csv`, `.docx`, `.pptx`, `.zip`, `.txt` or `.json` file stayed
  plain text. Now: it shows a card with the name, size, Download and Copy
  path, also when the reply links it as `[Label](/absolute/path.xlsx)`.
- **Download all** — A reply with two or more file cards has one button that
  downloads each of them in turn.
- **A refused file says why** — Was: a path outside the project's write roots
  read "Preview unavailable". Now: it says the file is outside the allowed
  write roots, or inside a private `.cas` or `.git` directory.
