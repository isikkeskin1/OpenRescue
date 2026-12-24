"""Writes SHA256SUMS for the files of a release: checksums.py FILE..."""
import hashlib
import pathlib
import sys

files = [pathlib.Path(f) for f in sys.argv[1:]]
if not files:
    sys.exit(__doc__)
# sha256sum takes a carriage return for part of the file name.
sys.stdout.reconfigure(newline="\n")
for f in files:
    with f.open("rb") as data:
        print(f"{hashlib.file_digest(data, 'sha256').hexdigest()}  {f.name}")
