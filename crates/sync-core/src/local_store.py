"""Import one complete local test inbox snapshot in a SQLite transaction."""

from contextlib import closing
from email import policy
from email.parser import BytesParser
import sqlite3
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


def store_snapshot(path, uid_validity, messages):
    with closing(sqlite3.connect(path)) as db, db:
        db.execute("BEGIN IMMEDIATE")
        db.execute("""
            CREATE TABLE IF NOT EXISTS local_inbox_messages (
                uid_validity INTEGER NOT NULL,
                uid INTEGER NOT NULL,
                subject TEXT NOT NULL,
                sender TEXT NOT NULL,
                sent_date TEXT NOT NULL,
                body TEXT NOT NULL,
                PRIMARY KEY (uid_validity, uid)
            )
        """)
        existing = {
            uid for (uid,) in db.execute(
                "SELECT uid FROM local_inbox_messages WHERE uid_validity = ?",
                (uid_validity,),
            )
        }
        db.execute("DELETE FROM local_inbox_messages")
        db.executemany(
            "INSERT INTO local_inbox_messages VALUES (?, ?, ?, ?, ?, ?)",
            ((uid_validity, uid, *fields) for uid, fields in messages.items()),
        )

    print(f"INBOX: {len(messages)} stored, {len(messages.keys() - existing)} new")


if __name__ == "__main__":
    store_snapshot(sys.argv[1], int(sys.argv[2]), read_messages(sys.stdin.buffer))
