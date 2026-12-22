#!/usr/bin/env python3
"""Example script tool reading the full JSON input from stdin."""
import json
import sys

try:
    data = json.load(sys.stdin)
except json.JSONDecodeError:
    data = {}

name = data.get("name", "world")
print(f"Greetings from Python, {name}!")
