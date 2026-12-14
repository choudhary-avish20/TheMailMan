"""Decode the new messages before Rust opens its SQLite write transaction."""

from email import policy
from email.parser import BytesParser
from html import escape
from html.parser import HTMLParser
import sys


class MessageHTML(HTMLParser):
    """Rebuild a formatting-only fragment from fixed tags and escaped text."""

    blocks = set("p div h1 h2 h3 h4 h5 h6 blockquote pre ul ol li table tr td th".split())
    allowed = blocks | set("b strong i em u s code span br hr".split())
    hidden = set("head script style template iframe object svg math noscript".split())

    def __init__(self):
        super().__init__()
        self.markup = []
        self.text = []
        self.stack = []
        self.skip = []

    def handle_starttag(self, tag, attrs):
        if tag in self.hidden:
            self.skip.append(tag)
        if self.skip or tag not in self.allowed:
            return
        if tag in self.blocks or tag in ("br", "hr"):
            self.text.append("\n")
        self.markup.append(f"<{tag}>")
        if tag not in ("br", "hr"):
            self.stack.append(tag)

    def handle_endtag(self, tag):
        if self.skip:
            if self.skip[-1] == tag:
                self.skip.pop()
            return
        if tag in self.stack:
            while self.stack:
                current = self.stack.pop()
                self.markup.append(f"</{current}>")
                if current == tag:
                    break
            if tag in self.blocks:
                self.text.append("\n")

    def handle_data(self, data):
        if not self.skip:
            self.markup.append(escape(data))
            self.text.append(data)

    def render(self, source):
        self.feed(source)
        self.close()
        self.markup.extend(f"</{tag}>" for tag in reversed(self.stack))
        lines = (line.strip() for line in "".join(self.text).splitlines())
        return "".join(self.markup), "\n".join(line for line in lines if line)


def decode_part(part):
    if part is None:
        return ""
    try:
        return part.get_content(errors="replace")
    except LookupError:
        return (part.get_payload(decode=True) or b"").decode("utf-8", errors="replace")


def message_bodies(message):
    plain = decode_part(message.get_body(preferencelist=("plain",)))
    source = decode_part(message.get_body(preferencelist=("html",)))
    markup, visible = MessageHTML().render(source)
    if not plain.strip():
        plain = visible
    if not visible:
        markup = f"<pre>{escape(plain)}</pre>"
    return plain, markup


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
        messages[uid] = (
            str(message.get("Subject", "")),
            str(message.get("From", "")),
            str(message.get("Date", "")),
            *message_bodies(message),
        )

    raise ValueError("Incomplete inbox snapshot")


if __name__ == "__main__":
    for uid, fields in read_messages(sys.stdin.buffer).items():
        print(uid, *(field.encode("utf-8").hex() for field in fields), sep=":")
