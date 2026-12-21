## Core Concepts

When a delivery leaves a landing candidate, the queue keeps its peers
separate from repairs and new arrivals. Before each rebuild it checks which
peers have approval, including deliveries that need their own CI run.
Each new candidate needs its own CI result and fresh merge checks.
A second rebuild of the same
revisions on an unchanged target alerts the supervisor once. The notice
identifies the deliveries, oldest wait, last observed target advance, cause
and next merge step. A target advance resets the warning.
