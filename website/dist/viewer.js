"use strict";

const outcomes = {
  fail: {
    title: "Assertion failed",
    symbol: "×",
    exit: 1,
    rows: [
      ["HTTP response", "200 OK"],
      ["Response schema", "Valid"],
      ["Tenant set", "Mismatch"],
    ],
    reason:
      "The response belongs to a different account. The report records response_field_mismatch.",
  },
  pass: {
    title: "Assertion passed",
    symbol: "✓",
    exit: 0,
    rows: [
      ["HTTP response", "200 OK"],
      ["Response schema", "Valid"],
      ["Tenant set", "Match"],
    ],
    reason: "Both expected IDs are present. The order changed, but the set still matches.",
  },
  preview: {
    title: "Plan preview",
    symbol: "≡",
    exit: 0,
    rows: [
      ["Planned reads", "1"],
      ["HTTP requests sent", "0"],
      ["Passed", "null"],
    ],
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
  document.getElementById("expected-ids").textContent =
    key === "preview" ? "executed: false" : "Expected [101, 202]";
  document.getElementById("received-ids").textContent =
    key === "preview"
      ? "verdict: preview"
      : key === "fail"
        ? "Received [303]"
        : "Received [202, 101]";
  result.querySelector(".verdict-icon").textContent = outcome.symbol;
  document.getElementById("verdict").textContent = outcome.title;
  document.getElementById("exit-code").textContent = "exit " + outcome.exit;
  document.getElementById("reason").textContent = outcome.reason;
  document.getElementById("raw").setAttribute("href", "reports/" + key + ".json");
  document.getElementById("download").href = "reports/" + key + ".json";
  const command = "./rusta-pitest workload run examples/actor-fixtures.json";
  const cookie = key === "fail" ? "bob" : "alice";
  document.getElementById("fixture").textContent =
    key === "preview"
      ? "Run from the extracted archive. Preview needs no credentials or server."
      : "Start the documented local fixture and set the example environment variables. Use the " +
        cookie +
        " cookie with the original expected IDs.";
  document.getElementById("report-command").textContent =
    key === "preview"
      ? command
      : "RUSTA_DEMO_CASE_COOKIE='session=" +
        cookie +
        "' " +
        command +
        " \\\n  --execute --base-url http://127.0.0.1:8001 --operation read";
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
function updateDemo() {
  const fail = expect.checked;
  document.querySelectorAll("button[data-copy]").forEach((button) => {
    button.textContent = "Copy";
  });
  copyStatus.textContent = "";
  commands.forEach((code, i) => {
    code.textContent = baseCommands[i] + (fail ? " --expect-status 204" : "");
  });
  const badge = document.querySelector("#demo-output b");
  badge.textContent = fail ? "FAIL" : "PASS";
  badge.className = fail ? "bad" : "ok";
  badge.nextSibling.textContent =
    " — GET /health returned 200 (expected " + (fail ? 204 : 200) + ")";
  document.getElementById("demo-exit").textContent = fail ? "exit 1" : "exit 0";
  document.getElementById("demo-note").textContent = fail
    ? "The command now expects 204. The server still returns 200, so the check fails with exit 1."
    : "The server always returns 200. Change the expectation to see a failed assertion.";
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
  // Keep the hold visible in the static illustration for reduced motion.
  let time = reduce.matches ? 2750 : 0;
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
      time = (time + now - lastFrame) % 5000;
      lastFrame = now;
      draw();
    }
    frame = requestAnimationFrame(tick);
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
    if (playing) time = 0;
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
    playing = !playing;
    sync();
  });
  document.getElementById("replay").addEventListener("click", () => {
    playing = true;
    time = 0;
    sync();
  });
  reduce.addEventListener("change", () => {
    playing = !reduce.matches;
    sync();
  });
  modes.addEventListener("change", calculate);
  stall.addEventListener("change", calculate);
  document.addEventListener("visibilitychange", sync);
  window.addEventListener("pageshow", calculate);
}
startSimulation();
