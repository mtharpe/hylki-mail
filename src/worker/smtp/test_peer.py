"""One-shot SMTP test peer using an ephemeral, self-signed TLS certificate."""
import base64
import socket
import ssl
import subprocess
import sys
import tempfile
from pathlib import Path

mode = sys.argv[1]

with tempfile.TemporaryDirectory() as directory:
    cert = Path(directory) / "cert.pem"
    key = Path(directory) / "key.pem"
    subprocess.run(
        ["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
         "-subj", "/CN=localhost", "-keyout", str(key), "-out", str(cert)],
        check=True, capture_output=True, timeout=10,
    )
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(cert, key)

    with socket.create_server(("127.0.0.1", 0)) as listener:
        listener.settimeout(10)
        print(listener.getsockname()[1], flush=True)
        stream, _ = listener.accept()
        stream.settimeout(10)

        if mode == "starttls":
            with stream.makefile("rb") as request:
                stream.sendall(b"220 fixture SMTP\r\n")
                assert request.readline().startswith(b"EHLO ")
                stream.sendall(b"250-fixture\r\n250 STARTTLS\r\n")
                assert request.readline() == b"STARTTLS\r\n"
                stream.sendall(b"220 Ready for TLS\r\n")

        with context.wrap_socket(stream, server_side=True) as tls, tls.makefile("rb") as request:
            if mode == "implicit":
                tls.sendall(b"220 fixture SMTP\r\n")
            assert request.readline().startswith(b"EHLO ")
            tls.sendall(b"250-fixture\r\n250 AUTH PLAIN XOAUTH2\r\n")
            verb, mechanism, payload = request.readline().strip().split(b" ")
            assert (verb, mechanism) == (b"AUTH", b"XOAUTH2")
            assert base64.b64decode(payload, validate=True) == (
                b"user=sender@example.org\x01auth=Bearer fixture-token\x01\x01"
            )
            tls.sendall(b"235 Authenticated\r\n")
            for prefix, reply in (
                (b"MAIL FROM:", b"250 Sender OK\r\n"),
                (b"RCPT TO:", b"250 Recipient OK\r\n"),
                (b"DATA\r\n", b"354 Send data\r\n"),
            ):
                assert request.readline().startswith(prefix)
                tls.sendall(reply)
            body = []
            for line in request:
                if line == b".\r\n":
                    break
                body.append(line)
            else:
                raise AssertionError("SMTP DATA terminator missing")
            assert b"".join(body) == b"Subject: TLS fixture\r\n\r\nSynthetic body\r\n"
            tls.sendall(b"250 Accepted\r\n")
