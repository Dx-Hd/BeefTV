// BeefTV 离线生成沙箱：不联网、不花钱，用本地占位素材跑通整条生成流水线。
// 图片由纯 JS 现编一张 PNG（颜色随提示词变化），视频用包内自带的一段占位短片。
// 装进 BeefTV 后在「模型服务」里把它加成一个渠道，就能像真实模型一样出图、出视频。

import { deflateSync } from "node:zlib";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

let placeholderVideoDataURL = "";
function videoDataURL() {
  if (!placeholderVideoDataURL) {
    const bytes = readFileSync(fileURLToPath(new URL("./placeholder.mp4", import.meta.url)));
    placeholderVideoDataURL = `data:video/mp4;base64,${bytes.toString("base64")}`;
  }
  return placeholderVideoDataURL;
}

// ---- 纯 JS PNG 编码（无第三方依赖）----
const CRC_TABLE = (() => {
  const table = new Int32Array(256);
  for (let n = 0; n < 256; n++) {
    let c = n;
    for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    table[n] = c;
  }
  return table;
})();

function crc32(buf) {
  let c = 0xffffffff;
  for (let i = 0; i < buf.length; i++) c = CRC_TABLE[(c ^ buf[i]) & 0xff] ^ (c >>> 8);
  return (c ^ 0xffffffff) >>> 0;
}

function chunk(type, data) {
  const length = Buffer.alloc(4);
  length.writeUInt32BE(data.length, 0);
  const body = Buffer.concat([Buffer.from(type, "latin1"), data]);
  const crc = Buffer.alloc(4);
  crc.writeUInt32BE(crc32(body), 0);
  return Buffer.concat([length, body, crc]);
}

function encodePNG(width, height, rgb) {
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(width, 0);
  ihdr.writeUInt32BE(height, 4);
  ihdr[8] = 8; // 位深
  ihdr[9] = 2; // 真彩色 RGB
  const stride = width * 3;
  const raw = Buffer.alloc((stride + 1) * height);
  for (let y = 0; y < height; y++) {
    const rowStart = y * (stride + 1);
    raw[rowStart] = 0; // 每行不过滤
    rgb.copy(raw, rowStart + 1, y * stride, (y + 1) * stride);
  }
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    chunk("IHDR", ihdr),
    chunk("IDAT", deflateSync(raw, { level: 9 })),
    chunk("IEND", Buffer.alloc(0)),
  ]);
}

function hashString(value) {
  let h = 2166136261;
  for (let i = 0; i < value.length; i++) {
    h ^= value.charCodeAt(i);
    h = Math.imul(h, 16777619);
  }
  return h >>> 0;
}

function hslToRgb(h, s, l) {
  const c = (1 - Math.abs(2 * l - 1)) * s;
  const hp = (((h % 360) + 360) % 360) / 60;
  const x = c * (1 - Math.abs((hp % 2) - 1));
  let r = 0;
  let g = 0;
  let b = 0;
  if (hp < 1) [r, g, b] = [c, x, 0];
  else if (hp < 2) [r, g, b] = [x, c, 0];
  else if (hp < 3) [r, g, b] = [0, c, x];
  else if (hp < 4) [r, g, b] = [0, x, c];
  else if (hp < 5) [r, g, b] = [x, 0, c];
  else [r, g, b] = [c, 0, x];
  const m = l - c / 2;
  return [Math.round((r + m) * 255), Math.round((g + m) * 255), Math.round((b + m) * 255)];
}

// 对角渐变占位图：两个由提示词决定的颜色，方便肉眼区分不同镜头。
function gradientPixels(width, height, seed) {
  const hue = seed % 360;
  const from = hslToRgb(hue, 0.55, 0.32);
  const to = hslToRgb(hue + 48, 0.6, 0.62);
  const rgb = Buffer.alloc(width * height * 3);
  const span = width + height - 2 || 1;
  for (let y = 0; y < height; y++) {
    for (let x = 0; x < width; x++) {
      const t = (x + y) / span;
      const offset = (y * width + x) * 3;
      rgb[offset] = Math.round(from[0] + (to[0] - from[0]) * t);
      rgb[offset + 1] = Math.round(from[1] + (to[1] - from[1]) * t);
      rgb[offset + 2] = Math.round(from[2] + (to[2] - from[2]) * t);
    }
  }
  return rgb;
}

function resolveSize(request) {
  const output = request.output || {};
  let width = Number(output.width) || 0;
  let height = Number(output.height) || 0;
  if (!width || !height) {
    const ratio = String(output.aspectRatio || request.aspectRatio || "1:1");
    const [rw, rh] = ratio.split(":").map((part) => Number(part));
    const base = 768;
    if (rw > 0 && rh > 0) {
      if (rw >= rh) {
        width = base;
        height = Math.round((base * rh) / rw);
      } else {
        height = base;
        width = Math.round((base * rw) / rh);
      }
    } else {
      width = base;
      height = base;
    }
  }
  width = Math.max(64, Math.min(1536, Math.round(width)));
  height = Math.max(64, Math.min(1536, Math.round(height)));
  return { width, height };
}

function buildResult(capability, request) {
  if (capability === "video") {
    return { videos: [{ kind: "video", mimeType: "video/mp4", dataUrl: videoDataURL() }] };
  }
  const { width, height } = resolveSize(request);
  const count = Math.max(1, Math.min(4, Number(request.output?.count || request.imageCount || 1)));
  const seed = hashString(String(request.prompt || request.model || "sandbox"));
  const images = [];
  for (let index = 0; index < count; index++) {
    const png = encodePNG(width, height, gradientPixels(width, height, seed + index * 97));
    images.push({ kind: "image", mimeType: "image/png", dataUrl: `data:image/png;base64,${png.toString("base64")}` });
  }
  return { images };
}

function capabilityOf(request, taskId) {
  const declared = String(request?.capability || "").trim();
  if (declared) return declared;
  return String(taskId || "").includes("video") ? "video" : "image";
}

function taskID(capability) {
  return `sandbox-${capability}-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 8)}`;
}

/** @param {import("@beeftv/plugin-sdk").ProviderModuleContext} ctx */
export async function models(ctx) {
  return [
    { id: "sandbox-image", displayName: "沙箱图片（离线）", capability: "image" },
    { id: "sandbox-video", displayName: "沙箱视频（离线）", capability: "video" },
  ];
}

export async function submit(request, ctx) {
  const capability = capabilityOf(request, "");
  if (capability !== "image" && capability !== "video") {
    return { status: "failed", message: "离线沙箱只支持图片和视频生成" };
  }
  // 占位素材即时生成，直接返回成功，宿主无需轮询，也不发出任何网络请求。
  return { taskId: taskID(capability), status: "succeeded", result: buildResult(capability, request) };
}

export async function query(taskId, request, ctx) {
  // 沙箱任务即时完成；恢复的历史任务直接补一份占位结果。
  const capability = capabilityOf(request, taskId);
  if (capability !== "image" && capability !== "video") {
    return { taskId, status: "failed", message: "离线沙箱只支持图片和视频生成" };
  }
  return { taskId, status: "succeeded", result: buildResult(capability, request) };
}