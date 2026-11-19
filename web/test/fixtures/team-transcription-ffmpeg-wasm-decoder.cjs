const fs = require("node:fs");
const crypto = require("node:crypto");
global.self = globalThis;
self.location = { href: "file:///" };
const binary = fs.readFileSync(require.resolve("@ffmpeg/core/wasm"));
if (crypto.createHash("sha256").update(binary).digest("hex") !== "9f57947a5bd530d8f00c5b3f2cb2a3492faa7e5d823315342d6a8656d0a6b7b7") process.exit(2);
const source = fs.readFileSync(0);
require("@ffmpeg/core")({ wasmBinary: binary, print: () => {}, printErr: () => {} }).then(ffmpeg => {
    let position = 0;
    ffmpeg.FS.close(ffmpeg.FS.getStream(0));
    ffmpeg.FS.createDevice("/dev", "teaminput", () => position < source.length ? source[position++] : null);
    if (ffmpeg.FS.open("/dev/teaminput", "r").fd !== 0) process.exit(3);
    ffmpeg.FS.close(ffmpeg.FS.getStream(1));
    if (ffmpeg.FS.open("/decoded.pcm", "w").fd !== 1) process.exit(4);
    ffmpeg.exec(...process.argv.slice(2));
    if (ffmpeg.ret !== 0) process.exit(5);
    fs.writeFileSync(1, ffmpeg.FS.readFile("/decoded.pcm"));
}).catch(() => process.exit(6));
