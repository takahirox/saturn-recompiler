"""Build the static site from an explicit player-only list."""
import base64
import hashlib
import json
from pathlib import Path

ROOT = Path(__file__).resolve().parent
WEB = "index.html app.css app.mjs controls.mjs storage.mjs worker.mjs transport.mjs sound.mjs render.mjs gpu.mjs saturn.wgsl engine.mjs mark.svg app.webmanifest".split()
ASSETS = WEB + ["orbit_aot.wasm", "THIRD-PARTY.txt", "isolate.js"]

def build():
    dest = ROOT.parent / "dist/aot"
    dest.mkdir(parents=True, exist_ok=True)
    assets = {name: (ROOT / "web" / name).read_bytes() for name in WEB}
    assets["orbit_aot.wasm"] = (ROOT / "target/wasm32-unknown-unknown/release/orbit_aot.wasm").read_bytes()
    assets["THIRD-PARTY.txt"] = (ROOT.parent / "THIRD-PARTY.txt").read_bytes()
    hashes = {name: "sha256-" + base64.b64encode(hashlib.sha256(body).digest()).decode()
              for name, body in assets.items()}
    script = (ROOT / "isolate.js").read_text().replace('"__SHELL__"', json.dumps(hashes))
    assets["isolate.js"] = script.replace("__VERSION__", hashlib.sha256(script.encode()).hexdigest()).encode()
    for name in [n for n in ASSETS if n != "index.html"] + ["index.html"]:
        path = dest / name
        tmp = path.with_suffix(path.suffix + ".tmp")
        tmp.write_bytes(assets[name])
        tmp.replace(path)

if __name__ == "__main__":
    build()
