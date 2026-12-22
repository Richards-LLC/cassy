### Fixed — Tasks

- **Two machines no longer give the same id to different tasks** — Was: a new task got a four-digit id checked only against the tasks on that machine, so another machine could already be using it. Now: new tasks get eight digits. Existing ids do not change. Every machine needs this version, because an older one still hands out short ids.
