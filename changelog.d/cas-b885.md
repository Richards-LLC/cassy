### Fixed — Tasks

- **Two machines no longer give the same id to different tasks** — Was: a new task got a four-digit id checked only against the tasks on that machine, so another machine could already be using it. Now: new tasks get eight digits. Existing ids do not change. Every machine needs this version, because an older one still hands out short ids.
- **Another machine's task no longer replaces yours when both have the same id** — Was: Cassy took the two for one task, so a pull could overwrite an open task or mix the notes, and nothing said so. Now: your task stays as it is, the other one is set aside, and `cas doctor` and `task show` name the clash. Clashes already on record are listed too. An edit on either machine can still replace the shared copy in Cloud.
