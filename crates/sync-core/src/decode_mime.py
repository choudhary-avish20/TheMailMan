"""Decode the new messages before Rust opens its SQLite write transaction."""

from email import policy
from email.parser import BytesParser
import sys


def read_messages(stream):
    parser = BytesParser(policy=policy.default)
    messages = {}
    for header in stream:
        if header == b"done\n":
            return messages

        uid, size = map(int, header.split())
        raw = stream.read(size)
        if len(raw) != size or uid in messages:
            raise ValueError("Incomplete or duplicate message in inbox snapshot")

        message = parser.parsebytes(raw)
        plain = message.get_body(preferencelist=("plain",))
        messages[uid] = (
            str(message.get("Subject", "")),
            str(message.get("From", "")),
            str(message.get("Date", "")),
            plain.get_content(errors="replace") if plain is not None else "",
        )

    raise ValueError("Incomplete inbox snapshot")


if __name__ == "__main__":
    for uid, fields in read_messages(sys.stdin.buffer).items():
        print(uid, *(field.encode("utf-8").hex() for field in fields), sep=":")
