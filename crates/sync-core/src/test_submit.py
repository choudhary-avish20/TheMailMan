"""Exercise the real smtplib client over private sockets without network delivery."""

from contextlib import redirect_stderr
from io import StringIO
from concurrent.futures import ThreadPoolExecutor
from email import policy
from email.parser import BytesParser
from pathlib import Path
import socket
import ssl
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import submit


class SubmissionTests(unittest.TestCase):
    sender = "me@example.test"
    recipient = "you@example.test"

    @classmethod
    def setUpClass(cls):
        directory = tempfile.TemporaryDirectory()
        cls.addClassCleanup(directory.cleanup)
        cert = Path(directory.name) / "cert.pem"
        key = Path(directory.name) / "key.pem"
        subprocess.run(
            [
                "openssl",
                "req",
                "-x509",
                "-newkey",
                "rsa:2048",
                "-nodes",
                "-keyout",
                key,
                "-out",
                cert,
                "-days",
                "1",
                "-subj",
                "/CN=smtp.test",
                "-addext",
                "subjectAltName=DNS:smtp.test",
            ],
            check=True,
            capture_output=True,
        )
        cls.server = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        cls.server.load_cert_chain(cert, key)
        cls.client = ssl.create_default_context(cafile=str(cert))

    def peer(self, sock, port, disconnect):
        def read():
            line = bytearray()
            while not line.endswith(b"\r\n"):
                byte = sock.recv(1)
                if not byte:
                    raise EOFError("SMTP disconnected")
                line.extend(byte)
            return bytes(line)

        def expect(prefix, reply):
            self.assertTrue(read().lower().startswith(prefix))
            sock.sendall(reply + b"\r\n")

        try:
            if port == 587:
                sock.sendall(b"220 fixture\r\n")
                expect(b"ehlo ", b"250-fixture\r\n250 STARTTLS")
                expect(b"starttls", b"220 go")
            sock = self.server.wrap_socket(sock, server_side=True)
            if port == 465:
                sock.sendall(b"220 fixture\r\n")
            expect(b"ehlo ", b"250-fixture\r\n250 AUTH PLAIN")
            expect(b"auth plain ", b"235 authenticated")
            expect(b"mail from:<me@example.test>", b"250 ok")
            expect(b"rcpt to:<you@example.test>", b"250 ok")
            expect(b"data", b"354 ready")
            data = bytearray()
            while (line := read()) != b".\r\n":
                data.extend(line[1:] if line.startswith(b"..") else line)
            sock.sendall(b"250 2.0.0 queued as TEST123 private@example.test\r\n")
            if not disconnect:
                expect(b"quit", b"221 bye")
            return bytes(data)
        finally:
            sock.close()

    def deliver(
        self,
        port,
        folder="",
        status="OK",
        existing=False,
        disconnect=False,
        search="OK",
    ):
        client, server = socket.socketpair()
        client.settimeout(5)
        server.settimeout(5)
        with (
            ThreadPoolExecutor(1) as pool,
            patch("socket.create_connection", return_value=client),
            patch.object(
                submit.ssl, "create_default_context", return_value=self.client
            ),
            patch.object(submit.imaplib, "IMAP4_SSL") as imap,
        ):
            future = pool.submit(self.peer, server, port, disconnect)
            mailbox = imap.return_value.__enter__.return_value
            mailbox.select.return_value = ("OK", [])
            mailbox.uid.return_value = (search, [b"12" if existing else b""])
            append = mailbox.append
            append.return_value = (status, [])
            log = StringIO()
            with redirect_stderr(log):
                result = submit.submit(
                    "smtp.test",
                    port,
                    "imap.test",
                    self.sender,
                    self.recipient,
                    "Café",
                    folder,
                    "dummy",
                    ".Hello\nWorld",
                )
            data = future.result()
            message = BytesParser(policy=policy.default).parsebytes(data)
            self.assertEqual(str(message["From"]), self.sender)
            self.assertEqual(str(message["To"]), self.recipient)
            self.assertEqual(message["Subject"], "Café")
            self.assertEqual(message.get_content().splitlines(), [".Hello", "World"])
            receipt = log.getvalue()
            self.assertIn("SMTP DATA: 250 2.0.0 queue-id=TEST123", receipt)
            self.assertIn(str(message["Message-ID"]), receipt)
            self.assertIn("QUIT unconfirmed" if disconnect else "QUIT: 221", receipt)
            for secret in ("dummy", "private@example.test", self.recipient, "Hello"):
                self.assertNotIn(secret, receipt)
            if folder:
                mailbox.select.assert_called_once_with('"Sent Messages"', readonly=True)
                mailbox.uid.assert_called_once_with(
                    "SEARCH",
                    None,
                    "HEADER",
                    "Message-ID",
                    '"' + str(message["Message-ID"]) + '"',
                )
                if existing or search != "OK":
                    append.assert_not_called()
                    return result
                append.assert_called_once_with(
                    '"Sent Messages"', r"(\Seen)", None, data
                )
            else:
                imap.assert_not_called()
            return result

    def test_missing_macos_bundle_and_explicit_override(self):
        paths = ssl.get_default_verify_paths()._replace(cafile=None, capath=None)
        with (
            patch.object(submit.sys, "platform", "darwin"),
            patch.object(ssl, "get_default_verify_paths", return_value=paths),
            patch.object(ssl, "create_default_context") as create,
            patch.dict(submit.os.environ, {}, clear=True),
        ):
            ctx = create.return_value
            ctx.cert_store_stats.return_value = {"x509_ca": 0}
            submit.tls_context()
            ctx.load_verify_locations.assert_called_once_with(
                cafile="/etc/ssl/cert.pem"
            )
            ctx.reset_mock()
            submit.os.environ[paths.openssl_cafile_env] = "/custom/roots.pem"
            submit.tls_context()
            ctx.load_verify_locations.assert_not_called()

    def test_starttls_provider_filing(self):
        self.assertEqual(self.deliver(587), 0)

    def test_implicit_tls_append_exact_copy(self):
        self.assertEqual(self.deliver(465, "Sent Messages"), 0)

    def test_filing_failure_after_acceptance(self):
        self.assertEqual(self.deliver(587, "Sent Messages", "NO"), 3)

    def test_imap_wire_search_then_append(self):
        self.imap_round_trip(False)

    def test_imap_wire_missing_search_lines(self):
        self.imap_round_trip(True)

    def imap_round_trip(self, missing):
        wire = b"Message-ID: <fixture@example.test>\r\n\r\nHello\r\n"

        def peer(sock):
            with (
                self.server.wrap_socket(sock, server_side=True) as tls,
                tls.makefile("rb") as stream,
            ):
                tls.sendall(b"* OK fixture\r\n")

                def command(prefix):
                    tag, cmd = stream.readline().rstrip().split(b" ", 1)
                    if cmd == b"CAPABILITY" and prefix != cmd:
                        tls.sendall(
                            b"* CAPABILITY IMAP4rev1\r\n"
                            + tag
                            + b" OK capabilities\r\n"
                        )
                        tag, cmd = stream.readline().rstrip().split(b" ", 1)
                    self.assertTrue(cmd.startswith(prefix), cmd)
                    return tag

                tag = command(b"CAPABILITY")
                tls.sendall(
                    b"* CAPABILITY IMAP4rev1\r\n" + tag + b" OK capabilities\r\n"
                )
                tag = command(b"LOGIN ")
                tls.sendall(tag + b" OK logged in\r\n")
                tag = command(b'EXAMINE "Sent Messages"')
                tls.sendall(b"* 1 EXISTS\r\n" + tag + b" OK [READ-ONLY] selected\r\n")
                tag = command(b'UID SEARCH HEADER Message-ID "<fixture@example.test>"')
                if missing:
                    tls.sendall(tag + b" OK done\r\n")
                    tag = command(b'SEARCH HEADER Message-ID "<fixture@example.test>"')
                    tls.sendall(tag + b" OK done\r\n")
                    tag = command(b"FETCH 1:1 (BODY.PEEK[HEADER.FIELDS (MESSAGE-ID)])")
                    header = b"Message-ID: <other@example.test>\r\n\r\n"
                    tls.sendall(
                        b"* 1 FETCH (BODY[HEADER.FIELDS (Message-ID)] {"
                        + str(len(header)).encode()
                        + b"}\r\n"
                        + header
                        + b")\r\n"
                        + tag
                        + b" OK done\r\n"
                    )
                else:
                    tls.sendall(b"* SEARCH\r\n" + tag + b" OK done\r\n")
                tag = command(
                    b'APPEND "Sent Messages" (\\Seen) {'
                    + str(len(wire)).encode()
                    + b"}"
                )
                tls.sendall(b"+ ready\r\n")
                self.assertEqual(stream.read(len(wire) + 2), wire + b"\r\n")
                tls.sendall(tag + b" OK saved\r\n")
                tag = command(b"LOGOUT")
                tls.sendall(b"* BYE closing\r\n" + tag + b" OK logout\r\n")

        client, server = socket.socketpair()
        for sock in (client, server):
            sock.settimeout(4)
        with (
            ThreadPoolExecutor(1) as pool,
            patch("socket.create_connection", return_value=client),
        ):
            future = pool.submit(peer, server)
            try:
                result = submit.file_sent(
                    "smtp.test",
                    self.sender,
                    "dummy",
                    self.client,
                    "Sent Messages",
                    "<fixture@example.test>",
                    wire,
                )
            finally:
                future.result()
            self.assertEqual(result, "saved")

    def test_missing_search_result_requires_confirmation(self):
        with patch.object(submit.imaplib, "IMAP4_SSL") as imap:
            mailbox = imap.return_value.__enter__.return_value
            mailbox.select.return_value = ("OK", [b"1"])
            mailbox.uid.return_value = ("OK", [None])
            mailbox.fetch.return_value = ("OK", [None])
            for result, expected in [
                (b"1", "already present"),
                (b"", "saved"),
                (None, None),
            ]:
                mailbox.search.return_value = ("OK", [result])
                mailbox.append.return_value = ("OK", [])
                mailbox.append.reset_mock()

                def attempt():
                    return submit.file_sent(
                        "smtp.test",
                        self.sender,
                        "dummy",
                        self.client,
                        "Sent Messages",
                        "<id@example.test>",
                        b"test",
                    )

                if expected:
                    self.assertEqual(attempt(), expected)
                else:
                    with self.assertRaises(submit.FilingError):
                        attempt()
                self.assertEqual(mailbox.append.call_count, int(expected == "saved"))

    def test_header_fallback_avoids_duplicate_and_partial_list(self):
        with patch.object(submit.imaplib, "IMAP4_SSL") as imap:
            mailbox = imap.return_value.__enter__.return_value
            mailbox.select.return_value = ("OK", [b"2"])
            mailbox.uid.return_value = mailbox.search.return_value = ("OK", [None])
            meta = b"2 (BODY[HEADER.FIELDS (MESSAGE-ID)] {30}"

            def attempt():
                return submit.file_sent(
                    "smtp.test",
                    self.sender,
                    "dummy",
                    self.client,
                    "Sent Messages",
                    "<id@example.test>",
                    b"test",
                )

            mailbox.fetch.return_value = (
                "OK",
                [(meta, b"Message-ID: <id@example.test>\r\n\r\n")],
            )
            self.assertEqual(attempt(), "already present")
            mailbox.fetch.return_value = (
                "OK",
                [(meta, b"Message-ID: <other@example.test>\r\n\r\n")],
            )
            with self.assertRaises(submit.FilingError):
                attempt()
            mailbox.append.assert_not_called()

    def test_unavailable_folder(self):
        with patch.object(submit.imaplib, "IMAP4_SSL") as imap:
            mailbox = imap.return_value.__enter__.return_value
            mailbox.select.return_value = ("NO", [])
            with self.assertRaisesRegex(submit.FilingError, "EXAMINE"):
                submit.inspect_sent(mailbox, "Sent Messages", "<id@example.test>")
            mailbox.uid.assert_not_called()

    def test_existing_sent_copy(self):
        self.assertEqual(self.deliver(587, "Sent Messages", existing=True), 0)

    def test_failed_search_does_not_append(self):
        self.assertEqual(self.deliver(587, "Sent Messages", search="NO"), 3)

    def test_disconnect_after_acceptance_still_files(self):
        self.assertEqual(self.deliver(587, "Sent Messages", disconnect=True), 0)

    def test_no_plaintext_fallback(self):
        with patch.object(submit, "SMTP") as smtp:
            smtp.return_value.starttls.side_effect = ssl.SSLError()
            with self.assertRaises(ssl.SSLError):
                submit.submit(
                    "smtp.test",
                    587,
                    "imap.test",
                    self.sender,
                    self.recipient,
                    "test",
                    "",
                    "dummy",
                    "message",
                )
            smtp.return_value.login.assert_not_called()
            smtp.return_value.sendmail.assert_not_called()

    def test_header_injection(self):
        for bad in ("x@y.test\r\nBcc: a@b.test", "x@y.test,a@b.test"):
            with self.assertRaises(ValueError):
                submit.compose(self.sender, bad, "test", "message")


if __name__ == "__main__":
    unittest.main()
