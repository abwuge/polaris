#!/usr/bin/env python3
"""Serve the static Polaris web bundle with pre-compressed assets.

Python's built-in http.server ignores sibling .br/.gz files, which makes
the browser download the raw 9MB wasm during local testing. This handler
serves .br or .gz when the client advertises support, matching typical
static hosts/CDNs.
"""

from __future__ import annotations

import argparse
import mimetypes
import os
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path


class CompressedStaticHandler(SimpleHTTPRequestHandler):
    extensions_map = {
        **SimpleHTTPRequestHandler.extensions_map,
        ".wasm": "application/wasm",
        ".js": "text/javascript",
    }

    def end_headers(self) -> None:
        self.send_header("Access-Control-Allow-Origin", "*")
        super().end_headers()

    def send_head(self):
        path = Path(self.translate_path(self.path))
        if path.is_dir():
            path = path / "index.html"

        if not path.exists():
            return super().send_head()

        encoding, encoded_path = self._best_encoding(path)
        serve_path = encoded_path if encoded_path else path

        try:
            f = serve_path.open("rb")
        except OSError:
            self.send_error(404, "File not found")
            return None

        ctype = self.guess_type(str(path))
        fs = serve_path.stat()
        self.send_response(200)
        self.send_header("Content-type", ctype)
        self.send_header("Content-Length", str(fs.st_size))
        self.send_header("Last-Modified", self.date_time_string(fs.st_mtime))
        self.send_header("Vary", "Accept-Encoding")
        if encoding:
            self.send_header("Content-Encoding", encoding)

        if path.name == "index.html":
            self.send_header("Cache-Control", "no-cache")
        else:
            self.send_header("Cache-Control", "public, max-age=31536000, immutable")

        self.end_headers()
        return f

    def _best_encoding(self, path: Path) -> tuple[str | None, Path | None]:
        accept = self.headers.get("Accept-Encoding", "")
        encodings = {part.split(";", 1)[0].strip() for part in accept.split(",")}
        if "br" in encodings and path.with_suffix(path.suffix + ".br").exists():
            return "br", path.with_suffix(path.suffix + ".br")
        if "gzip" in encodings and path.with_suffix(path.suffix + ".gz").exists():
            return "gzip", path.with_suffix(path.suffix + ".gz")
        return None, None


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--directory", default="crates/polaris-web/web")
    parser.add_argument("--bind", default="0.0.0.0")
    parser.add_argument("--port", type=int, default=5173)
    args = parser.parse_args()

    os.chdir(args.directory)
    mimetypes.add_type("application/wasm", ".wasm")
    mimetypes.add_type("text/javascript", ".js")

    server = ThreadingHTTPServer((args.bind, args.port), CompressedStaticHandler)
    print(f"Serving {args.directory} on http://{args.bind}:{args.port}/")
    server.serve_forever()


if __name__ == "__main__":
    main()
