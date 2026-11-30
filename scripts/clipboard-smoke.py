#!/usr/bin/env python3
"""Exercise real Herdr copies and Feedr's broker with an isolated PTY and clipboard."""
import base64
import fcntl
import json
import os
from pathlib import Path
import pty
import re
import signal
import socket
import struct
import subprocess
import sys
import tempfile
import termios
import threading
import time


def wait_for(read, predicate, reason):
    deadline = time.monotonic() + 8
    while time.monotonic() < deadline:
        try:
            value = read()
            if predicate(value):
                return value
        except (OSError, ValueError):
            pass
        time.sleep(0.04)
    raise AssertionError(reason)


def request(path, header, method, params=None):
    with socket.socket(socket.AF_UNIX) as stream:
        stream.settimeout(4)
        stream.connect(str(path))
        payload = {**header, "method": method, "params": {} if params is None else params}
        stream.sendall(json.dumps(payload).encode() + b"\n")
        with stream.makefile("rb") as reply:
            return json.loads(reply.readline())


def result(reply):
    assert reply.get("ok", True) and not reply.get("error"), reply
    return reply["result"]


def run(feedr, herdr, root):
    feedr_socket, herdr_socket = root / "feedr.sock", root / "herdr.sock"
    config = root / "herdr.toml"
    copied = root / "clipboard"
    helpers = root / "bin"
    helpers.mkdir()
    home = root / "home"
    home.mkdir()
    env = {
        "PATH": f"{helpers}{os.pathsep}{os.environ['PATH']}",
        "HOME": str(home),
        "XDG_CONFIG_HOME": str(home / ".config"),
        "XDG_STATE_HOME": str(home / ".local/state"),
        "XDG_DATA_HOME": str(home / ".local/share"),
        "HERDR_CONFIG_PATH": str(config),
        "HERDR_SOCKET_PATH": str(herdr_socket),
        "FEEDR_DATA_DIR": str(root),
        "DO_NOT_TRACK": "1",
        "DISPLAY": ":synthetic",
        "TERM": "xterm-256color",
    }
    shim = (
        f"#!{sys.executable}\n"
        "import os, sys\n"
        "from pathlib import Path\n"
        f"destination = Path({str(copied)!r})\n"
        "temporary = destination.with_suffix('.' + str(os.getpid()))\n"
        "temporary.write_bytes(sys.stdin.buffer.read())\n"
        "temporary.replace(destination)\n"
    )
    for name in ("pbcopy", "wl-copy", "xclip", "xsel"):
        path = helpers / name
        path.write_text(shim)
        path.chmod(0o700)
    (helpers / "pbpaste").write_text("#!/bin/sh\nexit 0\n")
    (helpers / "pbpaste").chmod(0o700)
    config.write_text(
        """onboarding = false
[terminal]
default_shell = "/bin/sh"
shell_mode = "non_login"
[ui]
copy_on_select = true
pane_borders = false
pane_outer_borders = false
pane_gaps = false
[update]
version_check = false
manifest_check = false
"""
    )

    def broker(method, params=None):
        return request(feedr_socket, {"version": 1}, method, params)

    def api(method, params=None):
        return result(request(herdr_socket, {"id": "clipboard-smoke"}, method, params))

    def snapshot():
        return api("session.snapshot")["snapshot"]

    def desktop(session=None, kind="Clipboard"):
        return result(broker("desktop.snapshot", {
            "filters": {"available_only": True, "kinds": [kind]},
            "columns": [{"session_id": session, "limit": 30}],
        }))

    def posts():
        return desktop()["snapshot"]["posts"]

    with (root / "broker.log").open("w") as log:
        server = subprocess.Popen([feedr, "serve"], env=env, stdout=log, stderr=log)
        try:
            wait_for(lambda: broker("ping"), lambda v: v["ok"], "Feedr did not start")
            pid, master = pty.fork()
            if pid == 0:
                os.chdir(root)
                fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", 45, 150, 0, 0))
                os.execve(herdr, [herdr], env)

            presentation = bytearray()

            def drain():
                try:
                    while data := os.read(master, 65536):
                        presentation.extend(data)
                except OSError:
                    pass

            threading.Thread(target=drain, daemon=True).start()
            try:
                first = wait_for(snapshot, lambda s: s["focused_pane_id"], "Missing initial pane")
                api("pane.split", {
                    "target_pane_id": first["focused_pane_id"],
                    "direction": "right", "focus": False, "cwd": str(root),
                })
                panes = next(layout["panes"] for layout in snapshot()["layouts"] if len(layout["panes"]) == 2)
                panes.sort(key=lambda pane: pane["rect"]["x"])
                # Command output starts on the first row. Only synthetic text
                # reaches the mocked clipboard, including the OSC 52 case.
                def pane_output(pane, command):
                    api("pane.send_text", {"pane_id": pane["pane_id"], "text": command})
                    api("pane.send_keys", {"pane_id": pane["pane_id"], "keys": ["Enter"]})

                locations = {}

                def copy(pane, text):
                    command = f"printf '\\033[2J\\033[H{text}\\n'"
                    pane_output(pane, command)
                    pane_id = pane["pane_id"]
                    wait_for(
                        lambda: api("pane.read", {
                            "pane_id": pane_id, "source": "visible", "format": "text", "strip_ansi": True,
                        })["read"]["text"],
                        lambda contents: contents.splitlines() and contents.splitlines()[0].strip() == text,
                        "Synthetic text was not on the first line",
                    )
                    copied.unlink(missing_ok=True)
                    # New Herdr clients lay out panes independently of the
                    # server. Use the cursor placement in the rendered frame.
                    if pane_id not in locations:
                        needle = re.compile(
                            rb"\x1b\[(\d+);(\d+)H(?:\x1b\[[0-9;]*m)*" + re.escape(text.encode())
                        )
                        fills = wait_for(
                            lambda: needle.findall(bytes(presentation)), bool, "Fixture text never rendered",
                        )
                        locations[pane_id] = tuple(map(int, fills[-1]))
                    y, x = locations[pane_id]
                    end = x + len(text) - 1
                    for code, col, suffix in [(0, x, "M"), (32, end, "M"), (0, end, "m")]:
                        os.write(master, f"\x1b[<{code};{col};{y}{suffix}".encode())
                        time.sleep(0.08)
                    wait_for(copied.read_text, lambda data: data == text, "Herdr did not copy the selected text")

                assert desktop()["snapshot"]["clipboard_sync"] is True
                assert desktop()["snapshot"]["discovery"]["enabled"] is False
                for pane, text in zip(panes, ("LEFTFEEDRCLIPBOARD", "RIGHTFEEDRCLIPBOARD"), strict=True):
                    copy(pane, text)
                    matching = wait_for(
                        posts, lambda cards: any(p.get("clipboard") == text for p in cards),
                        "Clipboard feed did not refresh",
                    )
                    post = next(p for p in matching if p.get("clipboard") == text)
                    assert post["context"]["pane_id"] == pane["pane_id"]
                    assert post["title"] == "Clipboard" and post["body"] == ""
                    assert desktop(post["session_id"])["snapshot"]["posts"] == [post]
                    assert desktop(kind="Image")["snapshot"]["posts"] == []
                    assert result(broker("snapshot"))["total"] == 0
                    assert not broker("get", {"id": post["id"]})["ok"]
                    assert not broker("update", {"id": post["id"], "expected_revision": 1, "read": True})["ok"]
                    updated = result(broker("update", {
                        "id": post["id"], "expected_revision": 1, "read": True, "include_clipboard": True,
                    }))
                    assert updated["read"] and updated["clipboard"] == text

                invalid = {"socket": str(root / "unconnected.sock"), "pane_id": panes[0]["pane_id"], "text": "UNROUTABLE"}
                assert not broker("clipboard.ingest", invalid)["ok"]
                invalid.update(socket=str(herdr_socket), terminal_id="wrong-terminal")
                assert not broker("clipboard.ingest", invalid)["ok"]

                payload = base64.b64encode(b"PANE_PROGRAM_OSC52").decode()
                pane_output(panes[1], f"printf '\\033]52;c;{payload}\\007'")
                wait_for(copied.read_text, lambda text: text == "PANE_PROGRAM_OSC52", "Fixture OSC 52 did not copy")
                assert len(posts()) == 2

                # A real copy still reaches the desktop with sync off.
                assert result(broker("clipboard.configure", False)) is False
                copy(panes[1], "DISABLEDCLIPBOARD")
                invalid.pop("terminal_id")
                assert result(broker("clipboard.ingest", invalid)) is False
                assert desktop()["snapshot"]["clipboard_sync"] is False
                assert len(posts()) == 2
            finally:
                subprocess.run([herdr, "server", "stop"], env=env, capture_output=True, timeout=5)
                try:
                    os.kill(pid, signal.SIGTERM)
                except ProcessLookupError:
                    pass
                os.waitpid(pid, 0)
                os.close(master)
        finally:
            server.terminate()
            server.wait(timeout=5)
    # Settings and existing snippets survive a broker restart.
    saved = subprocess.run([feedr, "list"], env=env, capture_output=True, text=True, timeout=12, check=True)
    try:
        persisted = json.loads(saved.stdout)
        assert persisted["clipboard_sync"] is False and persisted["total"] == 2
    finally:
        subprocess.run([feedr, "stop"], env=env, capture_output=True, timeout=8)


if __name__ == "__main__":
    feedr_binary, herdr_binary = (str(Path(arg).resolve(strict=True)) for arg in sys.argv[1:])
    with tempfile.TemporaryDirectory(prefix="feedr-clip-", dir="/tmp") as directory:
        run(feedr_binary, herdr_binary, Path(directory))
    print("Clipboard smoke passed (split panes, live feed, OSC 52 exclusion, opt-out and persistence).")
