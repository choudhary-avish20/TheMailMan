"""Local HTTPS transport and administration for the Rust mailbox worker."""

import argparse
import asyncio
import contextlib
import ctypes as ct
import ctypes.util
import getpass
import hashlib
import hmac
import json
import os
from pathlib import Path
import re
import secrets
import sqlite3
import subprocess
import sys
from urllib.parse import parse_qs
import warnings

MAX_BODY = 1024 * 1024
IDENTIFIER = re.compile(r"[a-zA-Z0-9_-]{1,48}")


class Problem(Exception):
    def __init__(self, status, message):
        self.status, self.message = status, message


def require(condition):
    if not condition:
        raise Problem(400, "invalid_request")


class Vault:
    """Use libsodium secretbox with a new nonce per write and bind each sealed record."""

    def __init__(self, key):
        if len(key) != 32:
            raise ValueError("Expected a 32-byte vault key")
        self.key = key
        lib = ctypes.util.find_library("sodium")
        if not lib:
            lib = next(
                (
                    p
                    for p in (
                        "/opt/homebrew/lib/libsodium.dylib",
                        "/usr/local/lib/libsodium.dylib",
                    )
                    if Path(p).is_file()
                ),
                None,
            )
        if not lib:
            raise RuntimeError("Install libsodium to use the vault")
        self.lib = ct.CDLL(lib)
        if self.lib.sodium_init() < 0:
            raise RuntimeError("Cannot initialize libsodium")
        for fn in (self.lib.crypto_secretbox_easy, self.lib.crypto_secretbox_open_easy):
            fn.argtypes = [
                ct.c_void_p,
                ct.c_char_p,
                ct.c_ulonglong,
                ct.c_char_p,
                ct.c_char_p,
            ]
            fn.restype = ct.c_int

    def seal(self, binding, password):
        data = json.dumps([binding, password]).encode()
        nonce = secrets.token_bytes(24)
        out = ct.create_string_buffer(len(data) + 16)
        if self.lib.crypto_secretbox_easy(out, data, len(data), nonce, self.key):
            raise RuntimeError("Could not encrypt credential")
        return nonce + out.raw

    def open(self, binding, sealed):
        if not sealed or len(sealed) <= 40:
            raise Problem(409, "credential_required")
        nonce, ciphertext = sealed[:24], sealed[24:]
        out = ct.create_string_buffer(len(ciphertext) - 16)
        if self.lib.crypto_secretbox_open_easy(
            out, ciphertext, len(ciphertext), nonce, self.key
        ):
            raise Problem(409, "credential_unavailable")
        expected, password = json.loads(out.raw)
        if expected != binding:
            raise Problem(409, "credential_mismatch")
        return password


def worker(exe, path, *args):
    data = "\0".join(map(str, args)).encode()
    result = subprocess.run([exe, "--worker", path], input=data, capture_output=True)
    if result.returncode:
        if result.returncode == 3:
            raise Problem(502, "accepted_sent_copy_failed_do_not_resend")
        if args[0] == "send":
            raise Problem(502, "submission_uncertain_check_before_retry")
        raise Problem(502, "mailbox_operation_failed")
    if args[0] in ("sync", "send"):
        return []
    lines = result.stdout.decode().rstrip("\n").split("\n") if result.stdout else []
    if args[0] == "initialize":
        return lines
    return [json.loads(line) for line in lines]


def identifier(value):
    require(IDENTIFIER.fullmatch(value))
    return value


def number(value, low=0, high=2**32 - 1):
    require(re.fullmatch("[0-9]{1,19}", value))
    result = int(value)
    require(low <= result <= high)
    return result


def binding(row):
    return [row[k] for k in ("id", "path", "provider", "username")]


class Gateway:
    def __init__(self, exe, directory, key):
        self.exe = exe
        self.db = sqlite3.connect(directory / "service.sqlite3")
        self.db.row_factory = sqlite3.Row
        self.db.executescript(
            """
            CREATE TABLE IF NOT EXISTS vault_check(id INTEGER PRIMARY KEY, proof BLOB NOT NULL);
            CREATE TABLE IF NOT EXISTS devices(id TEXT PRIMARY KEY, digest BLOB NOT NULL);
            CREATE TABLE IF NOT EXISTS accounts(id TEXT PRIMARY KEY, path TEXT UNIQUE NOT NULL,
              provider TEXT NOT NULL, username TEXT NOT NULL, secret BLOB, sent TEXT NOT NULL);
        """
        )
        self.vault = Vault(key)
        with self.db:
            self.db.execute(
                "INSERT OR IGNORE INTO vault_check VALUES(1,?)",
                (self.vault.seal("registry", "ok"),),
            )
            proof = self.db.execute(
                "SELECT proof FROM vault_check WHERE id=1"
            ).fetchone()[0]
            if self.vault.open("registry", proof) != "ok":
                raise Problem(409, "invalid_vault_key")
        self.interval = 0
        self.busy = set()
        self.slots = asyncio.Semaphore(6)

    def device(self, name):
        token = secrets.token_urlsafe(32)
        with self.db:
            self.db.execute(
                "INSERT INTO devices VALUES (?,?)",
                (identifier(name), hashlib.sha256(token.encode()).digest()),
            )
        return token

    def revoke(self, name):
        with self.db:
            self.db.execute("DELETE FROM devices WHERE id=?", (identifier(name),))

    def register(self, name, path, sent):
        name = identifier(name)
        path = str(path.resolve(strict=True))
        provider, username = worker(self.exe, path, "initialize")
        require(sent.isascii() and all(32 <= ord(c) < 127 for c in sent))
        with self.db:
            self.db.execute(
                "INSERT INTO accounts VALUES (?,?,?,?,NULL,?)",
                (name, path, provider, username, sent),
            )

    def account(self, name):
        row = self.db.execute(
            "SELECT * FROM accounts WHERE id=?", (identifier(name),)
        ).fetchone()
        if not row:
            raise Problem(404, "account_not_found")
        return row

    def password(self, name, value):
        require(value and "\0" not in value)
        row = self.account(name)
        sealed = self.vault.seal(binding(row), value)
        with self.db:
            self.db.execute("UPDATE accounts SET secret=? WHERE id=?", (sealed, name))

    def authorize(self, headers):
        values = [v for k, v in headers if k.lower() == b"authorization"]
        if len(values) == 1 and re.fullmatch(rb"Bearer [A-Za-z0-9_-]{43}", values[0]):
            digest = hashlib.sha256(values[0][7:]).digest()
            if any(
                hmac.compare_digest(digest, row[0])
                for row in self.db.execute("SELECT digest FROM devices")
            ):
                return
        raise Problem(401, "invalid_device")

    async def periodic(self):
        while True:
            rows = self.db.execute(
                "SELECT id FROM accounts WHERE secret IS NOT NULL"
            ).fetchall()
            for item in rows:
                name = item["id"]
                if name in self.busy:
                    continue
                self.busy.add(name)
                try:
                    row = self.account(name)
                    password = self.vault.open(binding(row), row["secret"])
                    async with self.slots:
                        await asyncio.to_thread(
                            worker,
                            self.exe,
                            row["path"],
                            "sync",
                            row["provider"],
                            row["username"],
                            password,
                        )
                except Exception:
                    print(f"Scheduled sync failed for {name}", file=sys.stderr)
                finally:
                    self.busy.discard(name)
            await asyncio.sleep(self.interval)

    async def lifespan(self, receive, send):
        await receive()
        task = asyncio.create_task(self.periodic()) if self.interval else None
        await send({"type": "lifespan.startup.complete"})
        await receive()
        if task:
            task.cancel()
            with contextlib.suppress(asyncio.CancelledError):
                await task
        self.db.close()
        await send({"type": "lifespan.shutdown.complete"})

    async def route(self, scope, receive):
        if scope["scheme"] != "https":
            raise Problem(400, "https_required")
        self.authorize(scope["headers"])
        method = scope["method"]
        path = scope["path"]
        if method == "GET" and path == "/v1/accounts":
            return 200, {
                "items": [
                    dict(row)
                    for row in self.db.execute(
                        "SELECT id,username FROM accounts ORDER BY id"
                    )
                ]
            }
        match = re.fullmatch(r"/v1/accounts/([A-Za-z0-9_-]{1,48})/([a-z]+)", path)
        if not match:
            raise Problem(404, "not_found")
        name, op = match.groups()
        row = self.account(name)
        write = op in ("send", "sync")
        if op not in (
            "folders",
            "messages",
            "detail",
            "search",
            "status",
            "changes",
            "send",
            "sync",
        ):
            raise Problem(404, "not_found")
        if method != ("POST" if write else "GET"):
            raise Problem(405, "method_not_allowed")
        qs = parse_qs(
            scope["query_string"].decode("ascii"),
            strict_parsing=True,
            keep_blank_values=True,
            errors="strict",
            max_num_fields=5,
        )
        require(all(len(v) == 1 and "\0" not in v[0] for v in qs.values()))
        params = {k: v[0] for k, v in qs.items()}

        async def call(*args):
            async with self.slots:
                self.authorize(scope["headers"])
                return await asyncio.to_thread(worker, self.exe, row["path"], *args)

        if write:
            require(not params)
            extra = []
            data = bytearray()
            async with asyncio.timeout(15):
                while True:
                    event = await receive()
                    require(event["type"] == "http.request")
                    data.extend(event.get("body", b""))
                    if len(data) > MAX_BODY:
                        raise Problem(413, "body_too_large")
                    if not event.get("more_body"):
                        break
            if op == "send":
                require(
                    dict(scope["headers"]).get(b"content-type", b"").split(b";")[0]
                    == b"application/json"
                )
                message = json.loads(data)
                require(
                    isinstance(message, dict)
                    and set(message) == {"from", "to", "subject", "body"}
                )
                extra = [message[k] for k in ("from", "to", "subject", "body")]
                require(
                    all(
                        isinstance(v, str) and v.strip() and "\0" not in v
                        for v in extra
                    )
                )
                require(
                    all(
                        len(v) <= 998
                        and not any(ord(c) < 32 or ord(c) == 127 for c in v)
                        for v in extra[:3]
                    )
                )
                sender = row["username"]
                if row["provider"] == "icloud" and "@" not in sender:
                    sender += "@icloud.com"
                require(extra[0] == sender)
                extra.append(row["sent"])
            else:
                require(not data)
            if name in self.busy:
                raise Problem(409, "account_busy")
            password = self.vault.open(binding(row), row["secret"])
            self.busy.add(name)
            try:
                await call(op, row["provider"], row["username"], password, *extra)
                if op == "send":
                    return 200, {"accepted": True}
                return 200, (await call("status"))[0]
            finally:
                self.busy.discard(name)

        if op in ("status", "folders"):
            require(not params)
            records = await call(op)
            return 200, records[0] if op == "status" else {"items": records}
        if op == "detail":
            require(set(params) == {"folder", "validity", "uid"})
            rows = await call(
                op,
                params["folder"],
                number(params["validity"], 1),
                number(params["uid"], 1),
            )
            if not rows:
                raise Problem(404, "message_not_found")
            return 200, rows[0]
        limit = number(params.pop("limit", "25"), 1, 100)
        if op == "changes":
            after = number(params.pop("after", "0"), 0, 2**63 - 1)
            require(not params)
            rows = await call(op, after, limit + 1)
            return 200, {
                "items": rows[:limit],
                "more": len(rows) > limit,
                "cursor": rows[:limit][-1]["cursor"] if rows else after,
            }
        offset = number(params.pop("offset", "0"))
        key = "q" if op == "search" else "folder"
        require(set(params) == {key} and 0 < len(params[key]) <= 1024)
        if op == "search":
            require(any(c.isalnum() for c in params[key]))
        rows = await call(op, params[key], limit + 1, offset)
        return 200, {
            "items": rows[:limit],
            "next_offset": offset + limit if len(rows) > limit else None,
        }

    async def __call__(self, scope, receive, send):
        if scope["type"] == "lifespan":
            return await self.lifespan(receive, send)
        try:
            status, response = await self.route(scope, receive)
        except Problem as error:
            status, response = error.status, {"error": error.message}
        except (ValueError, TimeoutError, RecursionError):
            status, response = 400, {"error": "invalid_request"}
        except Exception:
            status, response = 500, {"error": "internal_error"}
        headers = [
            (b"content-type", b"application/json"),
            (b"cache-control", b"no-store"),
            (b"x-content-type-options", b"nosniff"),
        ]
        if status == 401:
            headers.append((b"www-authenticate", b"Bearer"))
        await send(
            {"type": "http.response.start", "status": status, "headers": headers}
        )
        await send(
            {"type": "http.response.body", "body": json.dumps(response).encode()}
        )


def main():
    os.umask(0o077)
    exe = sys.argv[1]
    parser = argparse.ArgumentParser(prog="mailman-server")
    parser.add_argument("--data", type=Path, default=Path.home() / ".mailman/server")
    parser.add_argument(
        "--key", type=Path, default=Path.home() / ".mailman-keys/server.key"
    )
    commands = parser.add_subparsers(dest="op", required=True)
    commands.add_parser("init")
    for op in ("device", "revoke", "password"):
        commands.add_parser(op).add_argument("name")
    register = commands.add_parser("register")
    register.add_argument("name")
    register.add_argument("path", type=Path)
    register.add_argument("--sent-folder", default="")
    serve = commands.add_parser("serve")
    serve.add_argument("--cert", required=True)
    serve.add_argument("--tls-key", required=True)
    serve.add_argument(
        "--sync-seconds",
        type=int,
        default=0,
        help="Sync on startup and after each interval (minimum 60 seconds, default off)",
    )
    serve.add_argument("--port", type=int, default=8443)
    args = parser.parse_args(sys.argv[2:])
    directory = args.data.resolve()
    key = args.key.resolve()
    if key.is_relative_to(directory):
        raise SystemExit("Keep the vault key outside the data directory")
    if args.op == "init":
        directory.mkdir(mode=0o700, parents=True, exist_ok=True)
        key.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        if not key.exists():
            if (directory / "service.sqlite3").exists():
                raise SystemExit("Existing registry requires its original vault key")
            with key.open("xb") as out:
                out.write(secrets.token_bytes(32))
    if not key.is_file() or not directory.is_dir():
        raise SystemExit("Run init first")
    if key.stat().st_mode & 0o077 or directory.stat().st_mode & 0o077:
        raise SystemExit("Use a private data directory (700) and vault key (600)")
    api = Gateway(exe, directory, key.read_bytes())
    if args.op == "device":
        print(api.device(args.name))
    elif args.op == "revoke":
        api.revoke(args.name)
    elif args.op == "register":
        api.register(args.name, args.path, args.sent_folder)
    elif args.op == "password":
        warnings.simplefilter("error", getpass.GetPassWarning)
        api.password(args.name, getpass.getpass("App-specific password: "))
    elif args.op == "serve":
        import uvicorn

        if args.sync_seconds and args.sync_seconds < 60:
            parser.error("Use zero or at least 60 seconds for --sync-seconds")
        api.interval = args.sync_seconds
        uvicorn.run(
            api,
            host="127.0.0.1",
            port=args.port,
            ssl_certfile=args.cert,
            ssl_keyfile=args.tls_key,
            access_log=False,
            proxy_headers=False,
            lifespan="on",
            ws="none",
            http="h11",
            limit_concurrency=32,
        )


if __name__ == "__main__":
    try:
        main()
    except Problem as error:
        sys.exit(error.message)
    except sqlite3.IntegrityError:
        sys.exit("Device or mailbox already registered")
