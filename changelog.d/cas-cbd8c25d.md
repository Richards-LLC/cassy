### Fixed — Factory Landing

- **Stacked deliveries land from one run** — Was: when one approved delivery was built on another, a passing landing run could land neither, and each then needed its own run. Now: the queue puts a stack together, lands all of it from one run, and never starts a run for a batch that holds a delivery whose review does not cover its place there.
- **An approval survives a target move that changes nothing** — Was: an approved delivery could need a new review although merging it on the moved target gave exactly the reviewed files. Now: identical files keep the approval, and one changed line still needs a review.
- **A passed landing run that lands nothing is reported** — Was: when the queue gave up a landing candidate that had passed CI, only the log said so. Now: the supervisor gets one message with the reason.
