"use strict";

// Rows and quoted lines come from the recorded JSON in reports/. The CLI
// keeps fixture values out of its output, so the tenant IDs appear only in
// the explanation.
const outcomes = {
  fail: {
    title: "Assertion failed",
    symbol: "×",
    exit: 1,
    rows: [
      ["HTTP status", "200"],
      ["Response schema", "Valid"],
      ["Field check", "Mismatch"],
    ],
    lines: ['"status": 200', '"reason": "response_field_mismatch"'],
    cookie: "bob",
    note: "The bob cookie gets the wrong tenant.",
    reason:
      "The fixture gives the bob session tenant 303, but the plan expects 101 and 202. The report names the failed check and leaves the IDs out.",
  },
  pass: {
    title: "Assertion passed",
    symbol: "✓",
    exit: 0,
    rows: [
      ["HTTP status", "200"],
      ["Response schema", "Valid"],
      ["Field check", "Match"],
    ],
    lines: ['"status": 200', '"reason": "passed"'],
    cookie: "alice",
    note: "The alice cookie gets both expected tenants.",
    reason:
      "The fixture gives the alice session tenants 202 and 101. The set check ignores order, so it passes. The report leaves the IDs out.",
  },
  preview: {
    title: "Plan preview",
    symbol: "≡",
    exit: 0,
    rows: [
      ["Planned requests", "1"],
      ["HTTP requests sent", "0"],
      ["Passed", "null"],
    ],
    lines: ['"executed": false', '"verdict": "preview"'],
    note: "Run this in the extracted archive folder. Preview needs no credentials or server.",
    reason:
      "The CLI inspected the plan. It read no credentials and measured no API response.",
  },
};

document.querySelector(".switcher").disabled = false;
const inputs = document.querySelectorAll('input[name="outcome"]');
const result = document.getElementById("result");
const rowNames = ["first", "second", "third"];

function showOutcome() {
  const key = document.querySelector('input[name="outcome"]:checked').value;
  const outcome = outcomes[key];
  result.dataset.mode = key;
  outcome.lines.forEach((line, index) => {
    document.getElementById("report-line-" + (index + 1)).textContent = line;
  });
  result.querySelector(".verdict-icon").textContent = outcome.symbol;
  document.getElementById("verdict").textContent = outcome.title;
  document.getElementById("exit-code").textContent = "exit " + outcome.exit;
  document.getElementById("reason").textContent = outcome.reason;
  document.getElementById("raw").setAttribute("href", "reports/" + key + ".json");
  document.getElementById("download").href = "reports/" + key + ".json";
  const command = "./rusta-pitest workload run examples/actor-fixtures.json";
  document.getElementById("fixture-server").hidden = !outcome.cookie;
  document.getElementById("fixture-note").textContent = outcome.note;
  // Every fixture value is JSON, so the strings keep their double quotes.
  document.getElementById("report-command").textContent = outcome.cookie
    ? "export RUSTA_DEMO_CASE_ID='\"demo-case\"'\n" +
      "export RUSTA_DEMO_CASE_VIEW='\"summary\"'\n" +
      "export RUSTA_DEMO_CASE_TENANTS='[101,202]'\n" +
      "export RUSTA_DEMO_CASE_COOKIE='session=" +
      outcome.cookie +
      "'\n" +
      command +
      " \\\n  --execute --base-url http://127.0.0.1:8001 --operation read"
    : command;
  outcome.rows.forEach(([label, value], index) => {
    document.getElementById(rowNames[index] + "-label").textContent = label;
    document.getElementById(rowNames[index] + "-value").textContent = value;
  });
}

showOutcome();
inputs.forEach((input) => input.addEventListener("change", showOutcome));
window.addEventListener("pageshow", showOutcome);

const copyStatus = document.getElementById("copy-status");

document.querySelectorAll("button[data-copy]").forEach((button) => {
  const source = document.getElementById(button.dataset.copy);
  const label = button.textContent;
  let resetLabel;
  button.addEventListener("click", async () => {
    clearTimeout(resetLabel);
    try {
      await navigator.clipboard.writeText(source.textContent);
      button.textContent = "Copied";
      copyStatus.textContent = "Command copied.";
    } catch {
      const range = document.createRange();
      range.selectNodeContents(source);
      const selection = window.getSelection();
      selection.removeAllRanges();
      selection.addRange(range);
      button.textContent = "Text selected";
      copyStatus.textContent = "Command selected. Use your device’s copy shortcut.";
    }
    resetLabel = setTimeout(() => {
      button.textContent = label;
      copyStatus.textContent = "";
    }, 3500);
  });
});

const expect = document.getElementById("expect");
const commands = [...document.querySelectorAll(".command code")];
const baseCommands = commands.map((code) => code.textContent);
// The page holds the demo's passing output. This is the same command with
// --expect-status 204, as printed by alpha.12 after the FAIL label.
const demoBadge = document.getElementById("demo-badge");
const demoRest = document.getElementById("demo-rest");
const passOutput = demoRest.textContent;
const failOutput = ` — GET /health returned 200 (expected 204)
Mode: HTTP/1.1, fixed request count, closed loop
Warmup: none (connection setup is included)
Concurrency: 1
Requests: 1
Succeeded: 0
Unexpected status: 1
Timeouts: 0
Transport errors: 0
Elapsed: 0.000 s
Throughput: 2280.30 complete responses/s
Successful throughput: 0.00 responses/s
HTTP statuses (complete responses): 200=1
Latency samples: 1
Latency: all attempts, through full body or failure
  p50: 0.385 ms | p95: 0.385 ms | p99: 0.385 ms | max: 0.385 ms
Success latency: accepted responses only
  none
Note: fewer than 100 samples; tail percentiles are not stable.`;
function updateDemo() {
  const fail = expect.checked;
  document.querySelectorAll("button[data-copy]").forEach((button) => {
    button.textContent = "Copy";
  });
  copyStatus.textContent = "";
  commands.forEach((code, i) => {
    code.textContent = baseCommands[i] + (fail ? " --expect-status 204" : "");
  });
  demoBadge.textContent = fail ? "FAIL" : "PASS";
  demoBadge.className = fail ? "bad" : "ok";
  demoRest.textContent = fail ? failOutput : passOutput;
  document.getElementById("demo-exit").textContent = fail ? "exit 1" : "exit 0";
  document.getElementById("demo-note").textContent =
    (fail
      ? "The command now expects 204. The server still returns 200, so the check fails with exit 1."
      : "The server always returns 200. Change the expectation to see a failed assertion.") +
    " Times and rates differ on every run.";
}
expect.disabled = false;
expect.addEventListener("change", updateDemo);
window.addEventListener("pageshow", updateDemo);

// Preserve direct links to commands in initially hidden install panels.
function revealInstall() {
  const match = /^#(?:code|panel|via)-(docker|mac|linux|cargo)$/.exec(location.hash);
  if (!match) return;
  document.getElementById("via-" + match[1]).checked = true;
  document.querySelector(".commands").scrollIntoView({ block: "nearest" });
}
window.addEventListener("hashchange", revealInstall);
window.addEventListener("pageshow", revealInstall);

const menu = document.getElementById("menu");
const nav = document.getElementById("nav");
function toggleMenu(open) {
  menu.setAttribute("aria-expanded", String(open));
  nav.classList.toggle("open", open);
}
menu.hidden = false;
menu.addEventListener("click", () => toggleMenu(!nav.classList.contains("open")));
document.addEventListener("click", (event) => {
  if (!menu.contains(event.target)) toggleMenu(false);
});
document.addEventListener("keydown", (event) => {
  if (event.key === "Escape" && nav.classList.contains("open")) {
    toggleMenu(false);
    menu.focus();
  }
});

// All samples come from the same five-second model. A gap means there
// wasn't a new start, not that latency dropped to zero.
function plot(run) {
  const lines = [];
  const delayed = [];
  let last = -10;
  for (const { start, end } of run.requests) {
    const x = start / 5;
    const y = 75 - (end - start - 10) * 0.07;
    const point = x + " " + y.toFixed(1);
    lines.push((!lines.length || start - last > 10 ? "M" : "L") + point);
    if (end - start > 10) delayed.push(point);
    last = start;
  }

  document.getElementById("trace").setAttribute("d", lines.join(" "));
  document
    .getElementById("area")
    .setAttribute(
      "d",
      run.delayed > 1
        ? "M" + delayed.join(" L") + "V75H" + delayed[0].split(" ")[0] + "Z"
        : "",
    );
  document.getElementById("stall-area").setAttribute("opacity", run.delayed ? 1 : 0);
  document.getElementById("plot-title").textContent =
    "Latency by start time. " +
    run.delayed +
    " delayed. " +
    document.getElementById("insight").textContent;
}

function startSimulation() {
  const modes = document.querySelector(".modes");
  const stall = document.getElementById("stall");
  const play = document.getElementById("play");
  const cursor = document.getElementById("cursor");
  const tag = document.querySelector(".stall-tag");
  const canvas = document.getElementById("flow");
  const flow = requestFlow(canvas);
  const scrub = document.getElementById("scrub");
  const live = document.querySelector(".live-count");
  scrub.hidden = false;
  const reduce = matchMedia("(prefers-reduced-motion: reduce)");
  let run;
  // Each play shows at least one full loop, then stops on the stall so an
  // idle page does not keep redrawing. Reduced motion starts on that frame.
  const rest = 2750;
  let time = reduce.matches ? rest : 0;
  let played = 0;
  let lastFrame;
  let frame;
  const visible = new Set();
  let playing = !reduce.matches;

  function draw() {
    cursor.setAttribute("transform", "translate(" + time / 5 + " 0)");
    let waiting = 0;
    for (const { start, end } of run.requests) {
      if (start > time) break;
      if (end - start > 10 && time < end) waiting++;
    }
    const label = (Math.floor(time / 10) / 100).toFixed(2) + " s · " + waiting + " waiting";
    live.textContent = label;
    scrub.value = Math.floor(time / 10) * 10;
    scrub.setAttribute("aria-valuetext", label);
    tag.hidden = !waiting;
    if (waiting) tag.textContent = waiting + " waiting";
    if (visible.has(canvas)) flow?.draw(time, run, waiting);
  }

  function tick(now) {
    if (now - lastFrame >= 1000 / 30 - 1) {
      const step = now - lastFrame;
      lastFrame = now;
      played += step;
      if (played >= 5000 && time < rest && time + step >= rest) {
        time = rest;
        playing = false;
        sync();
        return;
      }
      time = (time + step) % 5000;
      draw();
    }
    frame = requestAnimationFrame(tick);
  }

  function start() {
    playing = true;
    played = 0;
    sync();
  }

  function sync() {
    cancelAnimationFrame(frame);
    play.classList.toggle("paused", !playing);
    play.title = playing ? "Pause simulation" : "Play simulation";
    play.setAttribute("aria-label", play.title);
    if (visible.size && !document.hidden && playing) {
      lastFrame = performance.now();
      frame = requestAnimationFrame(tick);
    }
    draw();
  }

  function calculate() {
    const mode = modes.querySelector(":checked").value;
    run = simulate(mode, stall.checked);
    for (const key of ["started", "delayed", "p99", "max"]) {
      document.getElementById(key).textContent = run[key].toLocaleString("en-US");
    }
    document.getElementById("insight").textContent = !stall.checked
      ? "No stall. Both schedules start " +
        run.started +
        " requests in 5 s. Each takes 10 ms."
      : mode === "closed"
        ? "One request starts at 2 s. The client waits until 3.01 s to offer the next one. p99 stays at 10 ms."
        : "The schedule keeps running through the stall. All " +
          run.offered +
          " requests start and " +
          run.delayed +
          " have to wait.";
    plot(run);
    if (playing) {
      time = 0;
      played = 0;
    }
    sync();
  }

  modes.disabled = false;
  stall.disabled = false;
  document.querySelector(".playback").hidden = false;
  calculate();
  if (flow) {
    new ResizeObserver(() => {
      flow.build();
      draw();
    }).observe(canvas);
  } else {
    canvas.parentElement.hidden = true;
  }
  // Suspend playback when neither the scene nor the chart is in view.
  const observer = new IntersectionObserver((entries) => {
    for (const { target, isIntersecting } of entries) {
      if (isIntersecting) visible.add(target);
      else visible.delete(target);
    }
    sync();
  });
  if (flow) observer.observe(canvas);
  observer.observe(document.getElementById("chart"));

  scrub.addEventListener("focus", () => {
    playing = false;
    sync();
  });
  scrub.addEventListener("input", () => {
    playing = false;
    time = scrub.valueAsNumber;
    sync();
  });

  play.addEventListener("click", () => {
    if (playing) {
      playing = false;
      sync();
    } else {
      start();
    }
  });
  document.getElementById("replay").addEventListener("click", () => {
    time = 0;
    start();
  });
  reduce.addEventListener("change", () => {
    if (reduce.matches) {
      playing = false;
      sync();
    } else {
      start();
    }
  });
  modes.addEventListener("change", calculate);
  stall.addEventListener("change", calculate);
  document.addEventListener("visibilitychange", sync);
  window.addEventListener("pageshow", calculate);
}
startSimulation();
