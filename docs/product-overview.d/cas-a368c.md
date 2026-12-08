## Core Concepts

- **Only correctness and safety defects reject a delivery** — The verifier rejects a delivery only for a correctness defect, a security or data-loss risk, or an acceptance criterion whose behavior is not implemented (`impact=correctness` or `safety`); a finding without an impact never rejects. Test shape, wording, plan-fit, simplicity and user-experience findings record as warnings and the verdict approves; a supervisor decision on the task is binding on the reviewer.
