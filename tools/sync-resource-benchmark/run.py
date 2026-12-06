#!/usr/bin/env python3
"""Run the synthetic Hylki sync benchmark from a Linux host."""
import argparse
import csv
import email.policy
from email.message import EmailMessage
import imaplib
import json
import os
from pathlib import Path
import queue
import re
import shlex
import ssl
import subprocess
import tempfile
import threading
import time
import uuid

HERE = Path(__file__).resolve().parent
TEST = "worker::imap::sync_resource_probe::sync_resource_probe"
PERIOD = 0.025


def command(*args, capture=False, **kwargs):
    print(shlex.join(map(str, args)), flush=True)
    if capture:
        return subprocess.check_output(args, text=True, **kwargs).strip()
    subprocess.run(args, check=True, **kwargs)


def seed(port):
    for attempt in range(100):
        try:
            server = imaplib.IMAP4_SSL("127.0.0.1", port, timeout=5,
                                      ssl_context=ssl._create_unverified_context())
            break
        except OSError:
            if attempt == 99:
                raise
            time.sleep(0.1)

    payload = bytes(range(256)) * 1024
    total = 0
    with server:
        server.login("fixture", "synthetic-password")
        for uid in range(1, 1251):
            msg = EmailMessage(policy=email.policy.SMTP)
            date = "01-Jan-2020" if uid <= 625 else "01-Jan-2025"
            msg["Date"] = date.replace("-", " ") + " 12:00:00 +0000"
            msg["From"] = "Fixture <sender@example.invalid>"
            msg["To"] = "Recipient <fixture@example.invalid>"
            msg["Subject"] = f"Synthetic message {uid}"
            msg["Message-ID"] = f"<synthetic-{uid}@example.invalid>"
            msg.set_content("Synthetic message body. " * 64)
            if uid % 25 == 0:
                msg.add_attachment(payload, maintype="application", subtype="octet-stream",
                                   filename=f"synthetic-{uid}.bin")
                msg.set_boundary(f"fixture-mime-boundary-{uid}")
            raw = msg.as_bytes()
            total += len(raw)
            status, response = server.append("INBOX", None, f'"{date} 12:00:00 +0000"', raw)
            if status != "OK":
                raise RuntimeError(response)
        status, count = server.select(readonly=True)
        if (status, count) != ("OK", [b"1250"]):
            raise RuntimeError((status, count))
    return total


def sample(pid, base):
    proc = Path(f"/proc/{pid}")
    # Fields after comm (which can contain spaces or parentheses) start at field 3.
    fields = (proc / "stat").read_text().rsplit(")", 1)[1].split()
    ticks = os.sysconf("SC_CLK_TCK")
    memory = dict(re.findall(r"^(Pss|Rss):\s+(\d+)", (proc / "smaps_rollup").read_text(), re.M))
    sizes = {}
    tree_bytes = tree_blocks = 0
    for path in base.rglob("*"):
        try:
            stat = path.stat()
        except FileNotFoundError:
            continue  # SQLite can unlink its WAL/SHM at close.
        if path.is_file():
            sizes[path] = stat.st_size
            tree_bytes += stat.st_size
            tree_blocks += stat.st_blocks * 512
    db = base / "data/hylki/cache.db"
    return {
        "user_cpu_s": int(fields[11]) / ticks, "sys_cpu_s": int(fields[12]) / ticks,
        "pss_kib": int(memory["Pss"]), "rss_kib": int(memory["Rss"]), "threads": int(fields[17]),
        "db_bytes": sizes.get(db, 0), "wal_bytes": sizes.get(Path(str(db) + "-wal"), 0),
        "tree_bytes": tree_bytes, "tree_allocated_bytes": tree_blocks,
    }


def measure(binary, base, port, output):
    # A separate data/config/cache/home tree for every process. No desktop bus.
    env = dict(os.environ)
    for name in ("FLATPAK_ID", "DBUS_SESSION_BUS_ADDRESS", "HYLKI_DEMO"):
        env.pop(name, None)
    for name, path in (("HOME", "home"), ("XDG_DATA_HOME", "data"),
                       ("XDG_CONFIG_HOME", "config"), ("XDG_CACHE_HOME", "cache"),
                       ("XDG_RUNTIME_DIR", "runtime")):
        directory = base / path
        directory.mkdir(parents=True, mode=0o700)
        env[name] = str(directory)
    env.update(HYLKI_BENCH_PORT=str(port), HYLKI_BENCH_DATA=env["XDG_DATA_HOME"])

    args = [binary, TEST, "--ignored", "--exact", "--nocapture", "--test-threads=1"]
    print(shlex.join(map(str, args)), flush=True)
    lines = queue.Queue()

    def read_lines(stream):
        for line in stream:
            lines.put(line)
        lines.put(None)

    with (output.with_suffix(".csv").open("x") as data,
          output.with_suffix(".log").open("x") as log,
          subprocess.Popen(args, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                           stderr=subprocess.STDOUT, text=True) as proc):
        reader = threading.Thread(target=read_lines, args=(proc.stdout,), daemon=True)
        reader.start()
        started = time.monotonic()
        writer = None
        phase = "harness_start"
        try:
            while True:
                if time.monotonic() - started > 180:
                    raise TimeoutError("benchmark process exceeded 180 seconds")
                try:
                    line = lines.get(timeout=PERIOD)
                except queue.Empty:
                    line = ""
                if line is None:
                    break
                log.write(line)
                marker = re.search(r"PHASE (\w+)", line)
                # Synchronous phase samples include an endpoint even for phases
                # shorter than the periodic interval. Resume only after sampling.
                if marker or not line:
                    next_phase = marker[1] if marker else ""
                    try:
                        row = {
                            "elapsed_s": round(time.monotonic() - started, 6),
                            "phase": phase, "next_phase": next_phase,
                            **sample(proc.pid, base),
                        }
                    except (FileNotFoundError, ProcessLookupError):
                        if marker:
                            raise
                    else:
                        if writer is None:
                            writer = csv.DictWriter(data, fieldnames=row)
                            writer.writeheader()
                        writer.writerow(row)
                    if marker:
                        phase = next_phase
                        proc.stdin.write("\n")
                        proc.stdin.flush()
            if proc.wait(timeout=5) or phase != "closed":
                raise RuntimeError(f"benchmark failed; see {output.with_suffix('.log')}")
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait()
            reader.join()


def run(args):
    repo = Path(command("git", "rev-parse", "--show-toplevel", capture=True))
    commit = command("git", "rev-parse", f"{args.ref}^{{commit}}", capture=True)
    output = args.output.resolve()
    output.mkdir()
    image = f"localhost/hylki-sync-resource-{uuid.uuid4().hex[:12]}"
    # Keep the checkout and process state under the shared distrobox home.
    with tempfile.TemporaryDirectory(prefix="hylki-sync-resource-", dir=Path.home()) as temp:
        scratch = Path(temp)
        worktree = scratch / "source"
        command("git", "worktree", "add", "--detach", worktree, commit, cwd=repo)
        try:
            imap = worktree / "src/worker/imap"
            (imap / "sync_resource_probe.rs").write_bytes((HERE / "probe.rs").read_bytes())
            with imap.with_suffix(".rs").open("a") as module:
                module.write("\n#[cfg(test)]\nmod sync_resource_probe;\n")
            target = args.target_dir.resolve() if args.target_dir else scratch / "target"
            box = ("distrobox", "enter", "claude", "--")
            # Keep Cargo's private target outside the measured data tree.
            build = ("env", f"CARGO_TARGET_DIR={target}", "cargo", "test", "--offline",
                     "--bin", "hylki", "--no-run", "--message-format=json")
            build_stdout = command(*box, "bash", "-lc", f"cd {shlex.quote(str(worktree))} && {shlex.join(build)}",
                                   capture=True)
            binaries = [entry["executable"] for line in build_stdout.splitlines()
                        if line.startswith("{") and (entry := json.loads(line)).get("executable")
                        and entry["target"]["name"] == "hylki" and entry["profile"]["test"]]
            binary, = binaries
            command("podman", "build", "-t", image, HERE)
            for repeat in range(1, args.runs + 1):
                name = f"{image.rsplit('/', 1)[1]}-{repeat}"
                try:
                    command("podman", "run", "--rm", "-d", "--name", name, "-p",
                            "127.0.0.1::993", image)
                    binding = command("podman", "port", name, "993/tcp", capture=True)
                    host, _, port = binding.rpartition(":")
                    if host != "127.0.0.1":
                        raise RuntimeError(f"unexpected IMAP binding {binding}")
                    version = command("podman", "exec", name, "dovecot", "--version", capture=True)
                    total = seed(int(port))
                    (output / f"run-{repeat}.json").write_text(json.dumps({
                        "commit": commit, "dovecot": version, "messages": 1250, "raw_mime_bytes": total,
                        "attachments": 50, "attachment_bytes": 50 * 256 * 1024, "period_s": PERIOD,
                        "build": shlex.join(build), "kernel": os.uname().release,
                        "cpu_tick_hz": os.sysconf("SC_CLK_TCK"),
                    }, indent=2) + "\n")
                    command(*box, "python3", HERE / "run.py", "measure", binary,
                            scratch / f"state-{repeat}", port, output / f"run-{repeat}")
                finally:
                    command("podman", "rm", "-f", "--ignore", name)
        finally:
            try:
                command("podman", "image", "rm", "--ignore", image)
            finally:
                # This removes only the detached checkout created above.
                command("git", "worktree", "remove", "--force", worktree, cwd=repo)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path, help="new directory for the run CSV, log and metadata")
    parser.add_argument("--ref", default="origin/main")
    parser.add_argument("--runs", type=int, default=2)
    parser.add_argument("--target-dir", type=Path, help="optional private Cargo target to reuse")
    if len(os.sys.argv) > 1 and os.sys.argv[1] == "measure":
        _, _, binary, base, port, output = os.sys.argv
        measure(Path(binary), Path(base), int(port), Path(output))
    else:
        options = parser.parse_args()
        if options.runs < 2:
            parser.error("provide at least two repeats")
        run(options)
