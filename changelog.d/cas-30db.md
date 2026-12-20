### Fixed — Factory

- **An unread supervisor message is no longer abandoned when its restart has to wait** —
  Was: when a message reached the supervisor's pane but no turn started, the
  delivery watchdog asked for one supervisor restart. If the supervisor was busy
  or held a draft at that moment, the restart was dropped and nothing watched
  the message again. Now: the message stays watched. Each later check, a minute
  apart and at most five in all, first confirms it is still unread with no turn
  since, then asks again. A draft is never typed over and a live turn is never
  interrupted; a read, an acknowledgment or a new turn ends the watch without a
  restart.
