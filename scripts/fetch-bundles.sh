#!/usr/bin/env bash
# Fetch pinned upstream CLI binaries listed in bundle.toml, verify sha256,
# extract the configured member into vendor/bundles/<target>/<name>.
# Run from the repository root. Requires network access (CI or release step).
set -euo pipefail
cd "$(dirname "$0")/.."
python3 - <<'PY'
import hashlib, os, shutil, subprocess, tarfile, tempfile, urllib.request, zipfile
try:
    import tomllib
except ModuleNotFoundError:
    import tomli as tomllib
with open('bundle.toml','rb') as f:
    manifest = tomllib.load(f)
target = manifest['target']
out_dir = os.path.join('vendor','bundles',target)
os.makedirs(out_dir, exist_ok=True)
with tempfile.TemporaryDirectory() as tmp:
    for asset in manifest['asset']:
        name, url, kind, member, expected = asset['name'], asset['source'], asset['archive'], asset['member'], asset['sha256']
        dest = os.path.join(out_dir, name)
        if os.path.exists(dest) and hashlib.sha256(open(dest,'rb').read()).hexdigest() == expected:
            print(f"ok (cached) {name} {asset['version']}")
            continue
        dl = os.path.join(tmp, name + '.download')
        print(f"fetch {name} {asset['version']} <- {url}")
        urllib.request.urlretrieve(url, dl)
        if kind == 'raw':
            raw = open(dl,'rb').read()
        elif kind == 'tar.gz':
            with tarfile.open(dl,'r:gz') as tf:
                raw = tf.extractfile(member).read()
        elif kind == 'zip':
            with zipfile.ZipFile(dl) as zf:
                raw = zf.read(member)
        else:
            raise SystemExit(f"unknown archive kind {kind}")
        actual = hashlib.sha256(raw).hexdigest()
        if actual != expected:
            raise SystemExit(f"{name}: sha256 mismatch: expected {expected}, got {actual}")
        with open(dest,'wb') as f:
            f.write(raw)
        os.chmod(dest, 0o755)
        print(f"verified {name} {actual}")
PY
