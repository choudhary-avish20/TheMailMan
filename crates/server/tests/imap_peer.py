#!/usr/bin/env python3
"""Private test peer in place of the worker's OpenSSL child. No network calls."""
import sys


def send(response):
    sys.stdout.buffer.write(response.encode() + b"\r\n")
    sys.stdout.buffer.flush()


send("* OK local test")
for raw in sys.stdin.buffer:
    tag, command = raw.decode().strip().split(" ", 1)
    if command.startswith("LOGIN "):
        assert "alpha@example.test" in command and "dummy-credential-only" in command
    elif command.startswith("LIST "):
        send('* LIST () "/" "INBOX"')
    elif command.startswith("EXAMINE "):
        send("* 3 EXISTS")
        send("* OK [UIDVALIDITY 42] stable")
    elif command.startswith("UID SEARCH "):
        send("* SEARCH 2 3 4")
    elif command.startswith("UID FETCH 1:*"):
        for i, uid in enumerate((2, 3, 4), 1):
            send(f"* {i} FETCH (UID {uid} FLAGS ())")
    elif command.startswith("UID FETCH 4 (UID BODYSTRUCTURE"):
        header = "Subject: Restart\r\nFrom: test@example.test\r\n\r\n"
        send(
            '* 3 FETCH (UID 4 BODYSTRUCTURE ("TEXT" "PLAIN" NIL NIL NIL "7BIT" 8 1) '
            f"BODY[HEADER] {{{len(header)}}}\r\n{header})"
        )
    elif command.startswith("UID FETCH 4 (UID BODY.PEEK[1])"):
        send("* 3 FETCH (UID 4 BODY[1] {8}\r\nrestored)")
    elif command == "LOGOUT":
        send("* BYE done")
        send(f"{tag} OK complete")
        break
    else:
        send(f"{tag} BAD unexpected command")
        break
    send(f"{tag} OK complete")
