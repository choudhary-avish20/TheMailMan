"""Read-only iCloud diagnostic. Never submit mail or append a copy."""

import argparse
import getpass
import imaplib
from pathlib import Path
import runpy
import sqlite3
import sys
import warnings


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("database", type=Path)
    parser.add_argument("message_id")
    args = parser.parse_args()
    helper = runpy.run_path(str(Path(__file__).with_name("submit.py")))
    with sqlite3.connect(args.database.resolve().as_uri() + "?mode=ro", uri=True) as db:
        row = db.execute(
            "SELECT username FROM local_account WHERE id=1 AND provider='icloud'"
        ).fetchone()
    if not row:
        sys.exit("Expected an iCloud profile.")
    warnings.simplefilter("error", getpass.GetPassWarning)
    password = getpass.getpass("iCloud app-specific password: ")
    try:
        with imaplib.IMAP4_SSL(
            "imap.mail.me.com", 993, ssl_context=helper["tls_context"](), timeout=45
        ) as mailbox:
            mailbox.login(row[0], password)
            print("IMAP login OK")
            _, found = helper["inspect_sent"](mailbox, "Sent Messages", args.message_id)
            print(
                "Message-ID found in Sent Messages."
                if found
                else "No matching Message-ID in Sent Messages."
            )
    except helper["FilingError"] as error:
        sys.exit(str(error))
    except Exception as error:
        sys.exit("IMAP check failed: " + type(error).__name__)


if __name__ == "__main__":
    main()
