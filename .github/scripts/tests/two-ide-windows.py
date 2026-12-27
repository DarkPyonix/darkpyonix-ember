"""Two VS Code windows at once: does the second one's cookie replace the first one's?

usage: two-windows.py <ember-ide-webview program>

Each window gets its own local server that signs its page in as the app's gateway does: the first
page answers with `Set-Cookie: ember-gw=<token>; HttpOnly; SameSite=Strict; Path=/`, and every later
request must carry that token. The page asks again every half second. The windows share one data
folder, as they do in the app. Exit 0: the first window's requests keep their token.
"""
import http.server, os, subprocess, sys, tempfile, threading, time

PAGE = b"<!doctype html><title>t</title><script>setInterval(()=>fetch('/ping').catch(()=>{}),500)</script>"


class Site(http.server.ThreadingHTTPServer):
    def __init__(self, token):
        super().__init__(("127.0.0.1", 0), Handler)
        self.token, self.good, self.bad = token, [], []
        threading.Thread(target=self.serve_forever, daemon=True).start()


class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        s = self.server
        first = not self.path.startswith("/ping")
        if not first:
            ours = f"ember-gw={s.token}" in (self.headers.get("Cookie") or "").split("; ")
            (s.good if ours else s.bad).append(time.monotonic())
        self.send_response(200)
        if first:
            self.send_header("Set-Cookie", f"ember-gw={s.token}; HttpOnly; SameSite=Strict; Path=/")
        self.send_header("Content-Type", "text/html")
        body = PAGE if first else b"ok"
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *a):
        pass


def until(what, ready, seconds=30):
    end = time.monotonic() + seconds
    while not ready():
        if time.monotonic() > end:
            sys.exit(f"FAIL: {what} did not happen in {seconds} s, so nothing was measured")
        time.sleep(0.1)


def main():
    program = sys.argv[1]
    one, two = Site("one"), Site("two")
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as data:
        def window(site):
            env = dict(os.environ, EMBER_IDE_WEBVIEW_URL=f"http://127.0.0.1:{site.server_port}/")
            return subprocess.Popen([program, "--data-dir", data, "--smoke-exit-ms", "60000"], env=env)
        windows = [window(one)]
        try:
            until("the first window's requests", lambda: len(one.good) >= 4)
            assert not one.bad, "the first window alone already lost its cookie"
            windows.append(window(two))
            until("the second window's requests", lambda: len(two.good) >= 2)
            opened = time.monotonic()
            until("the first window's later requests", lambda: sum(t > opened for t in one.good + one.bad) >= 6)
            lost = sum(t > opened for t in one.bad)
            print(f"first window after the second opened: {lost} of its requests lost their token")
            sys.exit(1 if lost else 0)
        finally:
            for w in windows:
                w.kill()
                w.wait()


main()
