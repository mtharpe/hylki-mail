#!/usr/bin/env python3
"""Smoke-test a built relay without accessing the user's running app or mail."""
import json
import os
import selectors
import subprocess
import sys
import tempfile


def main():
    binary = os.path.abspath(sys.argv[1] if len(sys.argv) > 1 else "target/debug/hylki")
    with tempfile.TemporaryDirectory(prefix="hylki-relay-test-") as runtime:
        env = os.environ.copy()
        env["XDG_RUNTIME_DIR"] = runtime
        env.pop("FLATPAK_ID", None)
        process = subprocess.Popen(
            [binary, "--mcp"], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=subprocess.PIPE, text=True, bufsize=1, env=env,
        )
        selector = selectors.DefaultSelector()
        selector.register(process.stdout, selectors.EVENT_READ)
        try:
            def send(message):
                process.stdin.write(json.dumps(message) + "\n")
                process.stdin.flush()

            def receive():
                if not selector.select(timeout=10):
                    raise AssertionError("relay did not answer within 10 seconds")
                line = process.stdout.readline()
                assert line, "relay closed before answering"
                return json.loads(line)

            send({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
                "protocolVersion": "2025-06-18", "capabilities": {},
                "clientInfo": {"name": "fork-smoke-test", "version": "1"},
            }})
            assert "serverInfo" in receive()["result"]
            send({"jsonrpc": "2.0", "method": "notifications/initialized"})
            send({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})
            names = {tool["name"] for tool in receive()["result"]["tools"]}
            assert {"read_message", "read_open_thread", "compose_message", "update_draft"} <= names
            assert not any("send" in name for name in names), names
            send({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {
                "name": "hylki_status", "arguments": {},
            }})
            unavailable = receive()["result"]
            assert unavailable["isError"] is True
            assert "cannot be reached" in json.dumps(unavailable)
            process.stdin.close()
            assert process.wait(timeout=10) == 0
            print(f"MCP relay: handshake, {len(names)} tools, no send tool, and unavailable-app response passed")
        finally:
            if process.poll() is None:
                process.kill()
                process.wait()
            selector.close()


if __name__ == "__main__":
    main()
