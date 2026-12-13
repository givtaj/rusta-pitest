"use strict";

// An orthographic scene. Project the strands once on resize, then animate
// only the traveling highlights. The scene works without WebGL or shaders.
function requestFlow(canvas) {
  const ctx = canvas.getContext("2d");
  if (!ctx) return null;
  const scene = document.createElement("canvas");
  const paint = scene.getContext("2d");
  const devices = document.createElement("canvas");
  const hardware = devices.getContext("2d");
  // The scene and devices merged, so most frames copy one bitmap.
  const backdrop = document.createElement("canvas");
  const merged = backdrop.getContext("2d");
  const width = 800,
    height = 490;
  const tau = Math.PI * 2;
  const { cos, sin, PI } = Math;
  const amber = "#ffb53d";
  const tracks = [];
  let scale;

  function glow(c, x, y, radius, color) {
    const light = c.createRadialGradient(x, y, 0, x, y, radius);
    light.addColorStop(0, color);
    light.addColorStop(1, "transparent");
    c.fillStyle = light;
    c.fillRect(x - radius, y - radius, radius * 2, radius * 2);
  }

  function line(c, points, stroke, weight = 1, fill = null) {
    c.beginPath();
    for (const [x, y] of points) c.lineTo(x, y);
    if (fill) {
      c.closePath();
      c.fillStyle = fill;
      c.fill();
    }
    c.strokeStyle = stroke;
    c.lineWidth = weight;
    c.stroke();
  }

  // A pair of rounded, extruded devices, drawn back to front. The top
  // face and the three vertical faces share the same projected corners.
  function device(x, y, server) {
    const c = hardware;
    c.save();
    c.translate(x, y);
    const depth = 0.44;
    const footprint = [
      [-77, 0],
      [-71, -6],
      [-8, -33],
      [8, -33],
      [71, -6],
      [77, 0],
      [71, 6],
      [8, 33],
      [-8, 33],
      [-71, 6],
      [-77, 0],
    ];
    function plate(at, h, light) {
      const sides = c.createLinearGradient(-77, 0, 77, 0);
      for (const [s, col] of [
        [0, "#895938"],
        [0.025, "#332419"],
        [0.09, "#503920"],
        [0.44, "#30241b"],
        [0.49, "#5b4023"],
        [0.52, "#100e0c"],
        [0.92, "#271b10"],
        [1, "#965f23"],
      ]) {
        sides.addColorStop(s, col);
      }
      const top = c.createLinearGradient(-48, at - 28, 54, at + 27);
      top.addColorStop(0, "#61482b");
      top.addColorStop(0.21, "#403121");
      top.addColorStop(0.78, "#1c1813");
      top.addColorStop(1, "#362412");
      const rim = footprint.slice(5);
      const shift = (pts, dy) => pts.map(([a, b]) => [a, b + dy]);
      line(c, [...shift(rim, at).reverse(), ...shift(rim, at + h)], "#a6753e", 1, sides);
      line(c, shift(footprint, at), "#ffca72", 1.15, top);
      line(c, shift(rim, at + 2), "#ffffff30", 0.8);
      line(c, shift(rim, at + h - 2), "#0009", 1.4);
      if (light) {
        c.save();
        c.shadowBlur = 10 * scale;
        c.shadowColor = "#ff8c00";
        line(c, shift(rim, at + h), "#ff9300", 3.2);
        line(c, shift(rim, at + h), "#ffef9d", 1.3);
        c.restore();
      }
    }
    glow(c, 0, 57, 118, "#ff900047");
    for (const r of [1.32, 1.56, 1.98]) {
      line(
        c,
        footprint.map(([a, b]) => [a * r, b * r + 55]),
        "#ffaf3847",
        0.8,
      );
    }
    plate(44, 9);
    plate(35, 7, true);
    if (server) {
      for (const level of [8, -19, -46]) {
        plate(level, 21, true);
        for (let n = 0; n < 3; n++) {
          glow(c, -56 + n * 8, level + 22 + n * 3.4, 7, "#ff8400dc");
          line(
            c,
            [
              [-58 + n * 8, level + 21 + n * 3.4],
              [-55 + n * 8, level + 22 + n * 3.4],
            ],
            "#ffe89d",
            2.7,
          );
        }
        for (let n = 0; n < 11; n++) {
          const u = 18 + n * 4;
          line(
            c,
            [
              [u, level + 34 - n * 1.72],
              [u, level + 44 - n * 1.72],
            ],
            "#090703",
            2,
          );
        }
      }
      for (let i = 0; i < 3; i++) {
        const r = 0.22 + i * 0.11;
        line(
          c,
          footprint.map(([a, b]) => [a * r, b * r - 46]),
          "#ffc76699",
          1.2,
        );
      }
    } else {
      plate(19, 13, true);
      c.save();
      c.transform(1, depth, 0, 1, -56, -28);
      c.lineJoin = "round";
      for (let offset = 16; offset >= 0; offset--) {
        c.beginPath();
        c.roundRect(offset, -56 - offset * depth, 106, 98, 10);
        c.fillStyle = offset ? "#382919" : "#16130f";
        c.fill();
        c.strokeStyle = offset === 16 || offset === 0 ? "#ffc56b" : "#3e2d17";
        c.lineWidth = offset === 0 ? 2 : 1;
        c.stroke();
      }
      c.beginPath();
      c.roundRect(6, -50, 94, 86, 6);
      c.strokeStyle = "#88643b";
      c.stroke();
      c.fillStyle = "#0e0d0b";
      c.fill();
      glow(c, 50, -8, 50, "#ff970033");
      c.shadowColor = "#ff9200";
      c.shadowBlur = 9 * scale;
      line(
        c,
        [
          [26, -24],
          [43, -8],
          [26, 8],
        ],
        "#ffd075",
        5.5,
      );
      line(
        c,
        [
          [50, 9],
          [76, 9],
        ],
        "#ffd075",
        5.5,
      );
      c.restore();
    }
    c.restore();
  }

  function build() {
    // Draw at the screen's own density, capped at 2x. Every frame copies
    // the whole bitmap, so extra pixels cost CPU on each one.
    scale = Math.min(2, (canvas.clientWidth * Math.min(2, devicePixelRatio)) / width);
    if (!scale) return;
    backdrop.width = devices.width = scene.width = canvas.width = Math.round(width * scale);
    backdrop.height = devices.height = scene.height = canvas.height = Math.round(height * scale);
    let c = paint;
    c.scale(scale, scale);
    c.lineCap = c.lineJoin = "round";
    // Deterministic jitter keeps every replay and pixel density consistent.
    let seed = 43;
    function random() {
      seed = (seed * 16807) % 2147483647;
      return seed / 2147483647;
    }
    tracks.length = 0;
    for (let i = -16; i <= 16; i++) {
      for (const direction of [-1, 1]) {
        const center = 286 + i * 36;
        line(
          c,
          [
            [0, center - 176 * direction],
            [800, center + 176 * direction],
          ],
          "#f7b75117",
          0.85,
        );
      }
    }
    // Fade the ground plane out at its edges.
    c.globalCompositeOperation = "destination-in";
    c.save();
    c.translate(410, 279);
    c.scale(1, 0.51);
    glow(c, 0, 0, 444, "#fff");
    c.restore();
    c.globalCompositeOperation = "source-over";
    glow(c, 415, 230, 273, "#f9900014");
    // Lay three twisting bundles along a rising axis. Project depth onto
    // both screen axes so their relative positions change along each path.
    for (let i = 0; i < 126; i++) {
      const bundle = i % 3;
      const phase = (bundle * tau) / 3 + (random() - 0.5) * 0.8;
      const radius = 72 + random() * 54;
      const detail = random() * tau;
      const bright = random();
      const path = [];
      for (let k = 0; k <= 180; k++) {
        const t = k / 180;
        const spread = sin(PI * t) ** 0.73;
        const angle = phase + 1.12 * tau * t + 0.32 * sin(t * tau);
        const z = radius * cos(angle) * spread;
        const x = 172 + 464 * t + z * 0.35;
        const y =
          275 -
          82 * t +
          spread * (radius * sin(angle) + 13 * sin(t * tau * 2 + detail)) +
          0.23 * z;
        path.push([x, y]);
      }
      tracks.push(path);
      c.globalCompositeOperation = "lighter";
      line(c, path, "rgba(251,103,7," + (0.035 + bright * 0.16) + ")", 1.1 + bright * 0.55);
      if (i % 5 === 0) line(c, path, "#ffa52122", 4);
      if (i % 7 === 0) line(c, path, "#ffbe5277", 0.85);
      // Scattered light close to the paths gives the bundles a softer edge.
      for (let j = 0; j < 21; j++) {
        const [x, y] = path[Math.floor(random() * 180)];
        const size = 0.6 + random() * 1.35;
        c.fillStyle = random() > 0.72 ? "#ffaf3277" : "#d96d004a";
        c.fillRect(x + (random() - 0.5) * 39, y + (random() - 0.5) * 54, size, size);
      }
    }
    c.globalCompositeOperation = "source-over";
    c = hardware;
    c.scale(scale, scale);
    c.lineJoin = "round";
    device(111, 276, false);
    device(694, 192, true);
    for (const [x, y] of [
      [172, 275],
      [630, 193],
    ]) {
      c.globalCompositeOperation = "lighter";
      glow(c, x, y, 97, "#ff750048");
      glow(c, x, y, 34, "#ff8700ce");
      glow(c, x, y, 12, "#ffe076");
      glow(c, x, y, 5, "#fff");
    }
    c.globalCompositeOperation = "source-over";
    merged.drawImage(scene, 0, 0);
    merged.drawImage(devices, 0, 0);
  }

  // A highlight represents a sampled start. Travel time is stretched so
  // individual paths stay visible. Waiting requests collect at the service.
  function draw(time, run, waiting) {
    if (!scale) return;
    ctx.setTransform(1, 0, 0, 1, 0, 0);
    // A waiting closed-loop worker issues no new work. Fade its paths as
    // the last stretched highlights reach the service, then restore them.
    let alpha = 1;
    if (run.delayed === 1) {
      const held = run.requests.find((req) => req.end - req.start > 10);
      const fade = Math.min((time - held.start) / 650, (held.end + 300 - time) / 300);
      alpha = 1 - 0.87 * Math.max(0, Math.min(1, fade));
    }
    if (alpha < 1) {
      ctx.clearRect(0, 0, canvas.width, canvas.height);
      ctx.globalAlpha = alpha;
      ctx.drawImage(scene, 0, 0);
      ctx.globalAlpha = 1;
      ctx.drawImage(devices, 0, 0);
    } else {
      // "copy" replaces every pixel, so the frame needs no separate clear.
      ctx.globalCompositeOperation = "copy";
      ctx.drawImage(backdrop, 0, 0);
      ctx.globalCompositeOperation = "source-over";
    }
    ctx.setTransform(scale, 0, 0, scale, 0, 0);
    ctx.globalCompositeOperation = "lighter";
    ctx.lineCap = "round";
    if (waiting) {
      glow(ctx, 680, 200, 146, "#ff580078");
      // One light per held response. These are counts, unlike the sampled
      // trails. A single closed-loop worker can light only one position.
      for (let i = 0; i < waiting; i++) {
        const col = i % 10,
          row = Math.floor(i / 10);
        const x = 694 + (col - row) * 5,
          y = 126 + (col + row) * 2.2;
        glow(ctx, x, y, 6, "#ff8800c0");
        ctx.fillStyle = "#ffda7e";
        ctx.fillRect(x - 1.6, y - 1.6, 3.2, 3.2);
      }
    }
    for (let i = 0; i < run.requests.length; i += 3) {
      const req = run.requests[i];
      const age = (time - req.start + 5000) % 5000;
      if (age > 730) continue;
      const path = tracks[(i * 23 + 31) % tracks.length];
      const index = Math.min(180, Math.floor((180 * age) / 730));
      const [x, y] = path[index];
      const tail = Math.max(0, index - 7);
      const [tx, ty] = path[tail];
      const light = ctx.createLinearGradient(tx, ty, x, y);
      light.addColorStop(0, "#ff890000");
      light.addColorStop(1, amber);
      line(ctx, path.slice(tail, index + 1), light, 2.2);
      glow(ctx, x, y, 13, "#ff800098");
      glow(ctx, x, y, 5, "#ffbd45da");
      line(ctx, path.slice(Math.max(0, index - 1), index + 1), "#fff5b4", 3);
    }
    ctx.globalCompositeOperation = "source-over";
  }
  return { build, draw };
}
