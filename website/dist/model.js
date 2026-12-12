"use strict";

// Illustrate a five-second run in milliseconds. One worker waits for each
// response. At 100 offers/s, 128 slots suffice for every offer to start on time.
function simulate(mode, stall) {
  if (mode !== "closed" && mode !== "fixed") {
    throw new RangeError("Expected closed or fixed mode");
  }

  const serviceMs = 10;
  const intervalMs = 1000 / 100;
  const requests = [];
  let delayed = 0;
  let start = 0;
  while (start < 5000) {
    // All requests held during the freeze resume together at 3 s.
    const held = stall && start >= 2000 && start < 3000;
    const end = (held ? 3000 : start) + serviceMs;
    if (held) delayed++;
    requests.push({ start, end });
    start = mode === "closed" ? end : start + intervalMs;
  }

  const latencies = requests.map(({ start, end }) => end - start);
  latencies.sort((a, b) => a - b);
  return {
    requests,
    offered: requests.length,
    started: requests.length,
    delayed,
    p99: latencies[Math.ceil(0.99 * latencies.length) - 1],
    max: latencies[latencies.length - 1],
  };
}

if (typeof module !== "undefined" && module.exports) {
  module.exports = { simulate };
}
