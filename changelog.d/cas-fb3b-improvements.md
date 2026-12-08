### Fixed — Pre-merge verification

- **A stack landing that drops a reviewed correction is refused** — Was: when a worker parked a delivery and then pushed a reviewed correction onto the same lane, a stack PR landing that kept the parked content but dropped the correction still passed close, because only the parked commit's content was checked. Now: close checks the content of the whole reviewed delivery, so the dropped correction is refused with G-65 and the delivery must land complete.
