#!/usr/bin/env python3
"""deterministic offline CLI media capture for reap -> docs/media/hero.png."""

import html
import http.server
import json
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile
import threading

ROOT = pathlib.Path(__file__).resolve().parents[1]
OUT_PNG = ROOT / "docs/media/hero.png"
WIDTH = 1280
HEIGHT = 800

BROWSER_CANDIDATES = (
    "google-chrome",
    "google-chrome-stable",
    "chromium",
    "chromium-browser",
)

DEMO_COMMANDS = (
    ("reap query github.com/acme/tolaria", ["query", "github.com/acme/tolaria"]),
    (
        "reap query github.com/acme/tolaria/releases/tag/v1.2.0",
        ["query", "github.com/acme/tolaria/releases/tag/v1.2.0"],
    ),
    (
        "reap -n install github.com/acme/tolaria",
        ["-n", "install", "github.com/acme/tolaria"],
    ),
)


def make_fixtures(base_url: str) -> dict[str, object]:
    """build deterministic GitHub-shaped release JSON fixtures (zero network)."""
    v120 = {
        "tag_name": "v1.2.0",
        "assets": [
            {
                "name": "tolaria-1.2.0-x86_64-unknown-linux-musl.tar.gz",
                "browser_download_url": f"{base_url}/assets/tolaria-1.2.0-x86_64-unknown-linux-musl.tar.gz",
                "size": 14889779,
            },
            {
                "name": "tolaria-1.2.0-aarch64-unknown-linux-musl.tar.gz",
                "browser_download_url": f"{base_url}/assets/tolaria-1.2.0-aarch64-unknown-linux-musl.tar.gz",
                "size": 14470348,
            },
            {
                "name": "tolaria-1.2.0-aarch64-apple-darwin.tar.gz",
                "browser_download_url": f"{base_url}/assets/tolaria-1.2.0-aarch64-apple-darwin.tar.gz",
                "size": 14050918,
            },
            {
                "name": "SHA256SUMS",
                "browser_download_url": f"{base_url}/assets/SHA256SUMS",
                "size": 286,
            },
        ],
    }
    v110 = {
        "tag_name": "v1.1.0",
        "assets": [
            {
                "name": "tolaria-1.1.0-x86_64-unknown-linux-musl.tar.gz",
                "browser_download_url": f"{base_url}/assets/tolaria-1.1.0-x86_64-unknown-linux-musl.tar.gz",
                "size": 14155776,
            },
            {
                "name": "tolaria-1.1.0-aarch64-unknown-linux-musl.tar.gz",
                "browser_download_url": f"{base_url}/assets/tolaria-1.1.0-aarch64-unknown-linux-musl.tar.gz",
                "size": 13736345,
            },
            {
                "name": "tolaria-1.1.0-aarch64-apple-darwin.tar.gz",
                "browser_download_url": f"{base_url}/assets/tolaria-1.1.0-aarch64-apple-darwin.tar.gz",
                "size": 13316915,
            },
            {
                "name": "SHA256SUMS",
                "browser_download_url": f"{base_url}/assets/SHA256SUMS",
                "size": 286,
            },
        ],
    }
    return {
        "/repos/acme/tolaria/releases/latest": v120,
        "/repos/acme/tolaria/releases/tags/v1.2.0": v120,
        "/repos/acme/tolaria/releases": [v120, v110],
    }


def start_mock_server() -> tuple[http.server.ThreadingHTTPServer, str]:
    """start a localhost-only mock GitHub API server on an ephemeral port."""
    routes: dict[str, bytes] = {}

    class Handler(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            path = self.path.split("?", 1)[0]
            body = routes.get(path)
            if body is None:
                self.send_error(404)
                return
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, format, *args):
            pass

    httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    port = httpd.server_address[1]
    base_url = f"http://127.0.0.1:{port}"
    for path, payload in make_fixtures(base_url).items():
        routes[path] = json.dumps(payload).encode("utf-8")
    thread = threading.Thread(target=httpd.serve_forever, daemon=True)
    thread.start()
    return httpd, base_url


def find_reap_binary() -> pathlib.Path:
    for rel in ("target/release/reap", "target/debug/reap"):
        cand = ROOT / rel
        if cand.is_file() and os.access(cand, os.X_OK):
            return cand
    raise FileNotFoundError("reap binary not found; run make build first")


def find_browser() -> str:
    override = os.environ.get("REAP_BROWSER", "").strip()
    if override and override.lower() != "none":
        return override
    for cmd in BROWSER_CANDIDATES:
        found = shutil.which(cmd)
        if found:
            return found
    raise FileNotFoundError("no chromium/chrome browser found for headless screenshot")


def capture_transcript(reap_bin: pathlib.Path, base_url: str) -> list[tuple[str, str]]:
    """run the real reap binary against the local mock server with isolated XDG state."""
    with tempfile.TemporaryDirectory() as td:
        tmp = pathlib.Path(td)
        env = dict(os.environ)
        env.update(
            {
                "HOME": str(tmp / "home"),
                "XDG_STATE_HOME": str(tmp / "state"),
                "XDG_DATA_HOME": str(tmp / "data"),
                "REAP_BIN_DIR": "/usr/local/bin",
                "REAP_GITHUB_API_BASE": base_url,
            }
        )
        env.pop("GITHUB_TOKEN", None)
        blocks: list[tuple[str, str]] = []
        for display_cmd, argv in DEMO_COMMANDS:
            res = subprocess.run(
                [str(reap_bin), *argv],
                env=env,
                capture_output=True,
                text=True,
                check=True,
            )
            blocks.append((display_cmd, res.stdout.rstrip("\n")))
        return blocks


def format_output_lines(text: str) -> str:
    """highlight key markers using the shared khimaros-oled vhs palette."""
    out: list[str] = []
    for line in text.splitlines():
        esc = html.escape(line)
        if line.startswith("* "):
            out.append(f'<span class="ok">*</span>{esc[1:]}')
        elif line.startswith("(* ="):
            out.append(f'<span class="muted">{esc}</span>')
        elif line.startswith("[dry-run]"):
            out.append(f'<span class="warn">{esc}</span>')
        elif line.startswith("  ") and ":" in line:
            key, val = line.split(":", 1)
            out.append(f'<span class="muted">{html.escape(key)}:</span>{html.escape(val)}')
        else:
            out.append(esc)
    return "\n".join(out)


def render_html(blocks: list[tuple[str, str]]) -> str:
    """build a 1280x800 dark OLED terminal page matching vhs-theme.tape tokens."""
    rendered_blocks: list[str] = []
    for cmd, out in blocks:
        parts = cmd.split(" ", 1)
        head = html.escape(parts[0])
        rest = html.escape(parts[1]) if len(parts) > 1 else ""
        rendered_blocks.append(
            f'<div class="block">'
            f'<div class="cmd"><span class="prompt">$</span> '
            f'<span class="bin">{head}</span> {rest}</div>'
            f'<pre class="out">{format_output_lines(out)}</pre>'
            f"</div>"
        )
    body = "\n".join(rendered_blocks)
    return f"""<!doctype html>
<html>
<head>
<meta charset="utf-8">
<style>
  * {{ box-sizing: border-box; margin: 0; padding: 0; }}
  html, body {{
    width: {WIDTH}px;
    height: {HEIGHT}px;
    overflow: hidden;
    background: #09090b;
    color: #ececee;
    font-family: ui-monospace, "SFMono-Regular", "JetBrains Mono", Menlo, Consolas, monospace;
    -webkit-font-smoothing: antialiased;
  }}
  .stage {{
    width: 100%;
    height: 100%;
    padding: 26px;
    display: flex;
    align-items: stretch;
    justify-content: center;
    background: #09090b;
  }}
  .terminal {{
    width: 100%;
    height: 100%;
    background: #09090b;
    border: 1px solid #232329;
    border-radius: 14px;
    display: flex;
    flex-direction: column;
    overflow: hidden;
  }}
  .bar {{
    height: 42px;
    background: #121215;
    border-bottom: 1px solid #232329;
    padding: 0 18px;
    display: flex;
    align-items: center;
    gap: 8px;
    flex-shrink: 0;
  }}
  .dot {{ width: 12px; height: 12px; border-radius: 999px; }}
  .dot.r {{ background: #f87171; }}
  .dot.y {{ background: #fbbf24; }}
  .dot.g {{ background: #4ade80; }}
  .title {{
    margin-left: 10px;
    font-size: 13px;
    color: #8b8b92;
    letter-spacing: 0.02em;
  }}
  .pane {{
    padding: 26px 30px;
    font-size: 16.5px;
    line-height: 1.48;
    flex: 1;
    display: flex;
    flex-direction: column;
    justify-content: space-between;
  }}
  .cmd {{ font-weight: 600; margin-bottom: 4px; }}
  .prompt {{ color: #4ade80; }}
  .bin {{ color: #60a5fa; }}
  .out {{
    font-family: inherit;
    font-size: inherit;
    line-height: inherit;
    white-space: pre;
    color: #ececee;
  }}
  .ok {{ color: #4ade80; font-weight: 700; }}
  .warn {{ color: #fbbf24; }}
  .muted {{ color: #8b8b92; }}
</style>
</head>
<body>
  <div class="stage">
    <div class="terminal">
      <div class="bar">
        <span class="dot r"></span>
        <span class="dot y"></span>
        <span class="dot g"></span>
        <span class="title">reap -- github/gitlab/gitea/web release manager</span>
      </div>
      <div class="pane">
        {body}
      </div>
    </div>
  </div>
</body>
</html>
"""


def render_png(html_doc: str, out_png: pathlib.Path) -> None:
    browser = find_browser()
    out_png.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory() as td:
        html_path = pathlib.Path(td) / "hero.html"
        html_path.write_text(html_doc, encoding="utf-8")
        subprocess.run(
            [
                browser,
                "--headless=new",
                "--disable-gpu",
                "--hide-scrollbars",
                "--force-device-scale-factor=1",
                f"--window-size={WIDTH},{HEIGHT}",
                f"--screenshot={out_png}",
                html_path.as_uri(),
            ],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            check=True,
        )
    optipng = shutil.which("optipng")
    if optipng:
        subprocess.run(
            [optipng, "-quiet", "-o2", str(out_png)],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            check=False,
        )


def main() -> int:
    reap_bin = find_reap_binary()
    httpd, base_url = start_mock_server()
    try:
        blocks = capture_transcript(reap_bin, base_url)
    finally:
        httpd.shutdown()
        httpd.server_close()
    render_png(render_html(blocks), OUT_PNG)
    size = OUT_PNG.stat().st_size
    print(f"wrote {OUT_PNG.relative_to(ROOT)} ({size} bytes)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
