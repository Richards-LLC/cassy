## Core Concepts

The merge line builds landing candidates, closes landed deliveries and polls GitHub in separate passes, so a slow closeout never delays the next landing run. Returning a delivery cancels its candidate's run in the same call. A candidate whose run passed lands before any other merge work, and holds only deliveries whose merge was requested.
