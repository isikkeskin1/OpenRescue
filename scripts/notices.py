"""Collects the licenses of everything that ships into THIRD_PARTY_NOTICES.txt."""
import json
import pathlib
import subprocess

ROOT = pathlib.Path(__file__).resolve().parent.parent
TARGET = "x86_64-pc-windows-msvc"


def texts(folder):
    for f in sorted(folder.iterdir()):
        if f.is_file() and f.name.lower().startswith(("license", "licence", "copying", "notice", "unlicense")):
            yield f.read_text(encoding="utf8", errors="replace").strip()


def rust():
    meta = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", TARGET], cwd=ROOT))
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    todo = [p["id"] for p in meta["packages"] if p["name"] in ("openrescue-desktop", "openrescue-cli")]
    assert len(todo) == 2, "both applications must be in the workspace"
    seen = set()
    while todo:
        i = todo.pop()
        if i in seen:
            continue
        seen.add(i)
        todo += [d["pkg"] for d in nodes[i]["deps"] if any(k["kind"] != "dev" for k in d["dep_kinds"])]
    for p in meta["packages"]:
        if p["id"] in seen and p["source"]:
            yield p["name"], p["version"], p["license"], pathlib.Path(p["manifest_path"]).parent


def npm():
    app = ROOT / "apps" / "desktop"
    for name in json.loads((app / "package.json").read_text())["dependencies"]:
        folder = app / "node_modules" / name
        p = json.loads((folder / "package.json").read_text(encoding="utf8"))
        yield name, p["version"], p["license"], folder


def main():
    groups, names = {}, []
    for name, version, license_, folder in sorted([*rust(), *npm()], key=lambda x: x[:2]):
        names.append(f"{name} {version}: {license_}")
        for t in texts(folder):
            groups.setdefault(t, []).append(f"{name} {version}")
    out = ["OpenRescue includes the following software.", "", *names]
    for text, users in groups.items():
        out += ["", "=" * 78, ", ".join(users), "-" * 78, text]
    (ROOT / "THIRD_PARTY_NOTICES.txt").write_text("\n".join(out) + "\n", encoding="utf8", newline="\n")
    print(f"{len(names)} components, {len(groups)} license texts")


main()
