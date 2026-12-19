"""TLS-only message submission. Report only structured SMTP receipt fields."""

from email import policy
from email.headerregistry import Address
from email.message import EmailMessage
from email.parser import BytesHeaderParser
from email.utils import formatdate, make_msgid
import imaplib
import os
import re
import smtplib
import ssl
import sys


def compose(sender, recipient, subject, body):
    message = EmailMessage(policy=policy.SMTP)
    for field, value in (("From", sender), ("To", recipient)):
        address = Address(addr_spec=value)
        if (
            not value.isascii()
            or not address.username
            or not address.domain
            or address.addr_spec != value
            or any(ord(c) < 33 or ord(c) == 127 for c in value)
        ):
            raise ValueError("Invalid address")
        message[field] = address
    message["Subject"] = subject
    message["Date"] = formatdate(localtime=True)
    message["Message-ID"] = make_msgid(domain=message["From"].addresses[0].domain)
    message.set_content(body, charset="utf-8", cte="quoted-printable")
    return message


def tls_context():
    context = ssl.create_default_context()
    context.minimum_version = ssl.TLSVersion.TLSv1_2
    # Framework Python on macOS can ship without its own OpenSSL CA bundle.
    # A configured CA directory loads lazily, so an empty count alone is insufficient.
    paths = ssl.get_default_verify_paths()
    if (
        sys.platform == "darwin"
        and not context.cert_store_stats()["x509_ca"]
        and not paths.cafile
        and not paths.capath
        and paths.openssl_cafile_env not in os.environ
        and paths.openssl_capath_env not in os.environ
    ):
        context.load_verify_locations(cafile="/etc/ssl/cert.pem")
    return context


class Receipt:
    """Capture the final DATA response that smtplib.sendmail otherwise discards."""

    def data(self, msg):
        code, reply = super().data(msg)
        fields = [f"SMTP DATA: {code}"]
        enhanced = re.match(rb"[245]\.\d{1,3}\.\d{1,3}\b", reply)
        if enhanced:
            fields.append(enhanced[0].decode("ascii"))
        queue = re.search(
            rb"\b(?:queued as|queue[- ]?id[:=]?)\s+([a-z0-9_-]{1,100})(?=\s|$)",
            reply,
            re.I,
        )
        if queue:
            fields.append("queue-id=" + queue[1].decode("ascii"))
        print(" ".join(fields), file=sys.stderr)
        return code, reply


class SMTP(Receipt, smtplib.SMTP):
    pass


class SMTP_SSL(Receipt, smtplib.SMTP_SSL):
    pass


class FilingError(Exception):
    """Only fixed diagnostic strings, never raw IMAP responses."""


def check_headers(mailbox, counts, message_id):
    """Confirm an ambiguous SEARCH without marking mail read or fetching bodies."""
    if not counts or not isinstance(counts[0], bytes) or not counts[0].isdigit():
        raise FilingError("Missing Sent count. No APPEND attempted.")
    total = int(counts[0])
    parser = BytesHeaderParser(policy=policy.compat32)
    for last in range(total, 0, -100):
        first = max(1, last - 99)
        status, rows = mailbox.fetch(
            f"{first}:{last}", "(BODY.PEEK[HEADER.FIELDS (MESSAGE-ID)])"
        )
        if status != "OK" or not rows:
            raise FilingError("Sent header fetch failed. No APPEND attempted.")
        seen = set()
        for row in rows:
            if not isinstance(row, tuple) or len(row) != 2:
                continue
            meta, header = row
            match = re.match(rb"(\d+) \(", meta)
            if (
                not match
                or not isinstance(header, bytes)
                or b"BODY[HEADER.FIELDS (MESSAGE-ID)]" not in meta.upper()
            ):
                continue
            parsed = parser.parsebytes(header)
            if parsed.defects:
                continue
            if any(
                value.strip() == message_id
                for value in parsed.get_all("Message-ID", [])
            ):
                return True
            seen.add(int(match[1]))
        if seen != set(range(first, last + 1)):
            raise FilingError("Sent header list incomplete. No APPEND attempted.")
    return False


def inspect_sent(mailbox, folder, message_id):
    quoted = '"' + folder.replace("\\", "\\\\").replace('"', '\\"') + '"'
    status, counts = mailbox.select(quoted, readonly=True)
    if status != "OK":
        raise FilingError("EXAMINE failed. Check the Sent folder name.")
    if counts == [b"0"]:
        return quoted, False
    if not re.fullmatch(r"<[A-Za-z0-9._+-]+@[A-Za-z0-9.-]+>", message_id):
        raise FilingError("Invalid Message-ID for IMAP search.")
    status, matches = mailbox.uid(
        "SEARCH", None, "HEADER", "Message-ID", f'"{message_id}"'
    )
    if status == "OK" and (not matches or matches == [None]):
        # Some servers omit the untagged result. Confirm with a sequence search.
        print(
            "UID SEARCH returned no result line. Checking with SEARCH.", file=sys.stderr
        )
        status, matches = mailbox.search(
            None, "HEADER", "Message-ID", f'"{message_id}"'
        )
    if status != "OK":
        raise FilingError("IMAP search rejected. No APPEND attempted.")
    if not matches or not all(isinstance(row, bytes) for row in matches):
        print("Search incomplete. Checking Sent Message-ID headers.", file=sys.stderr)
        return quoted, check_headers(mailbox, counts, message_id)
    ids = b" ".join(matches).split()
    if not all(item.isdigit() for item in ids):
        raise FilingError("Unexpected IMAP search result. No APPEND attempted.")
    return quoted, bool(ids)


def file_sent(imap, sender, password, context, folder, message_id, wire):
    with imaplib.IMAP4_SSL(imap, 993, ssl_context=context, timeout=45) as mailbox:
        mailbox.login(sender, password)
        quoted, found = inspect_sent(mailbox, folder, message_id)
        if found:
            return "already present"
        status, _ = mailbox.append(quoted, r"(\Seen)", None, wire)
        if status != "OK":
            raise FilingError("IMAP APPEND rejected after successful folder check.")
        return "saved"


def submit(host, port, imap, sender, recipient, subject, folder, password, body):
    message = compose(sender, recipient, subject, body)
    message_id = str(message["Message-ID"])
    wire = message.as_bytes()
    context = tls_context()
    if folder:
        folder.encode("ascii")
        if any(ord(c) < 32 or ord(c) == 127 for c in folder):
            raise ValueError("Invalid folder")
    if port == 465:
        client = SMTP_SSL(host, port, timeout=45, context=context)
    elif port == 587:
        client = SMTP(host, port, timeout=45)
    else:
        raise ValueError("Unsupported port")
    try:
        if port == 587:
            client.starttls(context=context)
        client.login(sender, password)
        print("Message-ID:", message_id, file=sys.stderr)
        client.sendmail(sender, [recipient], wire)
        # A failed teardown cannot undo final DATA acceptance. Never retransmit here.
        try:
            code, _ = client.quit()
            print(f"SMTP QUIT: {code}", file=sys.stderr)
        except (OSError, smtplib.SMTPException):
            print(
                "SMTP QUIT unconfirmed after acceptance. Do not resend.",
                file=sys.stderr,
            )
    finally:
        client.close()
    if folder:
        try:
            result = file_sent(
                imap, sender, password, context, folder, message_id, wire
            )
            print(f"Sent copy: {result} ({folder})", file=sys.stderr)
        except FilingError as error:
            print("Sent copy unconfirmed:", error, file=sys.stderr)
            return 3
        except Exception as error:
            print("Sent copy unconfirmed:", type(error).__name__, file=sys.stderr)
            return 3
    return 0


if __name__ == "__main__":
    try:
        host, port, imap, sender, recipient, subject, folder = sys.argv[1:]
        stream = sys.stdin.buffer
        password_size, body_size = map(int, stream.readline().split())
        password = stream.read(password_size).decode()
        content = stream.read()
        if len(content) != body_size or not password:
            raise ValueError("Incomplete message")
        body = content.decode()
        sys.exit(
            submit(
                host,
                int(port),
                imap,
                sender,
                recipient,
                subject,
                folder,
                password,
                body,
            )
        )
    except ssl.SSLCertVerificationError as error:
        print(
            "SMTP certificate verification failed:",
            error.verify_message,
            file=sys.stderr,
        )
        sys.exit(4)
    except Exception as error:
        print("Submission error:", type(error).__name__, file=sys.stderr)
        sys.exit(1)
