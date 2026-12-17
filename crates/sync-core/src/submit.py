"""TLS-only message submission. Never log credentials, server replies or message contents."""
from email import policy
from email.headerregistry import Address
from email.message import EmailMessage
from email.utils import formatdate, make_msgid
import imaplib
import smtplib
import ssl
import sys


def compose(sender, recipient, subject, body):
    message = EmailMessage(policy=policy.SMTP)
    for field, value in (("From", sender), ("To", recipient)):
        address = Address(addr_spec=value)
        if (not value.isascii() or not address.username or not address.domain
                or address.addr_spec != value or any(ord(c) < 33 or ord(c) == 127 for c in value)):
            raise ValueError("Invalid address")
        message[field] = address
    message["Subject"] = subject
    message["Date"] = formatdate(localtime=True)
    message["Message-ID"] = make_msgid(domain=message["From"].addresses[0].domain)
    message.set_content(body, charset="utf-8", cte="quoted-printable")
    return message.as_bytes()


def submit(host, port, imap, sender, recipient, subject, folder, password, body):
    wire = compose(sender, recipient, subject, body)
    context = ssl.create_default_context()
    context.minimum_version = ssl.TLSVersion.TLSv1_2
    if folder:
        folder.encode("ascii")
        if any(ord(c) < 32 or ord(c) == 127 for c in folder):
            raise ValueError("Invalid folder")
    if port == 465:
        client = smtplib.SMTP_SSL(host, port, timeout=45, context=context)
    elif port == 587:
        client = smtplib.SMTP(host, port, timeout=45)
    else:
        raise ValueError("Unsupported port")
    try:
        if port == 587:
            client.starttls(context=context)
        client.login(sender, password)
        client.sendmail(sender, [recipient], wire)
    finally:
        client.close()
    if folder:
        try:
            with imaplib.IMAP4_SSL(imap, 993, ssl_context=context, timeout=45) as mailbox:
                mailbox.login(sender, password)
                quoted = '"' + folder.replace('\\', '\\\\').replace('"', '\\"') + '"'
                status, _ = mailbox.append(quoted, r'(\Seen)', None, wire)
                if status != "OK":
                    return 3
        except Exception:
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
        sys.exit(submit(host, int(port), imap, sender, recipient, subject, folder, password, body))
    except Exception as error:
        print("Submission error:", type(error).__name__, file=sys.stderr)
        sys.exit(1)
