#!/usr/bin/env python3
# test http server: serves files like `python -m http.server` but also issues
# 302 redirects for configured paths, so the suite can exercise direct downloads
# whose version lives only in the redirect destination filename (e.g. ledger
# live, where /latest/linux redirects to ledger-live-desktop-<version>-...).
import functools
import http.server
import os
import sys

REDIRECTS = {
    "/latest/linux": "/assets/ledgerish-3.2.1-x86_64.AppImage",
    # github's /releases/latest 302s to /releases/tag/<tag>; install.sh reads the
    # tag from this Location, so the tag page itself need not exist.
    "/khimaros/reap/releases/latest": "/khimaros/reap/releases/tag/v9.9.9",
    # mimic a transferred github repo (e.g. oldorg/moved -> neworg/moved) where
    # the api returns a same-host redirect to the canonical repository path.
    "/repos/oldorg/moved/releases/latest": "/repos/neworg/moved/releases/latest",
}


class Handler(http.server.SimpleHTTPRequestHandler):
    def _maybe_redirect(self, method):
        target = REDIRECTS.get(self.path.split("?")[0])
        if target is None:
            return False
        # mimic ledger: a HEAD is redirected to an error page, while a GET reaches
        # the real, versioned download. so update-detection must follow the GET
        # redirect (not HEAD) to learn the version.
        loc = target if method == "GET" else "/not-found"
        self.send_response(302)
        self.send_header("Location", loc)
        self.send_header("Content-Length", "0")
        self.end_headers()
        return True

    def _maybe_auth(self):
        # a sibling "<path>.auth" file requires that exact Authorization header
        # (returning 403 otherwise), so tests can verify auth survives redirects.
        path = os.path.join(self.directory, self.path.split("?")[0].lstrip("/") + ".auth")
        if not os.path.isfile(path):
            return False
        with open(path) as f:
            expected = f.read().strip()
        if self.headers.get("Authorization") != expected:
            self.send_error(403)
            return True
        return False

    def _maybe_status(self):
        # a sibling "<path>.status" file forces that http status, so tests can
        # simulate a forge refusing requests (e.g. a 403 rate limit).
        path = os.path.join(self.directory, self.path.split("?")[0].lstrip("/") + ".status")
        if not os.path.isfile(path):
            return False
        with open(path) as f:
            self.send_error(int(f.read().strip()))
        return True

    def do_HEAD(self):
        if not self._maybe_status() and not self._maybe_auth() and not self._maybe_redirect("HEAD"):
            super().do_HEAD()

    def do_GET(self):
        if not self._maybe_status() and not self._maybe_auth() and not self._maybe_redirect("GET"):
            super().do_GET()


def main():
    root = sys.argv[1]
    handler = functools.partial(Handler, directory=root)
    httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
    print("Serving HTTP on 127.0.0.1 port %d" % httpd.server_address[1], flush=True)
    httpd.serve_forever()


if __name__ == "__main__":
    main()
