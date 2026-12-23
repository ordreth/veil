#!/usr/bin/env python3
"""Fails when a file git would publish holds a home directory of a real user (/home/<name>, C:\\Users\\<name>).

Looks at tracked files and at new ones that are not ignored, so it catches a leak before the commit.
Prints file:line only. Made-up names pass: the usual placeholders, single letters, and scripts/leaks-allow.txt.
"""
import fnmatch
import getpass
import re
import subprocess
import sys
from pathlib import Path

PLACEHOLDERS = {"user", "you", "me", "name", "username", "alice", "bob", "example", "runner", "someone", "public"}
# Not preceded by a word character, so that a path like src/routes/home/page is not one.
HOME = re.compile(r"(?:(?<![\w.~-])/(?:home|Users)/|\b[A-Za-z]:\\+Users\\+)([A-Za-z0-9._-]+)")

allow_file = Path("scripts/leaks-allow.txt")
lines = allow_file.read_text().splitlines() if allow_file.is_file() else []
allow = [line.split() for line in lines if line.strip() and not line.startswith("#")]
me = getpass.getuser()
listing = subprocess.run(["git", "ls-files", "-co", "--exclude-standard", "-z"], capture_output=True, check=True)
found = 0
for name in sorted(set(listing.stdout.decode().split("\0"))):
    path = Path(name)
    if not name or not path.is_file() or path.is_symlink():
        continue
    data = path.read_bytes()
    if b"\0" in data[:8000]:
        continue
    for number, line in enumerate(data.decode(errors="ignore").splitlines(), 1):
        for hit in HOME.finditer(line):
            user = hit.group(1).rstrip(".")
            if user != me and (len(user) == 1 or user.lower() in PLACEHOLDERS):
                continue
            if any(len(a) == 2 and fnmatch.fnmatch(name, a[0]) and a[1] == user for a in allow):
                continue
            print(f"{name}:{number}: a local home directory path")
            found += 1
sys.exit(1 if found else 0)
