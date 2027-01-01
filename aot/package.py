"""Allowlisted, local-only packaging. Run from the workspace root."""
import hashlib
import json
from pathlib import Path
import subprocess
import zipfile

root = Path(__file__).resolve().parents[1]
dest = root / "dist"
metadata = json.loads(subprocess.check_output([
    "sh", "aot/cargo.sh", "metadata", "--format-version", "1",
    "--locked", "--offline", "--filter-platform", "wasm32-unknown-unknown"
], cwd=root))
packages = sorted((p for p in metadata["packages"] if p["source"]), key=lambda p: p["name"])
apache = next(Path(p["manifest_path"]).parent / "LICENSE" for p in packages if p["name"] == "lzma-rust2")
notices = ["Rust dependencies (including build-time crates). See Cargo.lock for the exact versions."]
texts = {}
for p in packages:
    label = p["name"] + " " + p["version"]
    notices.append(f'{label}   {p["license"]}   {p["repository"] or ""}')
    folder = Path(p["manifest_path"]).parent
    files = [f for f in sorted(folder.iterdir()) if f.is_file() and f.name.upper().startswith(("LICENSE","COPYING","NOTICE"))]
    if p["name"] == "chd":
        files.append(root / "aot/CHD-LICENSE.md")
    if not files and "Apache-2.0" in p["license"]:
        files.append(apache)
    if not files:
        raise ValueError(label)
    for f in files:
        texts.setdefault(f.read_text().strip(), []).append(label)
for body, labels in texts.items():
    notices.append("\n" + ", ".join(labels) + "\n\n" + body)
third = "\n".join(line.rstrip() for line in "\n".join(notices).split("\n")).encode("utf-8")
from site_assets import ASSETS as web, WEB
source = "Cargo.toml Cargo.lock cargo.sh build.sh test.sh package.py serve.py README.md CHD-LICENSE.md".split()
source += ["examples/analyze.rs", "examples/locate.rs"]
source += ["src/"+n+".rs" for n in "cartridge cd channel disc dsp dsp_code emit fx fx_code lib machine program registers sound sound_code video".split()]
source += ["site_assets.py", "isolate.js"] + ["web/"+name for name in WEB]
source += ["tests/"+n for n in "parallel.mjs pages.mjs replay.mjs audio.mjs signal.mjs browser.mjs cue.mjs fixture.py probe.mjs".split()]
manifest = []
for kind in ("source", "web"):
    out = dest / ("orbit-rust-" + kind + ".zip")
    items = {"THIRD-PARTY.txt":third}
    if kind == "source":
        names = ["aot/"+n for n in source]+["tests/disc.py"]
        paths = {name:root/name for name in names}
        paths["README.md"] = root / "README.md"
    else:
        paths = {n:dest/"aot"/n for n in web}
        paths.update({n:root/"aot"/n for n in ("README.md","serve.py")})
    for name, f in paths.items():
        if f.is_symlink() or not f.resolve().is_relative_to(root):
            raise ValueError(name)
        items[name] = f.read_bytes()
    with zipfile.ZipFile(out, "w") as z:
        for name, data in sorted(items.items()):
            z.writestr(zipfile.ZipInfo(name),data,compress_type=zipfile.ZIP_DEFLATED)
    with zipfile.ZipFile(out) as z:
        assert z.testzip() is None and set(z.namelist()) == set(items)
    manifest.append(hashlib.sha256(out.read_bytes()).hexdigest()+"  "+out.name)
(dest/"orbit-rust-SHA256SUMS").write_text("\n".join(manifest)+"\n")
print(*manifest,sep="\n")
