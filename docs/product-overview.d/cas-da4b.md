## Primary Journeys

A supervisor reads an epic's finish time from `epic_status`: each open child with a queued CI round or review, and the epic, show an Eastern-time ETA built from those steps at the median of every recorded run in the last seven days. A median with fewer than five samples prints "unknown", and children still being worked with nothing queued are named as not estimated.
