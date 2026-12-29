#!/usr/bin/env python3
"""Writes a made-up Thunderbird profile for test-thunderbird-bridge.ps1.

Usage: make-test-mailbox.py <profile folder>
All people and addresses are invented. Dates are relative to today.
"""
import base64
import datetime
import pathlib
import sys
from email.utils import format_datetime

NOW = datetime.datetime.now(datetime.timezone.utc)
PDF = b"%PDF-1.4 test \x00\x01\xff" * 50


def ago(days):
    return format_datetime(NOW - datetime.timedelta(days=days))


def b64(data):
    return base64.encodebytes(data).decode().strip()


def message(status, headers, body, encoding="utf-8"):
    text = (
        f"From - Wed Nov 18 13:23:00 2026\nX-Mozilla-Status: {status}\n"
        f"X-Mozilla-Status2: 00000000\n{headers}\n\n{body}\n\n"
    )
    return text.replace("\n", "\r\n").encode(encoding)


def inbox():
    subject = b64("Café invoice".encode())
    # Encoded name and subject, soft line breaks, and "From " lines inside the text.
    yield message("0001", f"Message-ID: <1@t>\nDate: {ago(1)}\nFrom: =?utf-8?Q?Jos=C3=A9_Mu=C3=B1oz?= <jose@example.test>\nTo: staff@example.test\nSubject: =?utf-8?B?{subject}?=\n =?utf-8?Q?_part_two?=\nContent-Type: text/plain; charset=utf-8\nContent-Transfer-Encoding: quoted-printable",
                  "Caf=C3=A9 total =3D 5, long=\n line.\n>From the desk of\nFrom here it goes on\nnot a header line")
    # Nested parts, a program posing as a file, and a subject that tries to add an attachment to the reply.
    yield message("0000", f"Message-ID: <2@t>\nDate: {ago(2)}\nFrom: \"Client, A\" <a@example.test>\nReply-To: billing@example.test\nTo: staff@example.test, bob@example.test\nCc: carol@example.test\nSubject: W-2 attached','attachment='file:///C:/secret.txt\nMIME-Version: 1.0\nContent-Type: multipart/mixed; boundary=\"outer=_1\"",
                  "preamble\n--outer=_1\nContent-Type: multipart/alternative; boundary=\"in\"\n\n--in\nContent-Type: text/plain; charset=windows-1252\nContent-Transfer-Encoding: 8bit\n\nplain needle text, it's \"quoted\", cc=evil@example.test\n--in\nContent-Type: text/html\n\n<p>html</p>\n--in--\n"
                  "--outer=_1\nContent-Type: application/pdf; name=\"W-2 form.pdf\"\nContent-Disposition: attachment; filename*=utf-8''W-2%20f%C3%B6rm.pdf\nContent-Transfer-Encoding: base64\n\n" + b64(PDF) +
                  "\n--outer=_1\nContent-Type: application/octet-stream; name=\"..\\\\..\\\\evil.exe\"\nContent-Disposition: attachment; filename=\"..\\\\..\\\\evil.exe\"\nContent-Transfer-Encoding: base64\n\nTVo=\n--outer=_1--")
    # Deleted in Thunderbird but still in the file.
    yield message("0009", f"Message-ID: <3@t>\nDate: {ago(1)}\nFrom: gone@example.test\nSubject: deleted one", "x")
    yield message("0001", f"Message-ID: <4@t>\nDate: {ago(3)}\nFrom: h@example.test\nTo: staff@example.test\nSubject: html only\nContent-Type: text/html; charset=utf-8",
                  "<html><head><style>p{color:red}</style></head><body><p>Hello &amp; welcome</p><br>Second<script>bad()</script></body></html>")
    yield message("0001", f"Message-ID: <5@t>\nDate: {ago(200)}\nFrom: old@example.test\nSubject: old invoice", "old body")
    yield message("0001", f"Message-ID: <6@t>\nDate: {ago(4)}\nFrom: =?iso-8859-1?Q?M=FCller?= <m@example.test>\nTo: staff@example.test\nSubject: Grüße raw latin\nContent-Type: text/plain; charset=iso-8859-1", "Grüße aus Köln", "cp1252")


def main():
    profile = pathlib.Path(sys.argv[1])
    mail = profile / "Mail" / "mail.example.test"
    (mail / "Clients.sbd").mkdir(parents=True, exist_ok=True)
    (mail / "Inbox").write_bytes(b"".join(inbox()))
    (mail / "Inbox.msf").write_text("x")
    (mail / "Sent").write_bytes(message("0001", f"Message-ID: <7@t>\nDate: {ago(2)}\nFrom: staff@example.test\nTo: a@example.test\nSubject: sent one", "body"))
    (mail / "Clients.sbd" / "Smith").write_bytes(message("0001", f"Message-ID: <8@t>\nDate: {ago(5)}\nFrom: sub@example.test\nTo: staff@example.test\nSubject: subfolder needle", "body"))
    (profile / "prefs.js").write_text('user_pref("mail.identity.id1.useremail", "staff@example.test");\n')


if __name__ == "__main__":
    main()
