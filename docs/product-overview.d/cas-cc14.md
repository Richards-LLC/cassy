## Core Concepts

- **Installs reach a supervisor that is always mid-turn** — After an install, a Claude supervisor still on the old Cassy server is reconnected by the factory daemon at its next turn boundary, once per installed build. Commander names any supervisor still behind ("1 supervisor needs Reload Cassy") once the install itself is over, instead of reading "updating" for the whole update window.
