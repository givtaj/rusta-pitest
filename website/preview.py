"""Serve the review copy only on this computer."""
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path


class PreviewHandler(SimpleHTTPRequestHandler):
    def list_directory(self, path):
        self.send_error(404)
        return None

    def log_message(self, format, *args):
        pass


if __name__ == "__main__":
    directory = Path(__file__).resolve().parent / "dist"
    handler = partial(PreviewHandler, directory=directory)
    with ThreadingHTTPServer(("127.0.0.1", 43879), handler) as server:
        print("Private preview at http://127.0.0.1:43879/", flush=True)
        try:
            server.serve_forever()
        except KeyboardInterrupt:
            pass
