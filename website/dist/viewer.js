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
    reason: "The returned tenant IDs differ from the reader’s expected set.",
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
    reason:
      "The same check passed with the expected identity, even with the IDs in a different order.",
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

const inputs = document.querySelectorAll('input[name="outcome"]');
const result = document.getElementById("result");
const rowNames = ["first", "second", "third"];

function showOutcome() {
  const key = document.querySelector('input[name="outcome"]:checked').value;
  const outcome = outcomes[key];
  result.dataset.mode = key;
  result.querySelector(".verdict-icon").textContent = outcome.symbol;
  document.getElementById("verdict").textContent = outcome.title;
  document.getElementById("exit-code").textContent = "exit " + outcome.exit;
  document.getElementById("reason").textContent = outcome.reason;
  document
    .getElementById("raw")
    .setAttribute("href", "reports/" + key + ".json");
  outcome.rows.forEach(([label, value], index) => {
    document.getElementById(rowNames[index] + "-label").textContent = label;
    document.getElementById(rowNames[index] + "-value").textContent = value;
  });
}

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
      copyStatus.textContent =
        "Command selected. Use your device’s copy shortcut.";
    }
    resetLabel = setTimeout(() => {
      button.textContent = label;
      copyStatus.textContent = "";
    }, 3500);
  });
});
