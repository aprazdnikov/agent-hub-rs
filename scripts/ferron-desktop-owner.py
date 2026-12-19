"""Linux/X11 regression. Run under Xvfb or an isolated desktop without networking."""
import ctypes as c
import json
import os
import socket
import uuid
from pathlib import Path
import re
import subprocess as sp
import sys
import tempfile
import time


def close_window(window):
    """Send the window manager's normal close request only to the test window."""
    x = c.CDLL("libX11.so.6")
    x.XOpenDisplay.restype = c.c_void_p
    display = c.c_void_p(x.XOpenDisplay(None))
    assert display.value

    class Message(c.Structure):
        _fields_ = [("type", c.c_int), ("serial", c.c_ulong), ("sent", c.c_int),
                    ("display", c.c_void_p), ("window", c.c_ulong),
                    ("kind", c.c_ulong), ("format", c.c_int), ("data", c.c_long * 5)]

    msg = Message()
    msg.type, msg.display, msg.window, msg.format = 33, display, window, 32
    msg.kind = x.XInternAtom(display, b"WM_PROTOCOLS", 0)
    msg.data[0] = x.XInternAtom(display, b"WM_DELETE_WINDOW", 0)
    assert x.XSendEvent(display, c.c_ulong(window), 0, 0, c.byref(msg))
    x.XCloseDisplay(display)


def run(home, order):
    env = dict(HOME=str(home), AGENT_HUB_ISOLATED_PROFILE=str(home),
               XDG_CONFIG_HOME=str(home / "config"), XDG_DATA_HOME=str(home / "data"),
               XDG_CACHE_HOME=str(home / "cache"), XDG_RUNTIME_DIR=str(home),
               LANG="C.UTF-8", PATH="/usr/bin:/bin", DISPLAY=os.environ["DISPLAY"],
               XAUTHORITY=os.environ.get("XAUTHORITY", str(Path.home() / ".Xauthority")),
               LIBGL_ALWAYS_SOFTWARE="1")
    data = home / "data/agent-hub"
    data.mkdir(parents=True)
    (data / "topics.tasks.json").write_text('{"version":1,"next_id":1,"tasks":[]}')
    binary = Path(sys.argv[1]).resolve()

    def hub(arg):
        return sp.check_output([binary, arg], env=env, cwd=home, timeout=10).strip()

    def window():
        tree = sp.check_output(["xwininfo", "-root", "-tree"], env=env, text=True)
        for wid in re.findall(r'(0x[0-9a-f]+) "[^"]*[Aa]gent[- ]?[Hh]ub', tree):
            prop = sp.run(["xprop", "-id", wid, "_NET_WM_PID"], env=env,
                          capture_output=True, text=True)
            if prop.stdout.strip().endswith("= " + str(gui.pid)):
                return int(wid, 16)
        return None

    owner = hub("--start-service") if order == "ide" else None
    gui = sp.Popen([binary], env=env, cwd=home)
    try:
        if order == "race":
            owner = hub("--start-service")
        for _ in range(160):
            assert gui.poll() is None, gui.returncode
            wid = window()
            if wid:
                break
            time.sleep(.05)
        assert wid, "Desktop did not show a window"
        assert (data / "run/owner.sock").is_socket()
        hub("--open-desktop")
        pid = hub("--start-service")
        assert owner in (None, pid) and int(pid) != gui.pid
        with socket.socket(socket.AF_UNIX) as ipc:
            ipc.settimeout(3)
            ipc.connect(str(data / "run/ferron.sock"))
            stream = ipc.makefile("rb")

            def call(method, **params):
                frame = dict(jsonrpc="2.0", id="1", method=method, params=params)
                ipc.sendall(json.dumps(frame).encode() + b"\n")
                return json.loads(stream.readline())["result"]

            hello = call("system.hello", client="ferron", min_version="1.0", max_version="1.0")
            assert hello["capabilities"] == ["tasks.read"]
            for _ in range(50):
                reply = call("access.request", root=str(home), operation_id=str(uuid.uuid4()),
                             actions=["tasks.read"])
                if reply["state"] == "pending":
                    break
                assert reply["state"] == "desktop_required"
                time.sleep(.1)
            assert reply["state"] == "pending"
            time.sleep(.4)
            assert call("access.status", request_id=reply["request_id"])["state"] == "pending"
            stream.close()
        close_window(wid)
        assert gui.wait(timeout=8) == 0
        assert hub("--start-service") == pid
        hub("--stop-idle-service")
        assert not (data / "run/owner.sock").exists()
        logs = "".join(p.read_text() for p in (data / "logs").glob("*.log"))
        assert logs.count("opening task storage for cold recovery") == 1, logs
        print(order, "desktop", gui.pid, "service", int(pid), "one cold recovery")
    finally:
        if gui.poll() is None:
            gui.terminate()
            gui.wait(timeout=5)
        if (data / "run/owner.sock").exists():
            hub("--stop-idle-service")


if __name__ == "__main__":
    for scenario in ("desktop", "ide", "race"):
        with tempfile.TemporaryDirectory(dir=Path("target").resolve()) as folder:
            run(Path(folder), scenario)
