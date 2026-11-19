import assert from "node:assert/strict";
import crypto from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { createRequire } from "node:module";

const outputDir = process.argv[2];
assert.ok(outputDir);
globalThis.self = globalThis;
self.location = { href: "file:///" };
const require = createRequire(import.meta.url);
const binary = fs.readFileSync(require.resolve("@ffmpeg/core/wasm"));
assert.equal(crypto.createHash("sha256").update(binary).digest("hex"), "9f57947a5bd530d8f00c5b3f2cb2a3492faa7e5d823315342d6a8656d0a6b7b7");
const logs = [];
const ffmpeg = await require("@ffmpeg/core")({ wasmBinary: binary, print: () => {}, printErr: () => {} });
ffmpeg.setLogger(({ message }) => { if (logs.length < 50) logs.push(message); });
const audio = ["-f", "lavfi", "-i", "sine=frequency=440:duration=0.5"];
const video = ["-f", "lavfi", "-i", "color=c=black:s=64x64:r=5:d=0.6", ...audio];
const cases = [
    { name: "stereo.wav", mime: "audio/wav", format: "wav", args: [...audio, "-ar", "48000", "-ac", "2", "-c:a", "pcm_s16le"] },
    { name: "voice.mp3", mime: "audio/mpeg", format: "mp3", args: [...audio, "-c:a", "libmp3lame"] },
    { name: "voice.flac", mime: "audio/flac", format: "flac", args: [...audio, "-c:a", "flac"] },
    { name: "voice.ogg", mime: "audio/ogg", format: "ogg", args: [...audio, "-c:a", "libvorbis"] },
    { name: "voice.aac", mime: "audio/aac", format: "aac", args: [...audio, "-c:a", "aac", "-f", "adts"] },
    { name: "voice.m4a", mime: "audio/mp4", format: "mov", args: [...audio, "-c:a", "aac"] },
    { name: "scene.mp4", mime: "video/mp4", format: "mov", args: [...video, "-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac", "-shortest"] },
    { name: "scene.mov", mime: "video/quicktime", format: "mov", args: [...video, "-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac", "-shortest"] },
    { name: "scene.webm", mime: "video/webm", format: "matroska", args: [...video, "-c:v", "libvpx", "-c:a", "libopus", "-shortest"] },
    { name: "voice.aiff", mime: "audio/aiff", format: "aiff", args: [...audio, "-c:a", "pcm_s16be"] },
    { name: "scene.avi", mime: "video/x-msvideo", format: "avi", args: [...video, "-c:v", "mjpeg", "-c:a", "libmp3lame", "-shortest"] },
    { name: "scene.ts", mime: "video/mp2t", format: "mpegts", args: [...video, "-c:v", "libx264", "-c:a", "aac", "-shortest", "-f", "mpegts"] },
    { name: "scene.mpg", mime: "video/mpeg", format: "mpeg", args: [...video, "-r", "25", "-c:v", "mpeg1video", "-c:a", "mp2", "-shortest", "-f", "mpeg"] },
];
for (const item of cases) {
    logs.length = 0;
    ffmpeg.exec(...item.args, `/${item.name}`);
    if (ffmpeg.ret !== 0) throw new Error(`generate ${item.name}: ${logs.join(" ")}`);
    ffmpeg.reset();
}
for (const [index, item] of cases.entries()) {
    const source = ffmpeg.FS.readFile(`/${item.name}`);
    let position = 0;
    ffmpeg.FS.close(ffmpeg.FS.getStream(0));
    ffmpeg.FS.createDevice("/dev", `teaminput${index}`, () => position < source.length ? source[position++] : null);
    assert.equal(ffmpeg.FS.open(`/dev/teaminput${index}`, "r").fd, 0);
    ffmpeg.FS.close(ffmpeg.FS.getStream(1));
    assert.equal(ffmpeg.FS.open(`/decoded${index}.pcm`, "w").fd, 1);
    const args = ["-v", "error", "-xerror", "-err_detect", "explode", "-max_alloc", "67108864", "-threads", "1", "-filter_threads", "1", "-protocol_whitelist", "pipe,cache", "-format_whitelist", item.format, "-f", item.format];
    if (item.format === "mov") args.push("-enable_drefs", "0", "-use_absolute_path", "0");
    args.push("-i", "cache:pipe:0", "-map", "0:a:0", "-vn", "-sn", "-dn", "-ac", "1", "-ar", "16000", "-c:a", "pcm_s16le", "-f", "s16le", "pipe:1");
    logs.length = 0;
    ffmpeg.exec(...args);
    if (ffmpeg.ret !== 0) throw new Error(`decode ${item.name}: ${logs.join(" ")}`);
    ffmpeg.reset();
    const pcm = ffmpeg.FS.readFile(`/decoded${index}.pcm`);
    assert.ok(pcm.length > 0 && pcm.length % 2 === 0);
    item.sourceSha = crypto.createHash("sha256").update(source).digest("hex");
    item.audioSha = crypto.createHash("sha256").update(pcm).digest("hex");
    item.samples = pcm.length / 2;
    fs.writeFileSync(path.join(outputDir, item.name), source);
    fs.writeFileSync(path.join(outputDir, `${item.name}.pcm`), pcm);
    delete item.args;
}
const foreignPath = "file:/sentinel-private.raw\0";
const source = Buffer.from(ffmpeg.FS.readFile("/scene.mov"));
const references = [];
function walkAtoms(start, end, parents = []) {
    for (let offset = start; offset + 8 <= end;) {
        const size = source.readUInt32BE(offset);
        const name = source.toString("ascii", offset + 4, offset + 8);
        assert.ok(size >= 8 && offset + size <= end);
        if (name === "url ") references.push({ offset, parents });
        if (["moov", "trak", "mdia", "minf", "dinf"].includes(name)) walkAtoms(offset + 8, offset + size, [...parents, offset]);
        if (name === "dref") walkAtoms(offset + 16, offset + size, [...parents, offset]);
        offset += size;
    }
}
walkAtoms(0, source.length);
const reference = references.at(-1);
assert.ok(reference && source.readUInt32BE(reference.offset) === 12);
const injected = Buffer.from(foreignPath);
for (const offset of [...reference.parents, reference.offset]) source.writeUInt32BE(source.readUInt32BE(offset) + injected.length, offset);
source.writeUInt32BE(0, reference.offset + 8);
const end = reference.offset + 12;
const external = Buffer.concat([source.subarray(0, end), injected, source.subarray(end)]);
ffmpeg.FS.writeFile("/sentinel-private.raw", ffmpeg.FS.readFile("/stereo.wav"));
let sentinelReads = 0;
const originalOpen = ffmpeg.FS.open;
ffmpeg.FS.open = (...args) => {
    if (String(args[0]).includes("sentinel-private")) sentinelReads++;
    return originalOpen(...args);
};
let position = 0;
ffmpeg.FS.close(ffmpeg.FS.getStream(0));
ffmpeg.FS.createDevice("/dev", "external-reference", () => position < external.length ? external[position++] : null);
assert.equal(ffmpeg.FS.open("/dev/external-reference", "r").fd, 0);
ffmpeg.FS.close(ffmpeg.FS.getStream(1));
assert.equal(ffmpeg.FS.open("/external-output.pcm", "w").fd, 1);
ffmpeg.exec("-v", "error", "-xerror", "-err_detect", "explode", "-max_alloc", "67108864", "-threads", "1", "-filter_threads", "1", "-protocol_whitelist", "pipe,cache", "-format_whitelist", "mov", "-f", "mov", "-enable_drefs", "0", "-use_absolute_path", "0", "-i", "cache:pipe:0", "-map", "0:a:0", "-vn", "-sn", "-dn", "-ac", "1", "-ar", "16000", "-c:a", "pcm_s16le", "-f", "s16le", "pipe:1");
assert.equal(sentinelReads, 0, "external MOV reference was opened");
ffmpeg.reset();
const playlist = Buffer.from("ffconcat version 1.0\nfile /sentinel-private.raw\n");
position = 0;
ffmpeg.FS.close(ffmpeg.FS.getStream(0));
ffmpeg.FS.createDevice("/dev", "external-control", () => position < playlist.length ? playlist[position++] : null);
assert.equal(ffmpeg.FS.open("/dev/external-control", "r").fd, 0);
ffmpeg.FS.close(ffmpeg.FS.getStream(1));
assert.equal(ffmpeg.FS.open("/external-control.pcm", "w").fd, 1);
logs.length = 0;
ffmpeg.exec("-v", "error", "-protocol_whitelist", "pipe,cache,file", "-format_whitelist", "concat,wav", "-f", "concat", "-safe", "0", "-i", "cache:pipe:0", "-map", "0:a:0", "-ac", "1", "-ar", "16000", "-c:a", "pcm_s16le", "-f", "s16le", "pipe:1");
assert.ok(sentinelReads > 0, `external-reference control did not attempt to open the sentinel: ${logs.join(" ")}`);
ffmpeg.reset();
fs.writeFileSync(path.join(outputDir, "external-reference.mov"), external);
fs.writeFileSync(path.join(outputDir, "manifest.json"), JSON.stringify(cases));
const entries = cases.map(item => `${JSON.stringify(item.sourceSha)}:${JSON.stringify(fs.readFileSync(path.join(outputDir, `${item.name}.pcm`)).toString("base64"))},`).join("\n");
const fake = `package main
import("crypto/sha256";"encoding/base64";"fmt";"io";"os")
var fixtures=map[string]string{${entries}}
func value(key string)string{for i,a:=range os.Args{if a==key&&i+1<len(os.Args){return os.Args[i+1]}};return ""}
func has(key string)bool{for _,a:=range os.Args{if a==key{return true}};return false}
func main(){
if value("-protocol_whitelist")!="pipe,cache"||value("-i")!="cache:pipe:0"||value("-format_whitelist")==""||!has("-xerror")||value("-err_detect")!="explode"||value("-threads")!="1"{os.Exit(3)}
if value("-format_whitelist")=="mov"&&(value("-enable_drefs")!="0"||value("-use_absolute_path")!="0"){os.Exit(4)}
input,e:=io.ReadAll(os.Stdin);if e!=nil{os.Exit(5)}
if string(input)=="fixture-oversize"{b:=make([]byte,1<<20);for i:=0;i<25;i++{if _,e=os.Stdout.Write(b);e!=nil{os.Exit(6)}};return}
sum:=sha256.Sum256(input); encoded,ok:=fixtures[fmt.Sprintf("%x",sum)];if !ok{os.Exit(7)}
pcm,e:=base64.StdEncoding.DecodeString(encoded);if e!=nil{os.Exit(8)};_,_=os.Stdout.Write(pcm)
}`;
fs.writeFileSync(path.join(outputDir, "fake_decoder.go"), fake);
