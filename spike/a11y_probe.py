#!/usr/bin/env python3
"""List AT-SPI applications and dump the first levels of the one whose name matches argv[1].

usage: a11y_probe.py <app-name-substring>   (read-only: queries the accessibility bus)
"""
import sys

import gi

gi.require_version("Atspi", "2.0")
from gi.repository import Atspi  # noqa: E402


def dump(node, depth, max_depth, out):
    if depth > max_depth or len(out) > 60:
        return
    try:
        out.append("  " * depth + f"{node.get_role_name()}: {node.get_name()!r}")
        for i in range(node.get_child_count()):
            dump(node.get_child_at_index(i), depth + 1, max_depth, out)
    except Exception as e:  # a vanished node
        out.append("  " * depth + f"<error {e}>")


desktop = Atspi.get_desktop(0)
apps = [desktop.get_child_at_index(i) for i in range(desktop.get_child_count())]
print("apps on bus:", [a.get_name() for a in apps if a])
want = sys.argv[1].lower()
for a in apps:
    if a and want in (a.get_name() or "").lower():
        out = []
        dump(a, 0, 6, out)
        print("\n".join(out))
        print("nodes shown:", len(out))
        break
else:
    print("no app matching", want)
