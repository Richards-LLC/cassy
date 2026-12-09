## Core Concepts

- **Footprint watchdog** - one factory daemon per machine samples Cassy's own spawns, writes, CPU, GitHub core budget and orphans each minute against named budgets using native process reads and the remembered GitHub quota, and alerts the operator once when a metric stays over budget for 10 minutes. An exhausted quota remains known until its reset; missing quota readings remain unknown and keep any ongoing episode open until a known recovery.
