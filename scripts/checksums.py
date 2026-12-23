"""Writes SHA256SUMS for the files of a release: checksums.py FILE..."""
import hashlib
import pathlib
import sys

files = [pathlib.Path(f) for f in sys.argv[1:]]
if not files:
    sys.exit(__doc__)
for f in files:
    with f.open("rb") as data:
        print(f"{hashlib.file_digest(data, 'sha256').hexdigest()}  {f.name}")
