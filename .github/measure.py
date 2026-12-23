"""Why do hosted Macs lose short stretches of a timing test? Starts the same programs in several ways, by turns:

  now      as the job starts them
  app      as a launchd job of their own, with ProcessType Interactive and LegacyTimers (exact timers)
  prefix   with "taskpolicy -a" in front
  utility  in the low class "utility"

No way changes a setting of the machine. In each way it runs:

  sleep  waits of 1 ms, like the program's own: how late each ends, and how much of that time the thread
         was ready to run but had no processor
  spin   only reads the clock: a gap means that the processor was taken away
  test   one single try of the timing test, with a look every 5 ms at the program that sends the requests:
         when it stood still for 15 ms or more, was one of its threads ready to run without a processor?

usage: measure.py BINARY SECONDS WAYS PARTS      (WAYS and PARTS are lists with commas)
First it shows the class of a program started in each of the four ways.
"""
import ctypes, json, os, plistlib, re, select, statistics, subprocess, sys, tempfile, time

TEST = "rate_mode_starts_999_per_mille_of_offers_at_the_accepted_ceiling"
BIG = 10.0  # ms; the program gives up a request that would start more than 20 ms late
LIBPROC = ctypes.CDLL("/usr/lib/libproc.dylib")
WORDS = (ctypes.c_uint64 * 64)()  # struct rusage_info_v4: a 16-byte id, then 64-bit fields
USER, SYSTEM, QOS, RUNNABLE = 2, 3, 20, 36
CLASSES = ["default", "maintenance", "background", "utility", "legacy", "user initiated", "user interactive"]
BASE = (ctypes.c_uint32 * 2)()
ctypes.CDLL(None).mach_timebase_info(BASE)
TICK = BASE[0] / BASE[1] / 1e6  # one tick of the machine's clock in ms


def used(pid):
    """Processor time a program has had, and the time its threads were ready without a processor, in ms; None when it is gone."""
    if LIBPROC.proc_pid_rusage(pid, 4, WORDS):
        return None
    cpu = WORDS[USER] + WORDS[SYSTEM]
    return cpu * TICK, (WORDS[RUNNABLE] - cpu) * TICK


def waited():
    return used(os.getpid())[1]


def watch(done, limit=60):
    """Follows the program that sends the requests and returns each time it stood still: how long, and how long
    its threads were ready without a processor in that time."""
    looks, end = [], time.monotonic() + limit
    while not done() and time.monotonic() < end:
        found = subprocess.run(["pgrep", "-n", "-x", "rusta-pitest"], capture_output=True, text=True).stdout.split()
        if not found:
            time.sleep(0.05)
            continue
        these = []
        while (now := used(int(found[0]))) and time.monotonic() < end:
            these.append((time.monotonic() * 1000, *now))
            time.sleep(0.005)
        looks = max(looks, these, key=len)  # the run itself, not the short second start that is refused at once
    if len(looks) < 200:
        return None
    steps = [(b[0] - a[0], b[1] - a[1]) for a, b in zip(looks, looks[1:])]
    busy = statistics.median(c / d for d, c in steps if d > 0)
    # the test sends for 5 s: the 5 s in which the program used the most processor time
    ends, begin, most = 0, 0, -1.0
    for a, first in enumerate(looks):
        while ends < len(looks) - 1 and looks[ends][0] < first[0] + 5000:
            ends += 1
        if looks[ends][1] - first[1] > most:
            begin, most = first[0], looks[ends][1] - first[1]
    stills, i = [], 0
    while i < len(steps):
        j = i
        while j < len(steps) and steps[j][1] < 0.1 * busy * steps[j][0]:
            j += 1
        if j > i:
            long, until = looks[j][0] - looks[i][0], min(j + 2, len(looks) - 1)
            if long >= 15 and looks[i][0] >= begin - 5 and looks[j][0] <= begin + 5005:
                stills.append([round(looks[i][0] - begin), round(long), round(looks[until][2] - looks[i][2], 1)])
        i = j + 1
    total = looks[-1]
    return {"looks": len(looks), "busy": round(busy, 2), "ready": round(total[2] - looks[0][2]), "stills": stills}


def own_class():
    waited()
    times = WORDS[QOS:QOS + 7]
    pri = subprocess.run(["ps", "-o", "pri=", "-p", str(os.getpid())], capture_output=True, text=True).stdout.strip()
    return f"priority {pri}, processor time counted as {CLASSES[times.index(max(times))]}"


def sleep(seconds, step=0.001):
    queue, late, big, end, before = select.kqueue(), [], [], time.monotonic() + seconds, waited()
    while (start := time.monotonic()) < end:
        queue.control(None, 1, step)
        ms = (time.monotonic() - start - step) * 1000
        after = waited()
        late.append(ms)
        if ms > BIG:
            big.append([round(ms, 1), round(after - before, 1)])
        before = after
    late.sort()
    return {"n": len(late), "p50": late[len(late) // 2], "p99": late[len(late) * 99 // 100], "max": late[-1], "big": big}


def spin(seconds, clock=time.monotonic):
    big, last = [], clock()
    end, before, read = last + seconds, waited(), last
    while last < end:
        now = clock()
        if now - last > BIG / 1000:
            after = waited()
            big.append([round((now - last) * 1000, 1), round(after - before, 1)])
        if now - read > 0.005:
            before, read = waited(), now
        last = now
    return {"big": big}


def start(way, command, limit=60, during=None):
    env = {k: v for k, v in os.environ.items() if k != "GITHUB_ACTIONS"}  # one try for each run
    if way != "app":
        prefix = {"now": [], "prefix": ["/usr/sbin/taskpolicy", "-a"], "utility": ["/usr/sbin/taskpolicy", "-c", "utility"]}[way]
        with tempfile.TemporaryFile("w+") as out:
            running = subprocess.Popen(prefix + command, stdout=out, stderr=subprocess.STDOUT, env=env)
            if during:
                during(lambda: running.poll() is not None)
            running.wait(limit)
            out.seek(0)
            return out.read()
    folder = tempfile.mkdtemp()
    label, out, plist = f"measure.{time.monotonic_ns()}", f"{folder}/out", f"{folder}/job.plist"
    with open(plist, "wb") as file:
        plistlib.dump({"Label": label, "ProgramArguments": ["/bin/sh", "-c", '"$@"; echo "::ended"', "sh", *command],
                       "RunAtLoad": True, "ProcessType": "Interactive", "LegacyTimers": True,
                       "EnvironmentVariables": {k: env[k] for k in ("HOME", "PATH", "TMPDIR", "USER") if k in env},
                       "WorkingDirectory": os.getcwd(), "StandardOutPath": out, "StandardErrorPath": out}, file)
    for domain in (f"gui/{os.getuid()}", f"user/{os.getuid()}"):
        done = subprocess.run(["launchctl", "bootstrap", domain, plist], capture_output=True, text=True)
        if done.returncode == 0:
            break
        print("launchctl:", domain, (done.stdout + done.stderr).strip(), flush=True)
    else:
        return ""
    read = lambda: open(out).read() if os.path.exists(out) else ""
    if during:
        during(lambda: "::ended" in read())
    end = time.monotonic() + limit
    while "::ended" not in (text := read()) and time.monotonic() < end:
        time.sleep(0.1)
    subprocess.run(["launchctl", "bootout", f"{domain}/{label}"], capture_output=True)
    return text


def part(way, name, binary, seconds):
    """Runs one part in one way and returns its result, or None when there is none."""
    if name != "test":
        found = re.search(r"^::(\{.*\})$", start(way, [sys.executable, os.path.abspath(__file__), name, str(seconds)]), re.M)
        return json.loads(found.group(1)) if found else None
    seen = []
    out = start(way, [binary, "--exact", TEST, "--nocapture"], during=lambda done: seen.append(watch(done)))
    count = re.search(r"(\d+)/10000 offers started|(\d+)/10000 started", out)
    lag = re.search(r"start_lag p50 (\S+) p95 (\S+) p99 (\S+) max (\S+) ms", out)
    if not count:
        print(out[-1500:], flush=True)
        return None
    return {"passed": "test result: ok. 1 passed" in out, "started": int(count.group(1) or count.group(2)),
            "lag": [float(x) for x in lag.groups()] if lag else None, "seen": seen[0] if seen else None}


def show(way, name, r):
    if r is None:
        text = "no result"
    elif name == "test":
        text = f"{'pass' if r['passed'] else 'MISS'} {r['started']}/10000" + (" late by p50 %s, p95 %s, p99 %s, max %s ms" % tuple(r["lag"]) if r["lag"] else "")
        text += f"; stood still [at, for, ready without a processor, ms]: {r['seen']['stills']}, looks {r['seen']['looks']}, ready in all {r['seen']['ready']} ms" if r["seen"] else "; not watched"
    else:
        text = (f"late by p50 {r['p50']:.2f}, p99 {r['p99']:.2f}, max {r['max']:.2f} ms; " if name == "sleep" else "") + f"over {BIG:.0f} ms [late, without a processor]: {r['big']}"
    print(f"{time.strftime('%H:%M:%S')} {way:<8} {name:<6} {text}", flush=True)


def main(binary, seconds, ways, parts):
    if "app" in ways and "ok" not in start("app", ["/bin/echo", "ok"]):
        print("no launchd job of our own is possible here, so the prefix takes its place")
        ways = ["prefix" if w == "app" else w for w in ways]
    for way in ("now", "app", "prefix", "utility"):
        r = re.search(r"^::(.*)$", start(way, [sys.executable, os.path.abspath(__file__), "class"]), re.M)
        print(f"{way:<8} {r.group(1) if r else 'no result'}", flush=True)
    results, end, turn = {(w, p): [] for w in ways for p in parts}, time.monotonic() + seconds, 0
    while time.monotonic() < end:
        for way in ways[turn % len(ways):] + ways[:turn % len(ways)]:
            for name in parts:
                if name == "test" or turn // len(ways) % 2 == 0:  # the waits and the clock in half of the rounds
                    r = part(way, name, binary, {"sleep": 4, "spin": 2}.get(name))
                    show(way, name, r)
                    if r:
                        results[way, name].append(r)
        turn += 1
        busy = subprocess.run(["ps", "-Ao", "pcpu=,pri=,comm=", "-r"], capture_output=True, text=True).stdout.splitlines()[:4]
        print(f"         load {os.getloadavg()[0]:.1f}; busiest: " + "; ".join(" ".join(b.split()[:2]) + " " + b.split("/")[-1].strip() for b in busy), flush=True)
    print("\n" + "=" * 20 + " sums")
    for (way, name), rows in results.items():
        if name == "test":
            lags = [r["lag"] for r in rows if r["lag"]]
            print(f"{way:<8} test   {len(rows)} runs, {sum(not r['passed'] for r in rows)} missed, middle of p50, p95, p99, max: "
                  + ", ".join(f"{statistics.median(l[i] for l in lags):.2f}" for i in range(4) if lags) + " ms")
        else:
            big = [b for r in rows for b in r["big"]]
            print(f"{way:<8} {name:<6} {len(rows) * (4 if name == 'sleep' else 2)} s, {len(big)} over {BIG:.0f} ms, {sum(b[1] > b[0] / 2 for b in big)} of them "
                  f"without a processor for more than half of it, {sum(b[0] > 20 for b in big)} over 20 ms")


if __name__ == "__main__":
    if sys.argv[1] in ("sleep", "spin"):
        print("::" + json.dumps(globals()[sys.argv[1]](float(sys.argv[2]))))
    elif sys.argv[1] == "class":
        texts = [own_class()]
        for ms in (1, 15):
            r = sleep(1, ms / 1000)
            texts.append(f"wait of {ms} ms: late by p50 {r['p50']:.2f}, max {r['max']:.2f} ms")
        plain = []
        for _ in range(40):
            begin = time.monotonic()
            time.sleep(0.015)
            plain.append((time.monotonic() - begin) * 1000 - 15)
        print("::" + "; ".join(texts) + f"; plain sleep of 15 ms: {statistics.median(plain):.2f}, max {max(plain):.2f} ms")
    else:
        main(sys.argv[1], float(sys.argv[2]), sys.argv[3].split(","), sys.argv[4].split(","))
