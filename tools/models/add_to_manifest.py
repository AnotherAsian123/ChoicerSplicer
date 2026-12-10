"""Adds (or updates) files in an existing models.json, keeping everything else as it is.

usage: add_to_manifest.py MODELS_JSON FILE...
"""
import hashlib, json, os, sys

path, files = sys.argv[1], sys.argv[2:]
with open(path) as f:
    man = json.load(f)
for p in files:
    h = hashlib.sha256()
    with open(p, "rb") as f:
        for b in iter(lambda: f.read(1 << 20), b""):
            h.update(b)
    e = {"file": os.path.basename(p), "sha256": h.hexdigest(), "size": os.path.getsize(p)}
    man["models"] = [m for m in man["models"] if m["file"] != e["file"]] + [e]
with open(path, "w") as f:
    json.dump(man, f, indent=2)
print(json.dumps(man, indent=2))
