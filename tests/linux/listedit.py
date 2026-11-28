#!/usr/bin/env python3
"""Edit a GSettings string list as printed by `gsettings get`.

  listedit.py LIST prepend|add|remove VALUE   prints the new list
  listedit.py LIST has VALUE                  exit status 0 if present
"""
import ast
import sys

cur, op, val = sys.argv[1:4]
if cur.startswith("@as"):
    cur = cur.split(" ", 1)[1]
items = list(ast.literal_eval(cur))
if op == "has":
    sys.exit(0 if val in items else 1)
if op == "prepend" and val not in items:
    items.insert(0, val)
elif op == "add" and val not in items:
    items.append(val)
elif op == "remove":
    items = [i for i in items if i != val]
print("[" + ", ".join(repr(i) for i in items) + "]")
