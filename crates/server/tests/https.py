"""Disposable HTTPS checks. No real credentials, provider traffic or delivery."""

import asyncio
import importlib.util
import json
import os
from pathlib import Path
import socket
import sqlite3
import ssl
import subprocess
import sys
import tempfile
from unittest.mock import patch

import uvicorn
from uvicorn.protocols.http.h11_impl import H11Protocol
from uvicorn.server import ServerState

src = Path(__file__).resolve().parents[1] / "src/gateway.py"
spec = importlib.util.spec_from_file_location("gateway", src)
gateway = importlib.util.module_from_spec(spec)
spec.loader.exec_module(gateway)
exe = str(Path(sys.argv[1]).resolve())
tcp = "--localhost" in sys.argv


def mailbox(path, user):
    with sqlite3.connect(path) as db:
        db.execute(
            "CREATE TABLE local_account(id INTEGER PRIMARY KEY, provider TEXT, username TEXT)"
        )
        db.execute("INSERT INTO local_account VALUES(1,'icloud',?)", (user,))
    gateway.worker(exe, path, "initialize")
    with sqlite3.connect(path) as db:
        db.execute("INSERT INTO local_folders VALUES ('INBOX',42)")
        for uid in (1, 2, 3):
            db.execute(
                """INSERT INTO local_messages(folder,uid_validity,uid,subject,sender,
                sent_date,body,flags,body_html) VALUES ('INBOX',42,?,'Café','a@example.test',
                'today',?,'','<p>Hi</p>')""",
                (uid, user),
            )


async def check(root):
    cert, tls_key = root / "cert.pem", root / "tls.pem"
    subprocess.run(
        [
            "openssl",
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-keyout",
            tls_key,
            "-out",
            cert,
            "-days",
            "1",
            "-subj",
            "/CN=localhost",
            "-addext",
            "subjectAltName=DNS:localhost,IP:127.0.0.1",
        ],
        check=True,
        capture_output=True,
    )
    # Only this disposable test process and its children see the scripted transport.
    fake = root / "openssl"
    fake.write_bytes(Path(__file__).with_name("imap_peer.py").read_bytes())
    fake.chmod(0o700)
    os.environ["PATH"] = str(root) + os.pathsep + os.environ["PATH"]
    client = ssl.create_default_context(cafile=str(cert))
    data, key = root / "data", root / "key"

    def admin(*args):
        return subprocess.check_output(
            [exe, "--data", data, "--key", key, *args], text=True
        ).strip()

    admin("init")
    try:
        gateway.Gateway(exe, data, os.urandom(32))
        raise AssertionError("Wrong vault key accepted")
    except gateway.Problem:
        pass
    token = admin("device", "phone")
    second = admin("device", "other")
    for name in ("alpha", "beta"):
        mailbox(root / name, name + "@example.test")
        admin("register", name, root / name)

    process = None

    async def start():
        nonlocal process
        if tcp:
            with socket.socket() as sock:
                sock.bind(("127.0.0.1", 0))
                port = sock.getsockname()[1]
            process = subprocess.Popen(
                [
                    exe,
                    "--data",
                    data,
                    "--key",
                    key,
                    "serve",
                    "--cert",
                    cert,
                    "--tls-key",
                    tls_key,
                    "--port",
                    str(port),
                ]
            )
            for _ in range(100):
                if process.poll() is not None:
                    raise RuntimeError("Server stopped")
                try:
                    reader, writer = await asyncio.open_connection(
                        "127.0.0.1", port, ssl=client
                    )
                    writer.close()
                    await writer.wait_closed()
                    return port
                except ConnectionRefusedError:
                    await asyncio.sleep(0.05)
            raise RuntimeError("Server did not start")
        app = gateway.Gateway(exe, data, key.read_bytes())
        config = uvicorn.Config(
            app,
            ssl_certfile=str(cert),
            ssl_keyfile=str(tls_key),
            proxy_headers=False,
            access_log=False,
            ws="none",
            lifespan="off",
            http="h11",
        )
        config.load()
        return config

    def stop():
        nonlocal process
        if process:
            process.terminate()
            process.wait(timeout=8)
            process = None
        elif not tcp:
            server.app.db.close()

    async def request(path="", status=200, auth=token, method="GET", payload=None):
        if tcp:
            reader, writer = await asyncio.open_connection(
                "127.0.0.1", server, ssl=client
            )
        else:
            left, right = socket.socketpair()
            left.setblocking(False)
            right.setblocking(False)
            loop = asyncio.get_running_loop()
            _, pair = await asyncio.gather(
                loop.connect_accepted_socket(
                    lambda: H11Protocol(server, ServerState(), {}), left, ssl=server.ssl
                ),
                asyncio.open_connection(
                    sock=right, ssl=client, server_hostname="localhost"
                ),
            )
            reader, writer = pair
        content = b"" if payload is None else json.dumps(payload).encode()
        headers = (
            f"{method} /v1/accounts{path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n"
            f"Content-Type: application/json\r\nContent-Length: {len(content)}\r\n"
        )
        if auth:
            headers += f"Authorization: Bearer {auth}\r\n"
        writer.write((headers + "\r\n").encode() + content)
        response = await reader.read()
        writer.close()
        await writer.wait_closed()
        head, body = response.split(b"\r\n\r\n", 1)
        assert int(head.split()[1]) == status, (path, head, body)
        assert b"cache-control: no-store" in head.lower()
        if b"transfer-encoding: chunked" in head.lower():
            chunks = []
            while body:
                size, body = body.split(b"\r\n", 1)
                size = int(size, 16)
                if not size:
                    break
                chunks.append(body[:size])
                body = body[size + 2 :]
            body = b"".join(chunks)
        return json.loads(body)

    server = await start()
    try:
        await request(status=401, auth=None)
        await request(status=401, auth="x" * 43)
        accounts = await request()
        assert [r["id"] for r in accounts["items"]] == ["alpha", "beta"]
        assert set(accounts["items"][0]) == {"id", "username"}
        assert (await request("/alpha/folders"))["items"][0]["count"] == 3
        page = await request("/alpha/messages?folder=INBOX&limit=2")
        assert [m["uid"] for m in page["items"]] == [3, 2] and page["next_offset"] == 2
        page = await request("/alpha/messages?folder=INBOX&limit=2&offset=2")
        assert page["items"][0]["uid"] == 1 and page["next_offset"] is None
        await request("/alpha/messages?folder=INBOX&limit=101", 400)
        await request("/alpha/messages?folder=INBOX&folder=other", 400)
        await request("/missing/status", 404)
        detail = await request("/alpha/detail?folder=INBOX&uid=2&validity=42")
        assert detail["html"] == "<p>Hi</p>" and detail["body"] == "alpha@example.test"
        await request("/alpha/detail?folder=INBOX&uid=2&validity=41", 404)
        assert len((await request("/alpha/search?q=alpha"))["items"]) == 3
        assert not (await request("/beta/search?q=alpha"))["items"]
        assert (await request("/alpha/changes?after=0&limit=1"))["more"]
        cursor = (await request("/alpha/status"))["cursor"]
        with sqlite3.connect(root / "alpha") as db:
            db.execute("UPDATE local_messages SET flags='seen' WHERE uid=2")
            db.execute("DELETE FROM local_messages WHERE uid=1")
        changes = await request(f"/alpha/changes?after={cursor}")
        assert [i["kind"] for i in changes["items"]] == ["flags", "removed"]
        await request("/alpha/send", 405)
        msg = dict(
            subject="Test",
            to="other@example.test",
            body="Hello",
            **{"from": "alpha@example.test"},
        )
        await request("/beta/send", 400, method="POST", payload=msg)
        await request("/alpha/send", 409, method="POST", payload=msg)
        await request("/alpha/sync", 409, method="POST")
        app = gateway.Gateway(exe, data, key.read_bytes())
        app.password("alpha", "dummy-credential-only")
        record = app.account("alpha")
        sealed = record["secret"]
        assert b"dummy-credential-only" not in (data / "service.sqlite3").read_bytes()
        assert token.encode() not in (data / "service.sqlite3").read_bytes()
        for name, blob in [
            ("beta", sealed),
            ("alpha", sealed[:-1] + bytes([sealed[-1] ^ 1])),
        ]:
            try:
                app.vault.open(gateway.binding(app.account(name)), blob)
                raise AssertionError("Invalid credential accepted")
            except gateway.Problem:
                pass
        app.db.close()
        admin("revoke", "phone")
        await request(status=401)
        stop()
        server = await start()
        await request(status=401)
        assert (await request("/alpha/status", auth=second))["cursor"] == changes[
            "cursor"
        ]
        sync = await request("/alpha/sync", auth=second, method="POST")
        assert sync["revision"] == 1 and sync["cursor"] > changes["cursor"]
        assert (await request("/alpha/search?q=restored", auth=second))["items"][0][
            "uid"
        ] == 4
        stop()
        server = await start()
        again = await request("/alpha/sync", auth=second, method="POST")
        assert again["revision"] == 2 and again["cursor"] == sync["cursor"]
        if not tcp:
            server.app.interval = 60
            poll = asyncio.create_task(server.app.periodic())
            try:
                for _ in range(80):
                    if (await request("/alpha/status", auth=second))["revision"] == 3:
                        break
                    await asyncio.sleep(0.05)
                else:
                    raise AssertionError("Scheduled sync did not finish")
                while server.app.busy:
                    await asyncio.sleep(0.01)
            finally:
                poll.cancel()
                await asyncio.gather(poll, return_exceptions=True)
            original = gateway.worker
            calls = []

            def fixture(exe, path, op, *args):
                if op == "send":
                    assert args[:3] == (
                        "icloud",
                        "alpha@example.test",
                        "dummy-credential-only",
                    )
                    calls.append(op)
                    return []
                return original(exe, path, op, *args)

            with patch.object(gateway, "worker", fixture):
                await request("/alpha/send", auth=second, method="POST", payload=msg)
            assert calls == ["send"]
        print(
            "PASS: HTTPS, device revocation, account isolation, paging, detail, search, changes, vault, restart"
        )
    finally:
        stop()


if __name__ == "__main__":
    os.umask(0o077)
    with tempfile.TemporaryDirectory() as tmp:
        asyncio.run(asyncio.wait_for(check(Path(tmp)), timeout=45))
