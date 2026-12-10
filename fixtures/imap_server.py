"""Serve the Phase 0 IMAP fixture on loopback with a disposable login."""

import argparse
from pathlib import Path
from socketserver import StreamRequestHandler, TCPServer


class FixtureSession(StreamRequestHandler):
    def respond(self, response):
        self.wfile.write(f"{response}\r\n".encode())

    def handle(self):
        self.request.settimeout(5)
        self.respond("* OK TheMailMan fixture ready")
        authenticated = False

        for raw in self.rfile:
            tag, _, command = raw.decode("utf-8", errors="replace").strip().partition(" ")
            if command == "LOGIN fixture fixture":
                authenticated = True
                self.respond(f"{tag} OK LOGIN completed")
            elif command == 'LIST "" "*"' and authenticated:
                for folder in self.server.folders:
                    escaped = folder.replace("\\", "\\\\").replace('"', '\\"')
                    self.respond(f'* LIST () "/" "{escaped}"')
                self.respond(f"{tag} OK LIST completed")
            elif command == "LOGOUT":
                self.respond("* BYE Closing fixture session")
                self.respond(f"{tag} OK LOGOUT completed")
                return
            else:
                self.respond(f"{tag} BAD Unsupported command or login")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--port", type=int, default=1143)
    args = parser.parse_args()

    folders = Path(__file__).with_name("folders.txt").read_text(encoding="utf-8")
    with TCPServer(("127.0.0.1", args.port), FixtureSession) as server:
        server.folders = [line.strip() for line in folders.splitlines() if line.strip()]
        print(f"Fixture IMAP ready on {server.server_address[1]}", flush=True)
        server.serve_forever()
