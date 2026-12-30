#!/usr/bin/env python3
"""Count the December 2026 CHANGELOG versions and entries the progress update cites.

    git show 3512f7f8c8:CHANGELOG.md | python3 brand-guide/src/data/changelog-tally.py

A version is a `## [x.y.z] - 2026-12-dd` heading. An entry is a top-level `- `
bullet under a `### <Kind> — <Area>` heading; Fixed, Added and Changed are
counted by name and every other kind as Other.
"""
import collections
import datetime
import json
import re
import sys

WEEKS = [('1–6 Dec', 1, 6), ('7–13 Dec', 7, 13), ('14–20 Dec', 14, 20), ('21–27 Dec', 21, 27), ('28–29 Dec', 28, 29)]
text = sys.stdin.read()
weeks = {label: collections.Counter() for label, _, _ in WEEKS}
areas, majors = collections.Counter(), []
for block in re.split(r'^## ', text, flags=re.M)[1:]:
    head = re.match(r'\[([^\]]+)\] - (\d{4}-\d{2}-\d{2})', block)
    if not head:
        continue
    version, day = head.group(1), datetime.date.fromisoformat(head.group(2))
    if (day.year, day.month) != (2026, 12):
        continue
    week = next(label for label, lo, hi in WEEKS if lo <= day.day <= hi)
    weeks[week]['versions'] += 1
    if version.endswith('.0.0'):
        majors.append({'version': version, 'date': day.isoformat()})
    kind = area = None
    for line in block.splitlines():
        heading = re.match(r'### (\w+)(?:\s+—\s+(.*))?', line)
        if heading:
            kind, area = heading.group(1), (heading.group(2) or 'Unnamed').strip()
        elif line.startswith('- ') and kind:
            weeks[week][kind if kind in ('Fixed', 'Added', 'Changed') else 'Other'] += 1
            weeks[week]['entries'] += 1
            areas[area] += 1
total = collections.Counter()
for counts in weeks.values():
    total.update(counts)
json.dump({'weeks': {k: dict(v) for k, v in weeks.items()}, 'total': dict(total),
           'areas': areas.most_common(8), 'majors': majors}, sys.stdout, indent=1, ensure_ascii=False)
print()
