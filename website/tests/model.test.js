"use strict";

const assert = require("node:assert/strict");
const test = require("node:test");
const { simulate } = require("../dist/model.js");

test("without a freeze both modes complete 500 requests in five seconds", () => {
  const requests = Array.from({ length: 500 }, (_, i) => ({
    start: i * 10,
    end: i * 10 + 10,
  }));
  for (const mode of ["closed", "fixed"]) {
    assert.deepEqual(simulate(mode, false), {
      requests,
      offered: 500,
      started: 500,
      delayed: 0,
      p99: 10,
      max: 10,
    });
  }
});

test("one closed-loop worker waits for the held request before sending again", () => {
  const { requests, ...stats } = simulate("closed", true);
  assert.deepEqual(stats, {
    offered: 400,
    started: 400,
    delayed: 1,
    p99: 10,
    max: 1010,
  });
  assert.equal(requests.length, 400);
  assert.deepEqual(requests[200], { start: 2000, end: 3010 });
  for (let i = 1; i < requests.length; i++) {
    assert.equal(requests[i].start, requests[i - 1].end);
  }
  assert.equal(requests.at(-1).end, 5000);
});

test("fixed-rate arrivals continue throughout the half-open freeze interval", () => {
  const { requests, ...stats } = simulate("fixed", true);
  assert.deepEqual(stats, {
    offered: 500,
    started: 500,
    delayed: 100,
    p99: 960,
    max: 1010,
  });
  assert.equal(requests.length, 500);
  requests.forEach(({ start, end }, i) => {
    assert.equal(start, i * 10);
    assert.equal(end, i >= 200 && i < 300 ? 3010 : start + 10);
  });
});

test("an unknown mode cannot silently produce a fixed-rate run", () => {
  assert.throws(() => simulate("invalid", true), RangeError);
});
