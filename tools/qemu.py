#!/usr/bin/env python3
"""Tiny QEMU/QMP test driver for Vader.

Starts an OVMF virtual machine with a shared ESP directory, a QMP socket and
optional extra drives, then lets you capture screenshots and inject keyboard
or mouse input from the command line.

Examples:
    tools/qemu.py start --esp esp --iso ~/Downloads
    tools/qemu.py start --esp esp --data image.raw --resolution 1024x768
    tools/qemu.py start --esp esp --display gtk
    tools/qemu.py shot  shot.png
    tools/qemu.py key   Down Down Enter
    tools/qemu.py mouse 900 420
    tools/qemu.py click 900 420
    tools/qemu.py stop
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import signal
import socket
import subprocess
import sys
import time
from pathlib import Path

OVMF_CODE = "/usr/share/OVMF/OVMF_CODE_4M.fd"
OVMF_VARS = "/usr/share/OVMF/OVMF_VARS_4M.fd"
STATE = Path(os.environ.get("VADER_QEMU_STATE", "/tmp/vader-qemu"))

QCODES = {
    "Esc": "esc",
    "Enter": "ret",
    "Up": "up",
    "Down": "down",
    "Left": "left",
    "Right": "right",
    "Home": "home",
    "End": "end",
    "PageUp": "pgup",
    "PageDown": "pgdn",
    "Tab": "tab",
    "Space": "spc",
    "Backspace": "backspace",
    "F10": "f10",
    "F12": "f12",
    "A": "a",
    "B": "b",
    "C": "c",
    "D": "d",
    "E": "e",
    "F": "f",
    "G": "g",
    "H": "h",
    "I": "i",
    "J": "j",
    "K": "k",
    "L": "l",
    "M": "m",
    "N": "n",
    "O": "o",
    "P": "p",
    "Q": "q",
    "R": "r",
    "S": "s",
    "T": "t",
    "U": "u",
    "V": "v",
    "W": "w",
    "X": "x",
    "Y": "y",
    "Z": "z",
    "1": "1",
    "2": "2",
    "3": "3",
    "4": "4",
    "5": "5",
    "6": "6",
    "7": "7",
    "8": "8",
    "9": "9",
    "0": "0",
}

# Linux keycodes for QEMU's send-key "qcode" naming ("down" etc.).
QCODE_FIXUPS = {"ret": "ret", "esc": "esc", "pgup": "pgup", "pgdn": "pgdn", "spc": "spc"}


class Qmp:
    def __init__(self, path: Path):
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.connect(str(path))
        self.file = self.sock.makefile("rwb")
        greeting = json.loads(self.file.readline().decode())
        if "QMP" not in greeting:
            raise RuntimeError(f"unexpected QMP greeting: {greeting}")
        self.cmd("qmp_capabilities")

    def cmd(self, execute: str, arguments: dict | None = None):
        message = {"execute": execute}
        if arguments:
            message["arguments"] = arguments
        self.file.write((json.dumps(message) + "\n").encode())
        self.file.flush()
        while True:
            line = json.loads(self.file.readline().decode())
            if "return" in line:
                return line["return"]
            if "error" in line:
                raise RuntimeError(f"{execute}: {line['error']}")
            # Ignore asynchronous events.

    def close(self):
        try:
            self.sock.close()
        except OSError:
            pass


def state_dir() -> Path:
    STATE.mkdir(parents=True, exist_ok=True)
    return STATE


def qmp_path() -> Path:
    return state_dir() / "qmp.sock"


def pid_path() -> Path:
    return state_dir() / "qemu.pid"


def running_pid() -> int | None:
    path = pid_path()
    if not path.exists():
        return None
    try:
        pid = int(path.read_text().strip())
        os.kill(pid, 0)
        return pid
    except (ValueError, ProcessLookupError, PermissionError):
        return None


def cmd_start(args) -> int:
    if running_pid() is not None:
        print("QEMU is already running; stop it first", file=sys.stderr)
        return 1
    shutil.rmtree(STATE, ignore_errors=True)
    STATE.mkdir(parents=True, exist_ok=True)

    if args.usb_image:
        boot_drive = Path(args.usb_image).resolve()
        if not boot_drive.exists():
            print(f"missing USB image {boot_drive}", file=sys.stderr)
            return 1
        boot_arg = f"if=none,id=vaderusb,format=raw,file={boot_drive}"
    else:
        esp = Path(args.esp).resolve()
        if not (esp / "EFI" / "BOOT" / "BOOTX64.EFI").exists():
            print(f"missing {esp}/EFI/BOOT/BOOTX64.EFI", file=sys.stderr)
            return 1
        boot_arg = f"format=raw,file=fat:rw:{esp}"

    vars_file = state_dir() / "OVMF_VARS.fd"
    shutil.copyfile(args.ovmf_vars, vars_file)

    if args.resolution:
        try:
            width, height = (int(v) for v in args.resolution.lower().split("x", 1))
        except ValueError:
            print(f"bad --resolution {args.resolution!r}; expected WIDTHxHEIGHT", file=sys.stderr)
            return 1
        if (width, height) != (1024, 768):
            print(
                f"unsupported --resolution {args.resolution!r}: "
                "only 1024x768 is available with the OVMF cirrus adapter",
                file=sys.stderr,
            )
            return 1
        # OVMF's stdvga driver only exposes its largest VBE mode (2048x2048),
        # while its cirrus driver exposes exactly 1024x768.
        display_args = ["-vga", "cirrus"]
    else:
        display_args = ["-vga", args.vga]

    accel = "kvm" if args.kvm and os.access("/dev/kvm", os.R_OK | os.W_OK) else "tcg"
    qemu = [
        args.qemu,
        "-machine",
        args.machine,
        "-m",
        str(args.mem),
        "-smp",
        str(args.smp),
        "-accel",
        accel,
        "-cpu",
        "host" if accel == "kvm" else "max",
        "-drive",
        f"if=pflash,format=raw,readonly=on,file={args.ovmf_code}",
        "-drive",
        f"if=pflash,format=raw,file={vars_file}",
        "-drive",
        boot_arg,
    ]
    for extra in args.data:
        qemu += ["-drive", f"format=raw,file={Path(extra).resolve()}"]
    qemu += [
        "-device",
        "qemu-xhci",
    ]
    if args.usb_image:
        # Attach the USB image as removable mass storage, matching a real
        # flash drive. Windows Setup only loads Autounattend.xml from
        # removable media.
        qemu += ["-device", "usb-storage,drive=vaderusb,removable=on"]
    qemu += [
        "-device",
        "usb-kbd,id=vader-kbd",
    ]
    if args.pointer in ("tablet", "both"):
        qemu += ["-device", "usb-tablet,id=vader-tablet"]
    if args.pointer in ("mouse", "both"):
        qemu += ["-device", "usb-mouse,id=vader-mouse"]
    qemu += display_args + [
        "-display",
        args.display,
        "-no-reboot",
        "-qmp",
        f"unix:{qmp_path()},server=on,wait=off",
        "-chardev",
        f"file,id=vaderdbg,path={state_dir() / 'debugcon.log'}",
        "-device",
        "isa-debugcon,iobase=0xe9,chardev=vaderdbg",
        "-chardev",
        f"file,id=ovmfdbg,path={state_dir() / 'ovmf-debug.log'}",
        "-device",
        "isa-debugcon,iobase=0x402,chardev=ovmfdbg",
    ]
    for extra in args.extra:
        qemu.append(extra)

    log = open(state_dir() / "qemu.log", "wb")
    env = dict(os.environ)
    if args.display == "gtk" and env.get("DISPLAY"):
        # The GTK Wayland backend garbles the 24-bit cirrus scanout, while
        # X11/XWayland renders it correctly. Prefer X11 whenever available.
        env["GDK_BACKEND"] = "x11"
    proc = subprocess.Popen(
        qemu, stdout=log, stderr=subprocess.STDOUT, start_new_session=True, env=env
    )
    pid_path().write_text(str(proc.pid))
    for _ in range(100):
        if qmp_path().exists():
            break
        if proc.poll() is not None:
            print("QEMU exited during startup:", file=sys.stderr)
            print((state_dir() / "qemu.log").read_text(errors="replace"), file=sys.stderr)
            return 1
        time.sleep(0.05)
    else:
        print("timed out waiting for QMP socket", file=sys.stderr)
        return 1
    print(f"started QEMU pid={proc.pid} accel={accel} state={STATE}")
    if args.boot_delay:
        time.sleep(args.boot_delay)
    return 0


def with_qmp(fn) -> int:
    qmp = Qmp(qmp_path())
    try:
        return fn(qmp)
    finally:
        qmp.close()


def cmd_shot(args) -> int:
    def go(qmp: Qmp) -> int:
        out = Path(args.out).resolve()
        out.parent.mkdir(parents=True, exist_ok=True)
        qmp.cmd("screendump", {"filename": str(out), "format": "png"})
        print(f"saved {out}")
        return 0

    return with_qmp(go)


def key_press(qmp: Qmp, name: str, hold_ms: int = 60) -> None:
    if len(name) == 1:
        qcode = name.lower()
    else:
        qcode = QCODES.get(name, name)
    qmp.cmd("send-key", {"keys": [{"type": "qcode", "data": qcode}], "hold-time": hold_ms})


def cmd_key(args) -> int:
    def go(qmp: Qmp) -> int:
        for name in args.keys:
            key_press(qmp, name)
            time.sleep(args.delay)
        return 0

    return with_qmp(go)


def send_abs(qmp: Qmp, x: int, y: int) -> None:
    # QEMU absolute pointer axes are in the range 0..0x7fff. The event must be
    # addressed to the USB tablet explicitly; otherwise QEMU routes it to the
    # default PS/2 relative mouse.
    x = max(0, min(0x7FFF, x))
    y = max(0, min(0x7FFF, y))
    qmp.cmd(
        "input-send-event",
        {
            "device": "vader-tablet",
            "events": [
                {"type": "abs", "data": {"axis": "x", "value": x}},
                {"type": "abs", "data": {"axis": "y", "value": y}},
            ],
        },
    )


def cmd_mouse(args) -> int:
    def go(qmp: Qmp) -> int:
        send_abs(qmp, args.x, args.y)
        return 0

    return with_qmp(go)


def cmd_click(args) -> int:
    def go(qmp: Qmp) -> int:
        send_abs(qmp, args.x, args.y)
        time.sleep(0.05)
        qmp.cmd(
            "input-send-event",
            {
                "device": "vader-tablet",
                "events": [{"type": "btn", "data": {"down": True, "button": "left"}}],
            },
        )
        time.sleep(0.08)
        qmp.cmd(
            "input-send-event",
            {
                "device": "vader-tablet",
                "events": [{"type": "btn", "data": {"down": False, "button": "left"}}],
            },
        )
        return 0

    return with_qmp(go)


def cmd_stop(args) -> int:
    pid = running_pid()
    if pid is None:
        shutil.rmtree(STATE, ignore_errors=True)
        return 0
    try:
        with_qmp(lambda q: (q.cmd("quit"), 0)[1])
    except Exception:
        pass
    time.sleep(0.2)
    try:
        os.killpg(pid, signal.SIGTERM)
    except (ProcessLookupError, PermissionError):
        pass
    pid_path().unlink(missing_ok=True)
    print("stopped")
    return 0


def cmd_status(args) -> int:
    pid = running_pid()
    print(f"pid={pid}" if pid else "not running")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--state", default=os.environ.get("VADER_QEMU_STATE", "/tmp/vader-qemu"))
    sub = parser.add_subparsers(dest="command", required=True)

    p = sub.add_parser("start", help="start QEMU")
    p.add_argument("--esp", default="esp")
    p.add_argument("--usb-image", help="boot from this raw USB image (ESP + NTFS) instead of --esp")
    p.add_argument("--data", action="append", default=[], help="extra raw disk image (one per flag)")
    p.add_argument("--mem", type=int, default=1024)
    p.add_argument("--smp", type=int, default=2)
    p.add_argument("--qemu", default="qemu-system-x86_64")
    p.add_argument("--machine", default="q35")
    p.add_argument("--vga", default="std")
    p.add_argument("--resolution", metavar="WxH", help="use a fixed screen resolution (currently 1024x768 via cirrus)")
    p.add_argument("--display", default="none", help="QEMU display backend (none, gtk, sdl, ...); default is headless")
    p.add_argument("--ovmf-code", default=OVMF_CODE)
    p.add_argument("--ovmf-vars", default=OVMF_VARS)
    p.add_argument("--no-kvm", dest="kvm", action="store_false")
    p.add_argument("--pointer", choices=["tablet", "mouse", "both", "none"], default="tablet")
    p.add_argument("--boot-delay", type=float, default=3.0)
    p.add_argument("--extra", action="append", default=[], help="extra raw QEMU arguments (one per flag)")
    p.set_defaults(func=cmd_start)

    p = sub.add_parser("shot", help="save a PNG screenshot")
    p.add_argument("out")
    p.set_defaults(func=cmd_shot)

    p = sub.add_parser("key", help="press keys (Down, Enter, Esc, A, ...)")
    p.add_argument("--delay", type=float, default=0.15)
    p.add_argument("keys", nargs="+")
    p.set_defaults(func=cmd_key)

    p = sub.add_parser("mouse", help="move absolute pointer to raw axis values 0..0x7fff")
    p.add_argument("x", type=int)
    p.add_argument("y", type=int)
    p.set_defaults(func=cmd_mouse)

    p = sub.add_parser("click", help="click at raw absolute axis values 0..0x7fff")
    p.add_argument("x", type=int)
    p.add_argument("y", type=int)
    p.set_defaults(func=cmd_click)

    p = sub.add_parser("stop", help="stop QEMU")
    p.set_defaults(func=cmd_stop)

    p = sub.add_parser("status", help="show QEMU status")
    p.set_defaults(func=cmd_status)

    args = parser.parse_args()
    STATE = Path(args.state)
    if args.command == "start":
        return args.func(args)
    if args.command == "status":
        return args.func(args)
    if args.command == "stop":
        return args.func(args)
    if not qmp_path().exists() or running_pid() is None:
        print("QEMU is not running", file=sys.stderr)
        return 1
    return args.func(args)


if __name__ == "__main__":
    sys.exit(main())
