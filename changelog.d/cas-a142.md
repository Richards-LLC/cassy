### Fixed — Factory

- **Local redelivery after a returned remote park** — Was: when the train owner requested changes on a remote worker's delivery and a worker on the owner's own machine redelivered it, merge and close still refused it with G-113 because the earlier remote park note was treated as the current delivery. Now: a later delivery cycle parked by a worker of the owner's machine, proven by that machine's own claim history, is merged as a local delivery. Remote deliveries still need a current admitted owner park.
