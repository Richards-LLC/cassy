## Core Concepts

A capped Vitest run needs both a successful process exit and a valid passing JSON report. When either fails, worker-check shows the reason and retains valid diagnostic JSON after redaction. Passing assertions alone do not produce a receipt.
