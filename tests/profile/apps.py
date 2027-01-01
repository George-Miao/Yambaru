"""Disposable, static native Wayland clients, with no personal profiles or external URLs."""

from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
from pathlib import Path
from subprocess import DEVNULL, STDOUT, Popen, TimeoutExpired
import sys
from threading import Condition, Thread


PAGE = b"""<!doctype html><meta charset=utf-8><title>Local drawing</title>
<style>body {margin:0;background:#18283c;color:#f0f4ff;font:20px sans-serif}
article {padding:24px}main {display:grid;grid-template-columns:repeat(auto-fit,minmax(140px,1fr));gap:10px}
section {padding:1em 0.5em;border-left:8px solid #9bcdea;background:#28445b}
section:nth-child(3n+1) {border-color:#e4c68f;background:#70472f}</style>
<article><h1>Roads and trails</h1><main></main></article><script>
for (let i=1; i<=48; ++i) {
  let box=document.createElement('section');box.textContent=`Trail ${i} / ${3*i} km`;
  document.querySelector('main').append(box);
}
function report(){fetch('/geometry', {method:'POST',body:JSON.stringify([
  outerWidth, outerHeight, screen.width, screen.height, innerWidth, innerHeight, window.fullScreen])})}
addEventListener('resize',report);requestAnimationFrame(()=>requestAnimationFrame(report));
</script>"""


class Page(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        if self.path != '/':
            self.send_error(404)
            return
        self.send_response(200)
        self.send_header('Content-Type', 'text/html')
        self.send_header('Content-Length', str(len(PAGE)))
        self.end_headers()
        self.wfile.write(PAGE)

    def do_POST(self):
        size = int(self.headers['Content-Length'])
        if self.path != '/geometry' or not 1 <= size <= 128:
            self.send_error(400)
            return
        data = json.loads(self.rfile.read(size))
        if len(data) != 7 or not isinstance(data[-1], bool) or any(type(n) is not int or n <= 0 for n in data[:-1]):
            self.send_error(400)
            return
        with self.server.condition:
            self.server.geometry = data
            self.server.condition.notify_all()
        self.send_response(204)
        self.end_headers()


class Browser(HTTPServer):
    """Only the local page can report its viewport, including after a resize."""

    def __init__(self):
        super().__init__(("127.0.0.1", 0), Page)
        self.condition = Condition()
        self.geometry = None

    def launch(self, root):
        Thread(target=self.serve_forever, daemon=True).start()
        profile = root / "firefox"
        profile.mkdir(mode=0o700)
        # A fresh Firefox profile can start maximized on a small monitor.
        # Avoid comparing a full-width column with the two tiled setups.
        (profile / "xulstore.json").write_text(json.dumps({
            "chrome://browser/content/browser.xhtml": {
                "main-window": {"sizemode": "normal", "width": "640", "height": "720"}
            }
        }))
        (profile / "user.js").write_text('''
user_pref("browser.shell.checkDefaultBrowser", false);
user_pref("browser.startup.homepage_override.mstone", "ignore");
user_pref("browser.startup.page", 0);
user_pref("browser.aboutwelcome.enabled", false);
user_pref("browser.newtabpage.enabled", false);
user_pref("datareporting.policy.dataSubmissionEnabled", false);
user_pref("network.captive-portal-service.enabled", false);
user_pref("network.connectivity-service.enabled", false);
user_pref("general.smoothScroll", false);
''')
        return ["firefox", "--no-remote", "--profile", str(profile),
                f"http://127.0.0.1:{self.server_port}/"]

    def size(self, fullscreen):
        def matches():
            if not self.geometry:
                return False
            _, _, sw, sh, w, h, full = self.geometry
            edge_to_edge = abs(w - sw) <= 1 and abs(h - sh) <= 1
            return full and edge_to_edge if fullscreen else not full and w < sw

        with self.condition:
            if not self.condition.wait_for(matches, timeout=12):
                raise TimeoutError(f"page fullscreen={fullscreen}, geometry={self.geometry}")
            return self.geometry


def terminal(name, folder):
    paint = [sys.executable, __file__, str(folder)]
    if name == 'tern':
        return ["tern", "-e", *paint]
    if name == 'foot':
        return ["foot", "-o", "cursor.blink=no", "--", *paint]
    raise ValueError(name)


def paint(folder):
    index = folder.name
    if not os.isatty(1) or os.getuid() == 0:
        raise RuntimeError("expected a guest terminal")
    # Two visually distinct terminal grids. No clocks, cursor activity or network.
    print("\033[?25l\033[2J\033[H", end='')
    for row in range(40):
        color = (23 if index == 'one' else 52) + row % 4
        print(f"\033[48;5;{color}m{index} {row:02}  " + "abcdefgh 01234567 " * 3 + "\033[K\033[0m")
    sys.stdout.flush()
    (folder / "painted").touch()
    sys.stdin.readline()


@contextmanager
def child(command, env, log, *, tty=False, pass_fds=()):
    with log.open("wb") as stream:
        process = Popen(command, stdin=None if tty else DEVNULL, env=env,
                        cwd=env["HOME"], stdout=stream, stderr=STDOUT, pass_fds=pass_fds)
    try:
        yield process
    finally:
        if process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=3)
            except TimeoutExpired:
                process.kill()
                process.wait(timeout=3)


if __name__ == "__main__":
    paint(Path(sys.argv[1]))
