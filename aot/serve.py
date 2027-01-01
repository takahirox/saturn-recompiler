"""Loopback only. The media and IndexedDB cache are never HTTP resources."""
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import urlsplit
import os

class Local(SimpleHTTPRequestHandler):
    allowed = {'index.html','app.css','app.mjs','worker.mjs','sound.mjs','transport.mjs','engine.mjs','render.mjs','gpu.mjs','saturn.wgsl','orbit_aot.wasm','storage.mjs','controls.mjs','mark.svg','app.webmanifest','isolate.js','THIRD-PARTY.txt'}
    def send_head(self):
        path=urlsplit(self.path).path
        name='index.html' if path=='/' else path[1:]
        if name not in self.allowed or Path(name).is_symlink():
            self.send_error(404)
            return None
        self.path='/'+name
        return super().send_head()
    def end_headers(self):
        for key,value in [('Cross-Origin-Opener-Policy','same-origin'),
                          ('Cross-Origin-Embedder-Policy','require-corp'),
                          ('Cross-Origin-Resource-Policy','same-origin'),
                          ('Cache-Control','no-store'),
                          ('Content-Security-Policy',"default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; worker-src 'self'; object-src 'none'; base-uri 'none'; form-action 'none'")]:
            self.send_header(key,value)
        super().end_headers()
    def log_message(self,*args):
        pass

if __name__=='__main__':
    root=Path(__file__).resolve().parent
    os.chdir(root if (root/'index.html').is_file() else root.parent/'dist/aot')
    with ThreadingHTTPServer(('127.0.0.1',int(os.getenv('PORT','8080'))),Local) as server:
        print('http://127.0.0.1:%d/'%server.server_port,flush=True)
        server.serve_forever()
