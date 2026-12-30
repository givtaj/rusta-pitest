#!/usr/bin/env python3
"""Types the lines of a reader's file into a new shell, one after the other, as a person does, and prints what the screen shows.

   python3 type.py LINES RAW SHELL ARGUMENT...

A line goes in when the shell's prompt is back, or when a program asks something and waits for the answer.
"  # guess" at the end of a line is the reader's own mark and is not typed. A line that starts with "CLICK: "
can't be typed, so it is only printed. RAW gets everything that came, byte for byte."""
import fcntl, os, pty, re, select, signal, struct, sys, termios, time

LIMIT = 1500  # seconds for one line
PASS, FAIL = "PASS — GET /health returned 200 (expected 200)", "FAIL — GET /health returned 200 (expected 204)"
CODES = re.compile(r"\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b[()][0-9A-B]|\x1b[=>78]|\x07")
READY = re.compile(r"\((\d+)\) stranger\$ \Z")

lines = [re.sub(r"\s+# guess\s*$", "", line.rstrip("\n")) for line in open(sys.argv[1], encoding="utf-8") if line.strip()]
raw, shell = open(sys.argv[2], "wb"), sys.argv[3:]
pid, terminal = pty.fork()
if pid == 0:
    os.environ["TERM"] = "xterm-256color"
    os.execvp(shell[0], shell)
fcntl.ioctl(terminal, termios.TIOCSWINSZ, struct.pack("HHHH", 50, 200, 0, 0))


def answer(limit=LIMIT):
    """Reads until the prompt is back, a program waits for an answer, the shell is gone or the time is over."""
    got, text, begin, last = b"", "", time.time(), time.time()
    while time.time() - begin < limit:
        if select.select([terminal], [], [], 0.3)[0]:
            try:
                data = os.read(terminal, 65536)
            except OSError:
                data = b""
            if not data:
                return text, "gone"
            raw.write(data); raw.flush()
            got += data; last = time.time()
            continue
        text = CODES.sub("", got.decode("utf-8", "replace"))
        if READY.search(text):
            return text, "ready"
        if time.time() - last > 4 and re.search(r"[>?:\]] ?\Z", text):
            return text, "asks"
    return text, "still running"


def show(text):
    """What stays on the screen. Of a line that was written over again and again only the last state, and of a long answer the two ends."""
    rows = []
    for row in text.replace("\r\n", "\n").split("\n"):
        parts = [p.rstrip() for p in row.split("\r") if p.strip()]
        rows.append("" if row.startswith("%   ") else (parts or [""])[-1][:200])  # "%   ": zsh's own mark
    while rows and not rows[-1]:
        rows.pop()
    if len(rows) > 60:
        rows = rows[:20] + ["      ... %d lines more ..." % (len(rows) - 55)] + rows[-35:]
    print("\n".join(rows), flush=True)


def say(line):
    os.write(terminal, line.encode() + b"\r")


answer(6)  # the shell's own start
# Our own prompt says how the last command ended. Its two halves keep the typed line from looking like the prompt.
say("PS1='(%s) stran''ger$ '" % ("%?" if "zsh" in " ".join(shell) else "$?"))
_, state = answer(30)
if state != "ready":
    sys.exit("the shell did not take our prompt")
begin, screens = time.time(), []
for line in lines:
    now = time.strftime("%H:%M:%S")
    if line.startswith("CLICK: "):
        print("\n[%s] not typed, a click: %s" % (now, line[7:]), flush=True)
        continue
    if state == "asks" and len(line) > 3:
        print("\nSTOP: it waits for an answer, and the reader has none", flush=True)
        break
    print("\n[%s] %s %s" % (now, "the answer:" if state == "asks" else "$", line), flush=True)
    start = time.time()
    say(line)
    text, state = answer()
    text = text.split("\n", 1)[1] if "\n" in text else ""  # without the typed line itself
    ended = READY.search(text)
    show(READY.sub("", text))
    screens.append((line, READY.sub("", text)))
    print("    (%.1f s, %s)" % (time.time() - start, "ended with " + ended.group(1) if ended else state), flush=True)
    if state in ("gone", "still running"):
        print("\nSTOP: the shell did not come back", flush=True)
        break
shown = "\n".join(text for _, text in screens)
code = screens[-1][1].split()[0] if screens and screens[-1][0] == "echo $?" else "not asked"
print("\nRESULT of %s: PASS line %s, FAIL line %s, exit code after it %s, %d s from the first line to the last" % (
    os.path.basename(sys.argv[1]), "came" if PASS in shown else "DID NOT COME", "came" if FAIL in shown else "DID NOT COME", code, time.time() - begin))
os.kill(pid, signal.SIGHUP)
