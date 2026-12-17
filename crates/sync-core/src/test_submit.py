"""Exercise the real smtplib client over private sockets without network delivery."""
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
        subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes",
                        "-keyout", key, "-out", cert, "-days", "1", "-subj", "/CN=smtp.test",
                        "-addext", "subjectAltName=DNS:smtp.test"], check=True, capture_output=True)
        cls.server = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        cls.server.load_cert_chain(cert, key)
        cls.client = ssl.create_default_context(cafile=str(cert))

    def peer(self, sock, port):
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
            sock.sendall(b"250 accepted\r\n")
            return bytes(data)
        finally:
            sock.close()

    def deliver(self, port, folder="", status="OK"):
        client, server = socket.socketpair()
        client.settimeout(5)
        server.settimeout(5)
        with (ThreadPoolExecutor(1) as pool,
              patch("socket.create_connection", return_value=client),
              patch.object(submit.ssl, "create_default_context", return_value=self.client),
              patch.object(submit.imaplib, "IMAP4_SSL") as imap):
            future = pool.submit(self.peer, server, port)
            append = imap.return_value.__enter__.return_value.append
            append.return_value = (status, [])
            result = submit.submit("smtp.test", port, "imap.test", self.sender, self.recipient,
                                   "Café", folder, "dummy", ".Hello\nWorld")
            data = future.result()
            message = BytesParser(policy=policy.default).parsebytes(data)
            self.assertEqual(str(message["From"]), self.sender)
            self.assertEqual(str(message["To"]), self.recipient)
            self.assertEqual(message["Subject"], "Café")
            self.assertEqual(message.get_content().splitlines(), [".Hello", "World"])
            if folder:
                append.assert_called_once_with('"Sent Messages"', r'(\Seen)', None, data)
            else:
                imap.assert_not_called()
            return result

    def test_starttls_provider_filing(self):
        self.assertEqual(self.deliver(587), 0)

    def test_implicit_tls_append_exact_copy(self):
        self.assertEqual(self.deliver(465, "Sent Messages"), 0)

    def test_filing_failure_after_acceptance(self):
        self.assertEqual(self.deliver(587, "Sent Messages", "NO"), 3)

    def test_no_plaintext_fallback(self):
        with patch.object(submit.smtplib, "SMTP") as smtp:
            smtp.return_value.starttls.side_effect = ssl.SSLError()
            with self.assertRaises(ssl.SSLError):
                submit.submit("smtp.test", 587, "imap.test", self.sender, self.recipient,
                              "test", "", "dummy", "message")
            smtp.return_value.login.assert_not_called()
            smtp.return_value.sendmail.assert_not_called()

    def test_header_injection(self):
        for bad in ("x@y.test\r\nBcc: a@b.test", "x@y.test,a@b.test"):
            with self.assertRaises(ValueError):
                submit.compose(self.sender, bad, "test", "message")


if __name__ == "__main__":
    unittest.main()
